use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use super::{argv, invalid, Publisher, Recipe, Step};
use crate::runner::{CommandRunner, RealRunner};
use crate::worker::transport::{shq, validate_alias};

type Invoke<'a> = dyn FnMut(&[String]) -> io::Result<i32> + 'a;

fn validate(command: &[String]) -> io::Result<()> {
    if command.first().is_none_or(|s| s.trim().is_empty())
        || command.iter().any(|s| s.contains('\0'))
    {
        return Err(invalid(
            "job argv requires a program and NUL-free arguments",
        ));
    }
    Ok(())
}

fn relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

impl Recipe {
    pub fn execute(&self, root: &Path, args: &[String], run: &mut Invoke<'_>) -> io::Result<i32> {
        match self {
            Self::Argv(command) => {
                validate(command)?;
                run(&[command.as_slice(), args].concat())
            }
            Self::Steps(steps) => build(root, steps, args, run),
            Self::Publish(publishers) => publish(root, publishers, args, run),
            Self::Image { repo } => image(root, repo, args, run),
            Self::Ship { repo, artifact } => ship(root, repo, artifact, args, run),
        }
    }
}

fn build(root: &Path, steps: &[Step], args: &[String], run: &mut Invoke<'_>) -> io::Result<i32> {
    if steps.is_empty() {
        return Err(invalid("build job has no steps"));
    }
    for step in steps {
        validate(&step.argv)?;
        if let Some(fallback) = &step.fallback {
            validate(fallback)?;
        }
        if step.unless_dir.as_deref().is_some_and(|dir| !relative(dir)) {
            return Err(invalid("unless_dir must be project-relative"));
        }
    }
    for (index, step) in steps.iter().enumerate() {
        if step
            .unless_dir
            .as_ref()
            .is_some_and(|dir| root.join(dir).is_dir())
        {
            continue;
        }
        let extra = if index + 1 == steps.len() && step.unless_dir.is_none() {
            args
        } else {
            &[]
        };
        let mut code = run(&[step.argv.as_slice(), extra].concat())?;
        if code != 0 {
            if let Some(fallback) = &step.fallback {
                code = run(&[fallback.as_slice(), extra].concat())?;
            }
            if code != 0 {
                return Ok(code);
            }
        }
    }
    Ok(0)
}

fn publish(
    root: &Path,
    publishers: &[Publisher],
    args: &[String],
    run: &mut Invoke<'_>,
) -> io::Result<i32> {
    let yes = args.first().is_some_and(|arg| arg == "--yes");
    let args = if yes { &args[1..] } else { args };
    if publishers.is_empty() {
        return Err(invalid("publish job has no publishers"));
    }
    if !yes
        && args.iter().any(|s| {
            let flag = s.to_ascii_lowercase().replace(['-', '_'], "");
            s == "--" || flag.starts_with("nodryrun") || flag.starts_with("dryrun=")
        })
    {
        return Err(invalid("publish requires --yes to disable dry-run"));
    }

    for publisher in publishers {
        let code = match publisher {
            Publisher::Cargo { .. } | Publisher::Npm => {
                let tool = if matches!(publisher, Publisher::Npm) {
                    "npm"
                } else {
                    "cargo"
                };
                let mut command = argv(&[tool, "publish"]);
                if matches!(publisher, Publisher::Cargo { locked: true }) {
                    command.push("--locked".into());
                }
                command.extend_from_slice(args);
                if !yes {
                    command.push("--dry-run".into());
                }
                run(&command)?
            }
            Publisher::Dotnet { project } => {
                let code = run(&argv(&[
                    "dotnet",
                    "pack",
                    project,
                    "-c",
                    "Release",
                    "-o",
                    "artifacts/nupkg",
                ]))?;
                if code != 0 {
                    return Ok(code);
                }
                if yes {
                    let source = env("NUGET_SOURCE")
                        .unwrap_or_else(|| "https://api.nuget.org/v3/index.json".into());
                    let key = env("NUGET_API_KEY").ok_or_else(|| invalid("set NUGET_API_KEY"))?;
                    run(&argv(&[
                        "dotnet",
                        "nuget",
                        "push",
                        "artifacts/nupkg/*.nupkg",
                        "--source",
                        &source,
                        "--api-key",
                        &key,
                        "--skip-duplicate",
                    ]))?
                } else {
                    run(&argv(&["ls", "artifacts/nupkg"]))?
                }
            }
            Publisher::Python => {
                let mut files = Vec::new();
                for item in fs::read_dir(root.join("dist"))? {
                    let item = item?;
                    let name = item.file_name();
                    if item.file_type()?.is_file() && !name.to_string_lossy().starts_with('.') {
                        files.push(format!("dist/{}", name.to_string_lossy()));
                    }
                }
                if files.is_empty() {
                    return Err(invalid("no distributions in dist; run the build first"));
                }
                files.sort();
                let mut check = argv(&["python3", "-m", "twine", "check"]);
                check.extend_from_slice(&files);
                let code = run(&check)?;
                if code != 0 || !yes {
                    code
                } else {
                    let mut upload = argv(&["python3", "-m", "twine", "upload"]);
                    upload.extend_from_slice(args);
                    upload.extend(files);
                    run(&upload)?
                }
            }
        };
        if code != 0 {
            return Ok(code);
        }
    }
    if !yes {
        eprintln!("publish: dry run only; rerun with --yes to upload");
    }
    Ok(0)
}

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn image(root: &Path, repo: &str, args: &[String], run: &mut Invoke<'_>) -> io::Result<i32> {
    let push = args.first().is_some_and(|s| s == "--push");
    let args = if push { &args[1..] } else { args };
    let name = env("IMAGE").unwrap_or_else(|| repo.to_owned());
    if push
        && !name
            .split_once('/')
            .is_some_and(|(registry, path)| !registry.is_empty() && !path.is_empty())
    {
        return Err(invalid("set IMAGE to a registry path before --push"));
    }
    let tag = match args {
        [tag] if !tag.is_empty() && !tag.starts_with('-') => tag.to_owned(),
        [] => RealRunner
            .run_with_timeout(
                "git",
                &[
                    "-C",
                    &root.to_string_lossy(),
                    "rev-parse",
                    "--short",
                    "HEAD",
                ],
                Duration::from_secs(5),
            )
            .ok_stdout()
            .ok_or_else(|| invalid("cannot determine image tag; supply a tag"))?,
        _ => return Err(invalid("usage: image [--push] [tag]")),
    };
    if name.starts_with('-') || name.is_empty() || name.contains(char::is_whitespace) {
        return Err(invalid("invalid container image name"));
    }
    let tagged = format!("{name}:{tag}");
    let latest = format!("{name}:latest");
    let code = run(&argv(&[
        "docker", "build", "-t", &tagged, "-t", &latest, ".",
    ]))?;
    if code != 0 {
        return Ok(code);
    }
    if push {
        for image in [tagged, latest] {
            let code = run(&argv(&["docker", "push", &image]))?;
            if code != 0 {
                return Ok(code);
            }
        }
    } else {
        eprintln!("image: built {tagged}; --push to upload");
    }
    Ok(0)
}

fn ship(
    root: &Path,
    repo: &str,
    artifact: &Path,
    args: &[String],
    run: &mut Invoke<'_>,
) -> io::Result<i32> {
    const USAGE: &str = "usage: ship <machine> [dest] [--then cmd]";
    let (host, rest) = args.split_first().ok_or_else(|| invalid(USAGE))?;
    if validate_alias(host).is_err()
        || host.contains([':', '/'])
        || host.chars().any(char::is_control)
    {
        return Err(invalid("invalid ship machine"));
    }
    let mut dest = None;
    let mut then = None;
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--then" if then.is_none() => {
                then = Some(
                    rest.next()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| invalid(USAGE))?,
                );
            }
            value if dest.is_none() && !value.starts_with('-') => dest = Some(value.to_owned()),
            _ => return Err(invalid(USAGE)),
        }
    }
    let dest = dest.unwrap_or_else(|| format!("apps/{repo}"));
    let dest = dest.strip_prefix("~/").unwrap_or(&dest);
    if dest.is_empty()
        || dest.starts_with('-')
        || dest.contains(':')
        || dest.chars().any(char::is_control)
        || Path::new(dest).file_name().is_none()
        || Path::new(dest)
            .components()
            .any(|c| c == Component::ParentDir)
    {
        return Err(invalid("invalid ship destination"));
    }
    let source = env("SHIP_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| artifact.to_owned());
    let src = root.join(&source).canonicalize().map_err(|_| {
        invalid(format!(
            "{} missing; run workspan build first",
            source.display()
        ))
    })?;
    let root = root.canonicalize()?;
    if !src.is_dir() || src == root || !src.starts_with(&root) {
        return Err(invalid(
            "ship source must be an artifact directory inside the project",
        ));
    }
    let quoted = shq(dest);
    let code = run(&argv(&["ssh", "--", host, "mkdir", "-p", "--", &quoted]))?;
    if code != 0 {
        return Ok(code);
    }
    let code = run(&argv(&[
        "rsync",
        "-az",
        "--protect-args",
        "--",
        &format!("{}/", src.display()),
        &format!("{host}:{dest}/"),
    ]))?;
    if code != 0 {
        return Ok(code);
    }
    eprintln!("ship: {} -> {host}:{dest}", src.display());
    if let Some(command) = then {
        // Only the explicit --then payload is a user program. The remote working
        // directory is a separately quoted env argument, not interpolated into it.
        return run(&argv(&[
            "ssh",
            "--",
            host,
            "env",
            "-C",
            &quoted,
            "/bin/sh",
            "-c",
            &shq(command),
        ]));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_requires_explicit_consent_and_stops_after_the_first_failure() {
        let recipe = Recipe::Publish(vec![Publisher::Cargo { locked: true }, Publisher::Npm]);
        let mut calls = Vec::new();
        let mut record = |args: &[String]| {
            calls.push(args.to_vec());
            Ok(0)
        };
        let root = Path::new(".");
        recipe.execute(root, &[], &mut record).unwrap();
        assert!(recipe
            .execute(root, &argv(&["--dry-run=false"]), &mut record)
            .is_err());
        assert_eq!(
            calls,
            [
                argv(&["cargo", "publish", "--locked", "--dry-run"]),
                argv(&["npm", "publish", "--dry-run"])
            ]
        );
        calls.clear();
        let code = recipe
            .execute(root, &argv(&["--yes", "--registry", "test"]), &mut |args| {
                calls.push(args.to_vec());
                Ok(37)
            })
            .unwrap();
        assert_eq!(code, 37);
        assert_eq!(
            calls,
            [argv(&[
                "cargo",
                "publish",
                "--locked",
                "--registry",
                "test"
            ])]
        );
    }
}

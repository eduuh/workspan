use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{argv, invalid, Publisher, Recipe, Step};

pub struct Project {
    pub detected: Vec<&'static str>,
    pub jobs: Vec<(&'static str, Recipe)>,
}

impl Step {
    fn command(args: &[&str]) -> Self {
        Self {
            argv: argv(args),
            unless_dir: None,
            fallback: None,
        }
    }
}

fn cargo_publishable(path: &Path) -> io::Result<bool> {
    let doc: toml::Value = toml::from_str(&fs::read_to_string(path)?)
        .map_err(|_| invalid("cannot parse Cargo.toml"))?;
    let mut publish = doc
        .get("package")
        .and_then(|package| package.get("publish"));
    if publish
        .and_then(|v| v.get("workspace"))
        .and_then(toml::Value::as_bool)
        == Some(true)
    {
        publish = doc
            .get("workspace")
            .and_then(|v| v.get("package"))
            .and_then(|v| v.get("publish"));
    }
    Ok(match publish {
        None => true,
        Some(toml::Value::Array(registries)) => !registries.is_empty(),
        Some(value) => value.as_bool() == Some(true),
    })
}

fn node_install(root: &Path) -> (&'static str, Step) {
    let (manager, mut step) = if root.join("pnpm-lock.yaml").is_file() {
        (
            "pnpm",
            Step::command(&["pnpm", "install", "--frozen-lockfile"]),
        )
    } else if root.join("yarn.lock").is_file() {
        let mut step = Step::command(&["yarn", "install", "--immutable"]);
        step.fallback = Some(argv(&["yarn", "install", "--frozen-lockfile"]));
        ("yarn", step)
    } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
        (
            "bun",
            Step::command(&["bun", "install", "--frozen-lockfile"]),
        )
    } else {
        ("npm", Step::command(&["npm", "ci"]))
    };
    step.unless_dir = Some("node_modules".into());
    (manager, step)
}

fn dotnet_project(root: &Path) -> io::Result<Option<String>> {
    let mut candidates = Vec::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(root.join(&dir))? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name();
            let path = dir.join(&name);
            if kind.is_dir()
                && dir.as_os_str().is_empty()
                && name != "node_modules"
                && name != ".git"
            {
                dirs.push(path);
            } else if kind.is_file() {
                match path.extension().and_then(|s| s.to_str()) {
                    Some("sln" | "slnx") => candidates.push((0, path)),
                    Some("csproj") => candidates.push((1, path)),
                    _ => {}
                }
            }
        }
    }
    candidates
        .into_iter()
        .min()
        .map(|(_, path)| {
            let project = path
                .to_str()
                .ok_or_else(|| invalid("non-UTF-8 .NET project name"))?;
            Ok(if project.starts_with('-') {
                format!("./{project}")
            } else {
                project.to_owned()
            })
        })
        .transpose()
}

pub fn detect(root: &Path, repo: &str) -> io::Result<Project> {
    let mut detected = Vec::new();
    let mut steps = Vec::new();
    let mut publishers = Vec::new();
    let mut artifact = None;
    let cargo = root.join("Cargo.toml");
    if cargo.is_file() {
        detected.push("cargo");
        let locked = root.join("Cargo.lock").is_file();
        let mut build = Step::command(&["cargo", "build", "--release"]);
        if locked {
            build.argv.push("--locked".into());
        }
        steps.push(build);
        if cargo_publishable(&cargo)? {
            publishers.push(Publisher::Cargo { locked });
        }
        artifact = Some("target/release");
    }
    let package = root.join("package.json");
    if package.is_file() {
        detected.push("node");
        let node: serde_json::Value = serde_json::from_slice(&fs::read(package)?)
            .map_err(|_| invalid("cannot parse package.json"))?;
        if !node.is_object() {
            return Err(invalid("expected an object in package.json"));
        }
        let (manager, install) = node_install(root);
        steps.push(install);
        if node["scripts"]["build"].is_string() {
            steps.push(Step::command(&[manager, "run", "build"]));
        }
        if node.get("private").is_none_or(|v| v == false) {
            publishers.push(Publisher::Npm);
        }
        artifact.get_or_insert_with(|| {
            ["dist", "build", "out"]
                .into_iter()
                .find(|d| root.join(d).is_dir())
                .unwrap_or("dist")
        });
    }
    if let Some(project) = dotnet_project(root)? {
        detected.push("dotnet");
        steps.push(Step::command(&[
            "dotnet", "build", &project, "-c", "Release",
        ]));
        publishers.push(Publisher::Dotnet { project });
        artifact.get_or_insert("artifacts");
    }
    if root.join("pyproject.toml").is_file() {
        detected.push("python");
        steps.push(Step::command(&["python3", "-m", "build"]));
        publishers.push(Publisher::Python);
        artifact.get_or_insert("dist");
    }
    if root.join("go.mod").is_file() {
        detected.push("go");
        steps.push(Step::command(&["mkdir", "-p", "bin"]));
        steps.push(Step::command(&["go", "build", "-o", "bin/", "./..."]));
        artifact.get_or_insert("bin");
    }
    if steps.is_empty() && root.join("Makefile").is_file() {
        detected.push("make");
        steps.push(Step::command(&["make"]));
    }

    let mut jobs = Vec::new();
    if !steps.is_empty() {
        let build = if steps.len() == 1 && steps[0].unless_dir.is_none() {
            Recipe::Argv(steps.remove(0).argv)
        } else {
            Recipe::Steps(steps)
        };
        jobs.push(("build", build));
    }
    if !publishers.is_empty() {
        jobs.push(("publish", Recipe::Publish(publishers)));
    }
    if root.join("Dockerfile").is_file() {
        detected.push("docker");
        jobs.push(("image", Recipe::Image { repo: repo.into() }));
    }
    if let Some(dir) = artifact {
        jobs.push((
            "ship",
            Recipe::Ship {
                repo: repo.into(),
                artifact: dir.into(),
            },
        ));
    }
    if jobs.is_empty() {
        return Err(io::Error::other(format!("no manifest at {} (Cargo.toml, package.json, *.sln, pyproject.toml, go.mod, Makefile, Dockerfile)", root.display())));
    }
    Ok(Project { detected, jobs })
}

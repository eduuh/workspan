use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use bn_core::cmds::build::{detect, Project};
use bn_core::resolver::{self, Resolved};
use clap::Parser;
use tempfile::NamedTempFile;

#[derive(Parser)]
#[command(name = "workspan cmd setup-workspan")]
struct Setup {
    /// Show the proposed files and optional MCP action without writing anything.
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Replace existing declarative jobs. User scripts always take precedence.
    #[arg(short = 'f', long)]
    force: bool,
    #[arg(long, value_parser = ["claude", "copilot"])]
    mcp: Option<String>,
}

pub(super) fn parse(args: &[String], cwd: &Path, ctx: Option<&Resolved>) -> i32 {
    let options = match Setup::try_parse_from(
        std::iter::once("setup-workspan").chain(args.iter().map(String::as_str)),
    ) {
        Ok(options) => options,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    let Some(root) = resolver::repo_root(cwd) else {
        eprintln!("setup-workspan: not inside a git worktree");
        return 2;
    };
    let repo = ctx
        .map(|ctx| ctx.repo.as_str())
        .or_else(|| root.file_name().and_then(|name| name.to_str()))
        .unwrap_or("project");
    match options.setup(&root, repo) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("setup-workspan: {error}");
            1
        }
    }
}

impl Setup {
    fn setup(&self, root: &Path, repo: &str) -> io::Result<i32> {
        let project = detect(root, repo)?;
        println!(
            "setup-workspan: {repo} — detected: {}",
            project.detected.join(" ")
        );
        self.write_jobs(root, project)?;
        if let Some(harness) = &self.mcp {
            if self.dry_run {
                println!("  would run: workspan setup mcp init {harness}");
            } else {
                let status = Command::new(std::env::current_exe()?)
                    .args(["setup", "mcp", "init", harness])
                    .current_dir(root)
                    .env("BN_NO_CATCHUP", "1")
                    .status()?;
                if !status.success() {
                    return Ok(status.code().unwrap_or(1));
                }
            }
        }
        if !self.dry_run {
            println!("next: try 'workspan build', then commit .bn/jobs");
        }
        Ok(0)
    }

    fn write_jobs(&self, root: &Path, project: Project) -> io::Result<()> {
        let mut dir = root.to_owned();
        for part in [".bn", "jobs"] {
            dir.push(part);
            match dir.symlink_metadata() {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::other(format!(
                        "expected a real directory: {}",
                        dir.display()
                    )))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if !self.dry_run {
                        fs::create_dir(&dir)?;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        for (name, recipe) in project.jobs {
            let path = dir.join(format!("{name}.json"));
            let display = format!(".bn/jobs/{name}.json");
            match dir.join(format!("{name}.sh")).symlink_metadata() {
                Ok(_) => {
                    println!("  kept   .bn/jobs/{name}.sh (script takes precedence)");
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let replace = match path.symlink_metadata() {
                Ok(meta) if !meta.is_file() => {
                    return Err(io::Error::other(format!(
                        "not a regular job file: {display}"
                    )))
                }
                Ok(_) if !self.force => {
                    println!("  kept   {display} (exists; -f to replace)");
                    continue;
                }
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => return Err(e),
            };
            let text = serde_json::to_string_pretty(&recipe)?;
            if self.dry_run {
                println!("  would write {display}:");
                for line in text.lines() {
                    println!("    | {line}");
                }
                continue;
            }
            let mut file = NamedTempFile::new_in(&dir)?;
            writeln!(file, "{text}")?;
            if replace {
                file.persist(&path)?;
            } else {
                file.persist_noclobber(&path)?;
            }
            println!("  wrote  {display}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::cmds::build::Recipe;

    #[test]
    fn preview_is_passive_and_install_keeps_private_packages_and_script_overrides() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = 'demo'\npublish = false\n",
        )
        .unwrap();
        fs::write(root.join("Cargo.lock"), "").unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"private":true,"scripts":{"build":"custom"}}"#,
        )
        .unwrap();
        fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        fs::write(root.join("Dockerfile"), "").unwrap();
        let preview = Setup::try_parse_from(["setup", "--dry-run", "--mcp", "copilot"]).unwrap();
        preview.setup(root, "demo").unwrap();
        assert!(!root.join(".bn").exists());
        let install = Setup::try_parse_from(["setup", "--force"]).unwrap();
        let jobs = root.join(".bn/jobs");
        fs::create_dir_all(&jobs).unwrap();
        fs::write(jobs.join("ship.sh"), "# user job").unwrap();
        install.setup(root, "demo").unwrap();
        assert_eq!(
            fs::read_to_string(jobs.join("ship.sh")).unwrap(),
            "# user job"
        );
        assert!(!jobs.join("ship.json").exists());
        assert!(!jobs.join("publish.json").exists());
        assert!(jobs.join("image.json").is_file());
        let build: Recipe =
            serde_json::from_slice(&fs::read(jobs.join("build.json")).unwrap()).unwrap();
        fs::create_dir(root.join("node_modules")).unwrap();
        let mut calls = Vec::new();
        build
            .execute(root, &[], &mut |args| {
                calls.push(args.to_vec());
                Ok(0)
            })
            .unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], ["cargo", "build", "--release", "--locked"]);
        assert_eq!(calls[1], ["pnpm", "run", "build"]);
    }

    #[test]
    fn force_never_writes_through_a_linked_jobs_directory() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        fs::write(root.join("Makefile"), "").unwrap();
        fs::create_dir(root.join(".bn")).unwrap();
        fs::create_dir(root.join("outside")).unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join(".bn/jobs")).unwrap();
        let setup = Setup::try_parse_from(["setup", "-f"]).unwrap();
        assert!(setup.setup(root, "test").is_err());
        assert!(!root.join("outside/build.json").exists());
    }
}

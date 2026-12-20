//! `workspan build` + target-context resolution helpers.
use crate::*;
use bn_core::cmds::build::{resolve, Target};
use std::io;
use std::path::Path;

/// `workspan build [name] [--repo R --branch B] [-- <args…>]` resolves `<name>.sh` or `<name>.json`
/// in branch → project → repo → global order. Scripts retain the caller's cwd. Project
/// recipes run at the worktree root, even when invoked from a nested directory.
///
/// An explicit `--repo`/`--branch` pair replaces cwd resolution, which is what lets the pool warm
/// build a slot at all — a pool slot is a *detached* checkout, so `git branch --show-current` is
/// empty there and cwd resolution fails.
pub(crate) fn run_build_cmd(
    cfg: &Config,
    name: Option<String>,
    repo: Option<String>,
    branch: Option<String>,
    argv: &[String],
    json: bool,
) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let ctx = match resolver::resolve_target(cfg, &cwd, repo, branch) {
        Ok(ctx) => ctx,
        Err(resolver::ContextError::PartialTarget) => {
            return build_failure(
                json,
                "bad_target",
                "workspan build: --branch needs --repo",
                2,
            );
        }
        Err(resolver::ContextError::NotInGitRepo) => {
            return build_failure(
                json,
                "not_in_git_repo",
                "workspan build: not in a git repo (on a detached HEAD? pass --repo/--branch)",
                2,
            );
        }
    };
    let job = name.as_deref().unwrap_or("build");
    let result = match resolve(cfg, &ctx, job, &cwd) {
        Ok(Some(Target::Script(script))) => launch(
            std::process::Command::new("/bin/sh").arg(script).args(argv),
            &cwd,
            json,
        ),
        Ok(Some(Target::Declarative { recipe, cwd })) => recipe.execute(&cwd, argv, &mut |args| {
            launch(
                std::process::Command::new(&args[0]).args(&args[1..]),
                &cwd,
                json,
            )
        }),
        Ok(None) => {
            let repo_dir = cfg.notes_dir_for(&ctx.repo).join("jobs").join(&ctx.repo);
            return build_failure(
                json,
                "missing_job",
                &format!(
                    "workspan build: no '{job}' script or recipe for {} — create {}/{job}.sh (synced to every \
                     machine through the notes repo), or commit .bn/jobs/{job}.json in the project",
                    ctx.repo,
                    repo_dir.display(),
                ),
                2,
            );
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(code) => {
            if json {
                println!(
                    "{}",
                    Envelope::success("build", serde_json::json!({ "job": job, "code": code }))
                        .to_json()
                );
            }
            code
        }
        Err(e) => {
            let (reason, code) = match e.kind() {
                io::ErrorKind::InvalidInput => ("bad_job", 2),
                io::ErrorKind::NotFound => ("io", 127),
                io::ErrorKind::PermissionDenied => ("io", 126),
                _ => ("io", 1),
            };
            build_failure(json, reason, &format!("workspan build: {job}: {e}"), code)
        }
    }
}

fn launch(cmd: &mut std::process::Command, cwd: &Path, json: bool) -> io::Result<i32> {
    cmd.current_dir(cwd)
        .env("PATH", crate::cmd::cron::job_path());
    let status = if json {
        let output = cmd.output()?;
        relay_build_output_to_stderr(&output.stdout, &output.stderr);
        output.status
    } else {
        cmd.status()?
    };
    Ok(status.code().unwrap_or(1))
}

fn build_failure(json: bool, code: &str, msg: &str, exit: i32) -> i32 {
    if json {
        println!("{}", Envelope::failure("build", code, msg).to_json());
    } else {
        eprintln!("{msg}");
    }
    exit
}

fn relay_build_output_to_stderr(stdout: &[u8], stderr: &[u8]) {
    use std::io::Write;

    let mut out = std::io::stderr();
    let _ = out.write_all(stdout);
    let _ = out.write_all(stderr);
}

/// Explicit `--repo`/`--branch` win (for cron); otherwise resolve from the current dir.
/// `None` when neither is available — only global jobs are then in scope.
pub(crate) fn target_ctx(
    cfg: &Config,
    repo: Option<String>,
    branch: Option<String>,
) -> Option<Resolved> {
    match target_ctx_result(cfg, repo, branch) {
        Ok(ctx) => Some(ctx),
        Err(resolver::ContextError::PartialTarget) => fail("workspan: --branch needs --repo"),
        Err(resolver::ContextError::NotInGitRepo) => None,
    }
}

pub(crate) fn target_ctx_result(
    cfg: &Config,
    repo: Option<String>,
    branch: Option<String>,
) -> Result<Resolved, resolver::ContextError> {
    let cwd = std::env::current_dir().unwrap_or_default();
    resolver::resolve_target(cfg, &cwd, repo, branch)
}

pub(crate) fn target_ctx_or_exit(
    cfg: &Config,
    repo: Option<String>,
    branch: Option<String>,
    command: &str,
    not_in_git: &str,
) -> Resolved {
    match target_ctx_result(cfg, repo, branch) {
        Ok(ctx) => ctx,
        Err(resolver::ContextError::PartialTarget) => fail(&format!(
            "{command}: --repo and --branch must be given together"
        )),
        Err(resolver::ContextError::NotInGitRepo) => fail(not_in_git),
    }
}

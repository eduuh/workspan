use std::path::{Path, PathBuf};

use bn_core::resolver::Resolved;
use bn_core::tmux::{tmux_try, TmuxError};
use clap::Parser;

#[derive(Parser)]
#[command(name = "workspan cmd window", trailing_var_arg = true)]
struct Window {
    #[arg(short = 'n')]
    name: Option<String>,
    #[arg(short = 'd')]
    dir: Option<PathBuf>,
    #[arg(short = 'f')]
    focus: bool,
    command: Vec<String>,
}

const TARGET: &str = "#{session_name}:#{window_index}\t#{session_id}\t#{window_id}\t#{pane_id}";

pub(super) fn parse(args: &[String], cwd: &Path, ctx: Option<&Resolved>) -> i32 {
    let options = match Window::try_parse_from(
        std::iter::once("window").chain(args.iter().map(String::as_str)),
    ) {
        Ok(options) => options,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    let inside = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    match options.open(cwd, ctx, inside, |args| tmux_try(args)) {
        Ok(target) => {
            println!("{target}");
            0
        }
        Err(e) => {
            eprintln!("window: {e}");
            match e {
                TmuxError::NotInstalled | TmuxError::NoTarget(_) => 2,
                _ => 1,
            }
        }
    }
}

impl Window {
    fn open(
        &self,
        cwd: &Path,
        ctx: Option<&Resolved>,
        inside: bool,
        mut tmux: impl FnMut(&[&str]) -> Result<String, TmuxError>,
    ) -> Result<String, TmuxError> {
        let dir = self
            .dir
            .as_ref()
            .map_or_else(|| cwd.to_owned(), |dir| cwd.join(dir));
        if !dir.is_dir() {
            return Err(TmuxError::NoTarget(format!(
                "no such directory: {}",
                dir.display()
            )));
        }
        let name = self
            .name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.command
                    .first()
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| dir.file_name().and_then(|s| s.to_str()))
            .unwrap_or("/");
        let repo = ctx.map(|ctx| ctx.repo.as_str()).unwrap_or("");
        let repo_session = repo.replace(['.', ':'], "_");
        let mut session = None;
        if !repo.is_empty() {
            match tmux(&["has-session", "-t", &format!("={repo_session}")]) {
                Ok(_) => session = Some(repo_session.clone()),
                Err(TmuxError::NoServer | TmuxError::NoTarget(_)) => {}
                Err(e) => return Err(e),
            }
        }
        if session.is_none() && inside {
            let current = match std::env::var("TMUX_PANE") {
                Ok(pane) if !pane.is_empty() => {
                    tmux(&["display-message", "-p", "-t", &pane, "#{session_name}"])?
                }
                _ => tmux(&["display-message", "-p", "#{session_name}"])?,
            };
            if !current.trim_end().is_empty() {
                session = Some(current.trim_end().to_owned());
            }
        }
        let path = dir.to_string_lossy();
        let created = if let Some(session) = session {
            tmux(&[
                "new-window",
                "-d",
                "-P",
                "-F",
                TARGET,
                "-t",
                &format!("={session}:"),
                "-n",
                name,
                "-c",
                &path,
            ])?
        } else if !repo.is_empty() {
            tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                TARGET,
                "-s",
                &repo_session,
                "-n",
                name,
                "-c",
                &path,
            ])?
        } else {
            return Err(TmuxError::NoTarget(
                "not in tmux and not in a repo, so no session to open it in".into(),
            ));
        };
        // Window indices can change between creation and tagging. Use the IDs returned
        // by the same tmux operation and keep the display target only for the caller.
        let fields: Vec<_> = created.trim_end().split('\t').collect();
        let [target, session, window, pane] = fields.as_slice() else {
            return Err(TmuxError::Failed(
                "tmux did not return a window target".into(),
            ));
        };
        if let Some(ctx) = ctx {
            for (key, value) in [("@bn_repo", &ctx.repo), ("@bn_branch", &ctx.branch)] {
                if !value.is_empty() {
                    tmux(&["set-option", "-w", "-t", window, key, value])?;
                }
            }
        }
        if !self.command.is_empty() {
            // Type the caller's command into the new shell so the window stays open.
            let line = self.command.join(" ");
            tmux(&["send-keys", "-t", pane, "-l", "--", &line])?;
            tmux(&["send-keys", "-t", pane, "Enter"])?;
        }
        if self.focus {
            tmux(&["select-window", "-t", window])?;
            if inside {
                tmux(&["switch-client", "-t", session])?;
            }
        }
        Ok((*target).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_a_detached_repo_window_and_targets_its_ids_even_when_the_index_changes() {
        let ctx = Resolved {
            repo: "demo.app".into(),
            branch: "feature".into(),
        };
        let options =
            Window::try_parse_from(["window", "-n", "test", "--", "cargo", "test"]).unwrap();
        let mut calls = Vec::new();
        let target = options
            .open(Path::new("."), Some(&ctx), true, |args| {
                calls.push(args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
                Ok(if args[0] == "new-window" {
                    "demo_app:4\t$7\t@1\t%9\n".into()
                } else {
                    String::new()
                })
            })
            .unwrap();
        assert_eq!(target, "demo_app:4");
        assert_eq!(calls[0], ["has-session", "-t", "=demo_app"]);
        assert!(calls[1].iter().any(|arg| arg == "=demo_app:"));
        assert!(calls
            .iter()
            .any(|args| args == &["set-option", "-w", "-t", "@1", "@bn_branch", "feature"]));
        assert!(calls
            .iter()
            .any(|args| args == &["send-keys", "-t", "%9", "-l", "--", "cargo test"]));
        assert!(!calls
            .iter()
            .any(|args| args[0] == "select-window" || args[0] == "switch-client"));
    }
}

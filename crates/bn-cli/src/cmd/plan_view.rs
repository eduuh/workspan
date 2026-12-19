//! `workspan plan view [--host <machine>] [--port <n>]`: see a plan's HTML here, wherever it was made.
//!
//! An agent drafts plans as HTML in its branch note folder. On another machine that folder is out
//! of reach of this machine's browser, and forwarding a port is overkill for a static file. This
//! copies the newest `*.html` from the branch's note folder (on `--host`, over the shared ssh
//! connection) and opens it in the local browser. `--port <n>` is for a live page instead (a Lavish
//! session, a dev server): it forwards that port from the machine and opens
//! `http://localhost:<n>`, forwarding again after a drop until Ctrl-C.

use bn_core::resolver::{Config, Resolved};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(test)]
use std::time::Duration;

const NOPLAN: i32 = 5;
const HEADER: &[u8] = b"WORKSPAN-PLAN/1\n";

/// Newest `*.html` at most three levels under `dir`.
fn newest_html(dir: &Path) -> Option<PathBuf> {
    fn walk(dir: &Path, depth: u8, best: &mut Option<(std::time::SystemTime, PathBuf)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() && depth < 3 {
                walk(&p, depth + 1, best);
            } else if kind.is_file() && p.extension().is_some_and(|x| x == "html") {
                if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                    if best.as_ref().is_none_or(|(t, _)| m > *t) {
                        *best = Some((m, p));
                    }
                }
            }
        }
    }
    let mut best = None;
    walk(dir, 0, &mut best);
    best.map(|(_, p)| p)
}

fn remote_html(cfg: &Config, ctx: &Resolved) -> Option<PathBuf> {
    // Notes outlive checkouts. Never create a worktree just to read an artifact.
    let safe = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && !s.contains('\\')
            && !s.chars().any(char::is_control)
    };
    if !safe(&ctx.repo) || ctx.repo.contains('/') || !ctx.branch.split('/').all(safe) {
        return None;
    }
    let mut dir = cfg.notes_dir_for(&ctx.repo).join(cfg.machine());
    for part in std::iter::once(ctx.repo.as_str()).chain(ctx.branch.split('/')) {
        dir.push(part);
        if !dir.symlink_metadata().ok()?.is_dir() {
            return None;
        }
    }
    newest_html(&dir)
}

pub(crate) fn serve(cfg: &Config, ctx: &Resolved) {
    let Some(path) = remote_html(cfg, ctx) else {
        std::process::exit(NOPLAN);
    };
    let mut input = std::fs::File::open(path).unwrap_or_else(|e| fail(&e.to_string()));
    let mut out = io::stdout().lock();
    out.write_all(HEADER)
        .and_then(|_| io::copy(&mut input, &mut out))
        .unwrap_or_else(|e| fail(&e.to_string()));
}

/// Open a file or URL in this machine's browser: the Windows one from WSL, else `open` / `xdg-open`.
pub(super) fn open_here(target: &str) -> bool {
    let wsl = std::fs::read_to_string("/proc/version")
        .is_ok_and(|v| v.to_lowercase().contains("microsoft"));
    let run = |bin: &str, arg: &str| {
        Command::new(bin)
            .arg(arg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    };
    if wsl {
        if run("wslview", target) {
            return true;
        }
        // explorer.exe needs a Windows path for a file; a URL goes as it is.
        let arg = if target.contains("://") {
            target.to_string()
        } else {
            Command::new("wslpath")
                .args(["-w", target])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_else(|| target.to_string())
        };
        // explorer.exe exits 1 even when it opened the page, so only a failure to start counts.
        return run("explorer.exe", &arg);
    }
    if cfg!(target_os = "macos") {
        return run("open", target);
    }
    run("xdg-open", target)
}

fn ssh_capture(host: &str, ctx: &Resolved) -> std::io::Result<std::process::Output> {
    crate::cmd::agent::shared_ssh(host, 15)
        .arg(bn_core::worker::transport::build_remote_command(&[
            "workspan",
            "plan",
            "html-v1",
            "--",
            &ctx.repo,
            &ctx.branch,
        ]))
        .stdin(Stdio::null())
        .output()
}

fn fail(msg: &str) -> ! {
    eprintln!("workspan plan view: {msg}");
    std::process::exit(1);
}

pub(crate) fn run(cfg: &Config, ctx: &Resolved, host: Option<&str>, port: Option<u16>) -> ! {
    if let Some(h) = host {
        if !crate::cmd::agent::safe_ssh_host(h) {
            fail(&format!("'{h}' is not an ssh host alias"));
        }
    }
    match (host, port) {
        #[cfg(unix)]
        (Some(h), Some(p)) => match super::ports::plan_view(cfg, h, p) {
            Ok(()) => std::process::exit(0),
            Err(message) => fail(&message),
        },
        #[cfg(not(unix))]
        (Some(_), Some(_)) => fail("managed ports require Unix sockets and tmux; use WSL"),
        (None, Some(p)) => {
            open_here(&format!("http://localhost:{p}"));
            std::process::exit(0);
        }
        (None, None) => {
            let Some(file) = newest_html(&cfg.artifact_dir(ctx)) else {
                fail("no plan HTML in this branch's note folder yet");
            };
            println!("{}", file.display());
            std::process::exit(if open_here(&file.to_string_lossy()) {
                0
            } else {
                1
            });
        }
        (Some(h), None) => {
            let out = ssh_capture(h, ctx).unwrap_or_else(|e| fail(&format!("ssh: {e}")));
            if !out.status.success() {
                match out.status.code() {
                    Some(NOPLAN) => fail(&format!("{} has no plan HTML on {h} yet", ctx.branch)),
                    Some(255) => fail(&format!("could not reach {h} over ssh")),
                    Some(2 | 127) => {
                        fail(&format!("{h} needs a compatible Workspan for plan HTML"))
                    }
                    c => fail(&format!("the remote step failed (exit {c:?})")),
                }
            }
            let body = out
                .stdout
                .strip_prefix(HEADER)
                .unwrap_or_else(|| fail("invalid plan HTML reply"));
            let dir = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .filter(|d| d.is_dir())
                .unwrap_or_else(std::env::temp_dir);
            let mut file = tempfile::Builder::new()
                .prefix("workspan-plan-")
                .suffix(".html")
                .tempfile_in(dir)
                .unwrap_or_else(|e| fail(&e.to_string()));
            file.write_all(body)
                .unwrap_or_else(|e| fail(&e.to_string()));
            let (_, local) = file.keep().unwrap_or_else(|e| fail(&e.to_string()));
            println!("{}", local.display());
            std::process::exit(if open_here(&local.to_string_lossy()) {
                0
            } else {
                1
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_html_wins_and_other_files_are_ignored() {
        let dir = std::env::temp_dir().join(format!("bn-plan-view-{}", std::process::id()));
        let sub = dir.join("plans");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("old.html"), "a").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(sub.join("new.html"), "b").unwrap();
        std::fs::write(sub.join("notes.md"), "c").unwrap();
        assert_eq!(newest_html(&dir), Some(sub.join("new.html")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

//! `workspan edit remote <machine>`: this machine's nvim window, that machine's nvim.
//!
//! The editor runs on the remote machine, headless and listening on a socket, in a tmux window
//! there (session `bn-remote-edit`), so its buffers, undo, LSP and git are the remote checkout's
//! and survive any connection. This side forwards the socket over its own ssh connection and runs
//! `nvim --remote-ui` on it. When the UI ends, what happened decides the next step:
//! - the forward died with it: the connection dropped, so connect again (the editor is untouched);
//! - the forward is still up and the remote nvim is gone: you quit (`:qa`), so stop;
//! - the forward is still up and the remote nvim is alive: you detached (`:detach`), so stop.
//!   `workspan edit remote` again picks up the same editor.
//!
//! A branch whose worktree already has a `workspan edit` nvim on that machine (`@bn_nvim_sock`) reuses
//! it, so the pane there and the window here are one editor.

use std::process::{Command, Stdio};

/// Exit code of the remote script when nvim did not come up on its socket.
const NOSTART: i32 = 4;

/// The script run on the remote machine: find or make the checkout, find a live editor socket for
/// it or start one, and print `SOCK=<path>`.
pub(crate) fn remote_script(root: &str, repo: &str, branch: &str, window: &str) -> String {
    let q = crate::wt::shq;
    format!(
        r#"export PATH="$HOME/.local/bin:$HOME/.bn/bin:$PATH"
root={root}; repo={repo}; branch={branch}; win={win}
{checkout}
alive() {{ [ -S "$1" ] && nvim --server "$1" --remote-expr 1 >/dev/null 2>&1; }}
sock=$(tmux list-windows -a -F '#{{@bn_worktree}}	#{{@bn_nvim_sock}}' 2>/dev/null | awk -F'	' -v w="$wt" '$1 == w && $2 != "" {{print $2; exit}}')
alive "$sock" || sock="/tmp/bn-nvim-$(id -u)-$repo-$win.sock"
if ! alive "$sock"; then
  rm -f "$sock"
  tmux has-session -t '=bn-remote-edit' 2>/dev/null || tmux new-session -d -s bn-remote-edit -n home
  tmux new-window -d -t '=bn-remote-edit:' -n "$repo-$win" -c "$wt" "nvim --headless --listen '$sock'"
  i=0; until alive "$sock" || [ $i -ge 40 ]; do sleep 0.5; i=$((i + 1)); done
  alive "$sock" || {{ echo NOSTART; exit {NOSTART}; }}
fi
echo "SOCK=$sock""#,
        root = q(root),
        repo = q(repo),
        branch = q(branch),
        win = q(window),
        checkout = crate::cmd::agent::remote::checkout_snippet(),
    )
}

/// The local loop: forward the socket, run the UI, and connect again only after a drop.
fn ui_loop(host: &str, remote: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::time::{Duration, Instant};
    let mut delay = 3;
    loop {
        let dir = tempfile::Builder::new()
            .prefix("ws-ui-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let local = dir.path().join("nvim");
        let mut ssh = Command::new("ssh")
            .args([
                "-N",
                "-oControlPath=none",
                "-oExitOnForwardFailure=yes",
                "-oBatchMode=yes",
                "-oConnectTimeout=10",
                "-oServerAliveInterval=15",
                "-oServerAliveCountMax=4",
                "-L",
            ])
            .arg(format!("{}:{remote}", local.display()))
            .args(["--", host])
            .stdin(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let result = loop {
            if ssh.try_wait()?.is_some() {
                break None;
            }
            if local
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_socket())
            {
                delay = 3;
                break Some(
                    Command::new("nvim")
                        .args(["--remote-ui", "--server"])
                        .arg(&local)
                        .status(),
                );
            }
            if Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        if ssh.try_wait()?.is_none() {
            let _ = ssh.kill();
            ssh.wait()?;
            if let Some(status) = result {
                status?;
                let check = bn_core::worker::transport::build_remote_command(&[
                    "nvim",
                    "--server",
                    remote,
                    "--remote-expr",
                    "1",
                ]);
                if crate::cmd::agent::shared_ssh(host, 10)
                    .arg(check)
                    .stdin(Stdio::null())
                    .output()
                    .is_ok_and(|o| o.status.success())
                {
                    eprintln!("workspan: detached; the editor keeps running on {host}.");
                } else {
                    eprintln!("workspan: editor on {host} quit or is unreachable.");
                }
                return Ok(());
            }
        }
        eprintln!("workspan: lost {host}; reconnecting to the editor in {delay}s (Ctrl-C to stop)");
        std::thread::sleep(Duration::from_secs(delay));
        delay = (delay * 2).min(30);
    }
}

/// Pull the socket path out of what the remote script printed.
pub(crate) fn parse_sock(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("SOCK=").map(str::to_string))
        .filter(|s| s.starts_with('/') && !s.contains(':') && !s.chars().any(char::is_control))
}

/// `workspan edit remote <machine>` from inside a worktree: never returns.
pub(crate) fn run(cfg: &bn_core::resolver::Config, host: &str) -> ! {
    if !crate::cmd::agent::safe_ssh_host(host) {
        eprintln!("workspan edit remote: '{host}' is not an ssh host alias");
        std::process::exit(2);
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let ctx = match bn_core::resolver::resolve(cfg, &cwd) {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("workspan edit remote: run it inside a worktree ({e:?})");
            std::process::exit(2);
        }
    };
    let root = cfg
        .hosts
        .get(host)
        .and_then(|e| e.repo_root.clone())
        .unwrap_or_else(|| cfg.worktree_dir.to_string_lossy().into_owned());
    let window = bn_core::orchestrate::tmux_window_name(&ctx.branch);
    let script = remote_script(&root, &ctx.repo, &ctx.branch, &window);
    let out = crate::cmd::agent::shared_ssh(host, 15)
        .arg(format!("sh -c {}", crate::wt::shq(&script)))
        .stdin(Stdio::null())
        .output();
    let (code, stdout) = match out {
        Ok(o) => (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        ),
        Err(e) => {
            eprintln!("workspan edit remote: ssh: {e}");
            std::process::exit(1);
        }
    };
    let Some(remote_sock) = parse_sock(&stdout) else {
        let why = match code {
            Some(3) => format!(
                "{} has no checkout on {host}, and none could be made (push it first)",
                ctx.branch
            ),
            Some(NOSTART) => {
                format!("nvim did not start on {host}; try `ssh {host} nvim --headless` to see why")
            }
            Some(255) => format!("could not reach {host} over ssh"),
            c => format!("the remote step failed (exit {c:?})"),
        };
        eprintln!("workspan edit remote: {why}");
        std::process::exit(1);
    };
    match ui_loop(host, &remote_sock) {
        Ok(()) => std::process::exit(0),
        Err(e) => crate::fail(&format!("workspan edit remote: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_remote_script_reuses_a_live_socket_before_starting_one() {
        let s = remote_script("/w", "bn", "feat/x", "feat-x");
        let reuse = s.find("@bn_nvim_sock").unwrap();
        let start = s.find("nvim --headless --listen").unwrap();
        assert!(reuse < start, "an existing editor is looked for first");
        assert!(s.contains("workspan wt add"), "a missing checkout is made");
        assert!(s.contains("echo \"SOCK=$sock\""));
    }

    #[test]
    fn the_socket_path_is_read_from_the_last_sock_line() {
        assert_eq!(
            parse_sock("motd\nSOCK=/tmp/a.sock\n"),
            Some("/tmp/a.sock".to_string())
        );
        assert_eq!(parse_sock("SOCK=relative"), None);
        assert_eq!(parse_sock("NOSTART"), None);
        assert_eq!(parse_sock("SOCK=/tmp/foo:3000"), None);
    }
}

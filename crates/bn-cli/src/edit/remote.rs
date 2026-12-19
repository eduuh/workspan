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

use crate::cmd::agent::remote;
use bn_core::editor;
use bn_core::tmux::{tmux_ok, tmux_try, TmuxError};
use std::io::{self, Error};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) fn alive(socket: &str) -> bool {
    remote::valid_socket(socket)
        && editor::remote_expr(Path::new(socket), "1", Duration::from_secs(2)).is_ok()
}

/// Reuse a worktree editor or a headless editor left running by an older peer.
fn existing(wt: &Path, name: &str) -> io::Result<Option<String>> {
    let rows = match tmux_try(&[
        "list-windows",
        "-a",
        "-F",
        "#{@bn_worktree}\t#{@bn_nvim_sock}",
    ]) {
        Ok(rows) => rows,
        Err(TmuxError::NoServer) => String::new(),
        Err(e) => return Err(Error::other(e)),
    };
    for (path, socket) in rows.lines().filter_map(|row| row.split_once('\t')) {
        if Path::new(path) == wt && alive(socket) {
            return Ok(Some(socket.to_owned()));
        }
    }
    let local = editor::socket_for(wt).to_string_lossy().into_owned();
    if alive(&local) {
        return Ok(Some(local));
    }
    if let Ok(id) = Command::new("id").arg("-u").output() {
        let uid = String::from_utf8_lossy(&id.stdout);
        let legacy = format!("/tmp/bn-nvim-{}-{name}.sock", uid.trim());
        if id.status.success() && alive(&legacy) {
            return Ok(Some(legacy));
        }
    }
    Ok(None)
}

pub(crate) fn setup(wt: &Path, repo: &str, window: &str) -> io::Result<String> {
    let name = format!("{repo}-{window}");
    if let Some(socket) = existing(wt, &name)? {
        return Ok(socket);
    }
    let path =
        editor::ensure_runtime_dir().join(format!("remote-{}.sock", editor::worktree_key(wt)));
    let socket = path.to_string_lossy().into_owned();
    if !remote::valid_socket(&socket) {
        return Err(Error::other("invalid editor socket path"));
    }
    if alive(&socket) {
        return Ok(socket);
    }
    if editor::nvim_alive(&path) {
        return Err(Error::other("the existing editor is not responding"));
    }
    super::session::clear_stale(&path);
    let session = ["has-session", "-t", "=bn-remote-edit"];
    if !tmux_ok(&session) {
        if let Err(e) = tmux_try(&["new-session", "-d", "-s", "bn-remote-edit", "-n", "home"]) {
            if !tmux_ok(&session) {
                return Err(Error::other(e));
            }
        }
    }
    tmux_try(&[
        "new-window",
        "-d",
        "-t",
        "=bn-remote-edit:",
        "-n",
        &name,
        "-c",
        &wt.to_string_lossy(),
        "--",
        "nvim",
        "--headless",
        "--listen",
        &socket,
    ])
    .map_err(Error::other)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !alive(&socket) {
        if Instant::now() >= deadline {
            return Err(Error::other(
                "nvim did not start; try `nvim --headless` on the peer",
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(socket)
}

/// The local loop: forward the socket, run the UI, and connect again only after a drop.
fn ui_loop(host: &str, remote: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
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
                if remote::editor_alive(host, remote) {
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
    let remote_sock = remote::editor_socket(cfg, host, &ctx.repo, &ctx.branch)
        .unwrap_or_else(|e| crate::fail(&format!("workspan edit remote: {host}: {e}")));
    match ui_loop(host, &remote_sock) {
        Ok(()) => std::process::exit(0),
        Err(e) => crate::fail(&format!("workspan edit remote: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarding_only_accepts_absolute_unix_socket_paths() {
        assert!(remote::valid_socket("/run/user/1000/editor.sock"));
        assert!(!remote::valid_socket("relative"));
        assert!(!remote::valid_socket("/foo:3000"));
        assert!(!remote::valid_socket("/foo\nbar"));
    }
}

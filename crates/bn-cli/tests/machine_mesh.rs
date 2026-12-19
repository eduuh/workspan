#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::{Command, Stdio};

struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        let home = tempfile::tempdir_in(".").unwrap();
        let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("git"))
            .find(|bin| bin.is_file())
            .unwrap();
        fs::create_dir(home.path().join("bin")).unwrap();
        fs::create_dir(home.path().join(".ssh")).unwrap();
        symlink(git.canonicalize().unwrap(), home.path().join("bin/git")).unwrap();
        Self(home)
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let root = self.0.path().canonicalize().unwrap();
        let mut command = Command::new(program);
        command
            .current_dir(&root)
            .env_clear()
            .env("PATH", root.join("bin"))
            .env("HOME", &root)
            .env("TMPDIR", &root)
            .env("TMUX_TMPDIR", &root)
            .env("BN_NOTES_DIR", root.join("notes"))
            .env("BN_TUNNEL_NAME", "laptop")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", &root);
        command
    }

    fn machine(&self, args: &[&str]) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_workspan"));
        command.arg("machine").args(args);
        command
    }
}

#[test]
fn fleet_keeps_offline_rows_and_upgrade_refuses_unmanaged_targets() {
    let home = Home::new();
    fs::write(
        home.0.path().join(".ssh/config"),
        "# >>> bn mesh desk >>>\nHost desk\n  HostName desk.invalid\n# <<< bn mesh desk <<<\nHost personal\n",
    ).unwrap();
    let result = home
        .machine(&["fleet", "test-repo", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let response: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let rows = response["data"]["machines"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0]["status"]["version"].is_string());
    assert_eq!(rows[1]["host"], "desk");
    assert_eq!(rows[1]["error"], "unreachable");
    let refused = home
        .machine(&[
            "upgrade",
            "personal",
            "/release",
            "--revision",
            &"a".repeat(40),
            "--manifest-sha256",
            &"a".repeat(64),
            "--apply",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stdout).contains("managed mesh host"));
}

#[test]
fn wsl_preview_needs_no_windows_tools_or_local_registration() {
    let home = Home::new();
    let preview = home
        .machine(&["wsl", "boot", "--dry-run"])
        .env("BN_WSL_DISTRO", "Ubuntu-24.04")
        .output()
        .unwrap();
    assert!(preview.status.success(), "{preview:?}");
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(
        text.contains("Ubuntu-24.04") && text.contains("S4U"),
        "{text}"
    );
    assert!(!home.0.path().join(".config/bn/wsl").exists());
}

#[test]
fn interactive_setup_refuses_pipes_before_mutation_but_can_preview() {
    let home = Home::new();
    let preview = home
        .machine(&["setup", "--interactive", "--dry-run", "--connect-only"])
        .output()
        .unwrap();
    assert!(preview.status.success(), "{preview:?}");
    assert!(String::from_utf8_lossy(&preview.stdout).contains("would ask"));
    let denied = home
        .machine(&["setup", "--interactive", "--connect-only"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("needs a terminal"),
        "{denied:?}"
    );
    assert!(!home.0.path().join(".config/bn/tunnel.conf").exists());
    assert!(!home
        .0
        .path()
        .join(".cache/bn/machine-maintain.lock")
        .exists());
}

#[test]
fn preview_is_read_only_and_an_offline_setup_still_honors_opt_out() {
    let home = Home::new();
    let path = home.0.path().join(".config/bn/tunnel.conf");
    let preview = home
        .machine(&["setup", "--dry-run", "--connect-only"])
        .env("BN_TUNNEL_LOGIN", "microsoft")
        .output()
        .unwrap();
    assert!(preview.status.success(), "{preview:?}");
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(
        text.contains("devtunnel missing") && text.contains("devtunnel user login -d"),
        "{text}"
    );
    assert!(!text.contains("sshd missing"), "{text}");
    let check = home
        .machine(&["setup", "--check", "--connect-only"])
        .output()
        .unwrap();
    assert!(!check.status.success());
    assert!(
        String::from_utf8_lossy(&check.stderr).contains("tmux missing"),
        "{check:?}"
    );
    assert!(!path.exists());
    assert!(!home.0.path().join(".cache/bn/tunnel-report").exists());
    let setup = home
        .machine(&["setup", "--connect-only", "--nick", "lab"])
        .output()
        .unwrap();
    assert!(!setup.status.success());
    assert!(
        String::from_utf8_lossy(&setup.stderr).contains("devtunnel"),
        "{setup:?}"
    );
    let first = fs::read_to_string(&path).unwrap();
    let retry = home.machine(&["setup"]).output().unwrap();
    assert!(!retry.status.success());
    assert_eq!(fs::read_to_string(path).unwrap(), first);
    assert!(
        first.contains("tunnelHost = off") && first.contains("tunnelNick = lab"),
        "{first}"
    );
    assert!(!home.0.path().join(".ssh/bn-sshd").exists());
}

#[test]
fn offline_watchdog_reports_only_health_even_when_account_lookup_fails() {
    let home = Home::new();
    let config = home.0.path().join(".config/bn");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("tunnel.conf"),
        "[bn]\ntunnelHost = off\ntunnelEnabled = true\ntunnelAccount = not-for-peers\n",
    )
    .unwrap();
    let output = home.machine(&["maintain", "--once"]).output().unwrap();
    assert!(!output.status.success());
    let path = home.0.path().join(".cache/bn/tunnel-report");
    let report = fs::read_to_string(path).unwrap();
    assert!(
        report.contains("\nrole=off\nhost=\nreason=Dev Tunnels unavailable"),
        "{report}"
    );
    let mut peer = home
        .machine(&["mesh-v1"])
        .env("SSH_CONNECTION", "fixture")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    peer.stdin
        .take()
        .unwrap()
        .write_all(br#""Report""#)
        .unwrap();
    let reply = peer.wait_with_output().unwrap();
    assert!(reply.status.success(), "{reply:?}");
    let data: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
    assert_eq!(data["Report"]["role"], "off");
    assert_eq!(data["Report"]["reason"], "service");
    assert!(!report.contains("not-for-peers") && !data.to_string().contains("not-for-peers"));
}

#[test]
fn peer_protocol_repeats_and_reverts_a_return_path_without_replacing_stowed_config() {
    let home = Home::new();
    let dir = home.0.path().join(".ssh");
    let path = dir.join("config");
    let original = "Host mine\n  User me\n";
    fs::write(dir.join("personal"), original).unwrap();
    fs::set_permissions(dir.join("personal"), fs::Permissions::from_mode(0o640)).unwrap();
    symlink("personal", &path).unwrap();
    fs::write(dir.join("id_ed25519.pub"), "ssh-ed25519 AAAApeer me\n").unwrap();
    let send = |body: &str| {
        let mut child = home
            .machine(&["mesh-v1"])
            .env("SSH_CONNECTION", "fixture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    for _ in 0..2 {
        let reply =
            send(r#"{"Install":{"name":"lab","target":"me@127.0.0.1:2835","reverse":true}}"#);
        assert_eq!(reply["Key"], "ssh-ed25519 AAAApeer");
    }
    let active = fs::read_to_string(&path).unwrap();
    assert_eq!(active.matches("HostKeyAlias bn-mesh-lab").count(), 1);
    send(r#"{"Remove":{"name":"lab"}}"#);
    assert!(path.is_symlink());
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o640);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn repeated_offline_maintenance_owns_one_watchdog_on_a_private_tmux_server() {
    let Some(tmux) = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("tmux"))
        .find(|p| p.is_file())
    else {
        return;
    };
    let home = Home::new();
    let root = home.0.path().canonicalize().unwrap();
    symlink(tmux.canonicalize().unwrap(), root.join("bin/tmux")).unwrap();
    let socket = root.join("mux");
    let server = || {
        let mut cmd = home.command(root.join("bin/tmux"));
        cmd.arg("-S").arg(&socket).args(["-f", "/dev/null"]);
        cmd
    };
    let start = server()
        .args([
            "new-session",
            "-d",
            "-s",
            "bn-tunnels",
            "-n",
            "parking",
            "--",
            "/bin/sleep",
            "60",
        ])
        .env("BN_TUNNEL_WATCH_SECONDS", "3600")
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");
    let cleanup = scopeguard(&server);
    fs::create_dir_all(root.join(".config/bn")).unwrap();
    fs::write(
        root.join(".config/bn/mesh.conf"),
        "[mesh \"station\"]\ntarget = me@station.invalid\nback = none\n",
    )
    .unwrap();
    let pass = || {
        let output = home
            .machine(&["maintain"])
            .env("TMUX", format!("{},1,0", socket.display()))
            .env("BN_TUNNEL_AUTO", "0")
            .env("BN_TUNNEL_WATCH_SECONDS", "3600")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let out = server()
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{session_name} #{pane_id} #{window_name} #{@workspan_mesh_owner}",
            ])
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.lines().all(|row| row.starts_with("workspan-tunnels ")),
            "{text}"
        );
        assert!(text.contains("parking"), "{text}");
        assert_eq!(text.matches("tunnel-watch").count(), 1, "{text}");
        assert!(text.contains(":\"Watch\""), "{text}");
        text
    };
    let first = pass();
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert_eq!(first, pass());
    assert_eq!(
        fs::read_to_string(root.join(".cache/bn/tunnels.status")).unwrap(),
        "station down\n"
    );
    drop(cleanup);
}

fn scopeguard(server: &impl Fn() -> Command) -> impl Drop {
    struct Guard(Command);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.arg("kill-server").output();
        }
    }
    Guard(server())
}

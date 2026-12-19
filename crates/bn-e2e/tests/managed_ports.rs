#![cfg(unix)]

use anyhow::{ensure, Context, Result};
use bn_e2e::{proof, shims::Behavior, Sandbox};
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

fn ports(sb: &Sandbox, args: &[&str]) -> Result<Value> {
    let run = sb.workspan(
        ["--json", "machine", "ports"]
            .into_iter()
            .chain(args.iter().copied()),
    )?;
    let response: Value = serde_json::from_str(&run.stdout).with_context(|| run.output())?;
    ensure!(
        run.code == Some(if response["ok"] == true { 0 } else { 1 }),
        "{}",
        run.output()
    );
    Ok(response)
}

fn success(sb: &Sandbox, args: &[&str]) -> Result<Value> {
    let response = ports(sb, args)?;
    ensure!(response["ok"] == true, "{args:?}: {response}");
    Ok(response["data"]["ports"].clone())
}

#[test]
#[ignore = "e2e: needs a built workspan binary and tmux"]
fn occupied_and_inherited_ports_are_not_adopted() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    fs::create_dir_all(sb.path("home/.ssh"))?;
    fs::write(
        sb.path("home/.ssh/config"),
        "Host fixture\n  HostName fixture.invalid\n  LocalForward 41234 127.0.0.1:41234\n",
    )?;
    let busy = TcpListener::bind(("127.0.0.1", 0))?;
    let port = busy.local_addr()?.port().to_string();
    let fixed = ports(&sb, &["forward", "fixture", &port, "--fixed"])?;
    ensure!(
        fixed["error"]["code"] == "port_in_use" && !fixed.to_string().contains("--local"),
        "{fixed}"
    );
    let flexible = ports(&sb, &["forward", "fixture", &port])?;
    ensure!(
        flexible["error"]["code"] == "port_in_use" && flexible.to_string().contains("--local"),
        "{flexible}"
    );
    drop(busy);
    let refused = ports(&sb, &["forward", "fixture", &port])?;
    ensure!(refused["error"]["code"] == "inherited_forward", "{refused}");
    ensure!(success(&sb, &["list"])? == serde_json::json!([]));
    Ok(())
}

// ProxyCommand connects the two ends by pipe. The test sshd never listens
// on a network interface and both keys exist only in this sandbox.
fn peer(sb: &Sandbox, sshd: &Path, reverse_port: &str) -> Result<()> {
    let dir = sb.path("home/.ssh");
    fs::create_dir_all(&dir)?;
    for key in ["server", "client"] {
        let status = sb
            .command(Path::new("ssh-keygen"))
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(dir.join(key))
            .status()?;
        ensure!(status.success(), "cannot prepare SSH fixture");
    }
    let server = fs::read_to_string(dir.join("server.pub"))?;
    fs::write(dir.join("known"), format!("fixture.invalid {server}"))?;
    let root = dir.display();
    let cli = sb.path("home/.config/bn/workspan");
    fs::write(dir.join("sshd_config"), format!(
        "HostKey {root}/server\nAuthorizedKeysFile {root}/client.pub\nStrictModes no\nAuthenticationMethods publickey\n\
         PasswordAuthentication no\nAllowTcpForwarding yes\nAllowStreamLocalForwarding yes\n\
         GatewayPorts yes\nForceCommand {} machine ports relay {reverse_port}\n", cli.display()))?;
    fs::write(dir.join("config"), format!(
        "Host fixture\n  HostName fixture.invalid\n  IdentityAgent none\n  IdentitiesOnly yes\n\
         IdentityFile {root}/client\n  UserKnownHostsFile {root}/known\n  GlobalKnownHostsFile /dev/null\n\
         ProxyCommand {} -i -e -f {root}/sshd_config\n", sshd.display()))?;
    Ok(())
}

fn free_port() -> Result<String> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?
        .port()
        .to_string())
}

fn request(port: &str) -> Result<()> {
    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    stream.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    ensure!(
        response.ends_with("fixture"),
        "incorrect destination: {response}"
    );
    Ok(())
}

fn break_transport(sb: &Sandbox) -> Result<()> {
    let dir = if cfg!(target_os = "macos") {
        "home/Library/Caches/bn/ports"
    } else {
        "home/.cache/bn/ports"
    };
    let mut runtime = sb.path(dir);
    if runtime.as_os_str().len() > 70 {
        let key = bn_core::hash::fnv1a64(runtime.as_os_str().as_encoded_bytes());
        runtime = format!("/tmp/ws-ports-{key:016x}").into();
    }
    let controls: Vec<_> = fs::read_dir(runtime)?
        .filter_map(|entry| entry.ok().map(|e| e.path().join("ctl")))
        .filter(|path| path.exists())
        .collect();
    ensure!(
        controls.len() == 1,
        "expected one shared master: {controls:?}"
    );
    let status = sb
        .command(Path::new("ssh"))
        .args(["-F", "/dev/null", "-S"])
        .arg(&controls[0])
        .args(["-O", "exit", "--", "fixture"])
        .output()?;
    ensure!(status.status.success(), "could not stop the fixture master");
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary, tmux and OpenSSH"]
fn forwards_share_one_transport_and_restore_only_pins() -> Result<()> {
    let Some(sshd) = ["/usr/bin/sshd", "/usr/sbin/sshd"]
        .map(Path::new)
        .into_iter()
        .find(|p| p.is_file())
    else {
        eprintln!("skipping: no test sshd");
        return Ok(());
    };
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    let service = TcpListener::bind(("127.0.0.1", 0))?;
    let remote = service.local_addr()?.port().to_string();
    let reserved = TcpListener::bind(("127.0.0.1", 0))?;
    let reverse = reserved.local_addr()?.port().to_string();
    peer(&sb, sshd, &reverse)?;
    for opener in ["open", "xdg-open", "wslview", "explorer.exe"] {
        sb.fake_agent(opener, &Behavior::Succeed)?;
    }
    std::thread::spawn(move || {
        for mut conn in service.incoming().map_while(Result::ok) {
            let mut bytes = [0; 1024];
            let _ = conn.set_read_timeout(Some(Duration::from_secs(3)));
            if conn.read(&mut bytes).is_ok_and(|n| n > 0) {
                let _ = conn.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 7\r\n\r\nfixture");
            }
        }
    });
    let local = free_port()?;
    let add = ["forward", "fixture", &remote, "--local", &local];
    let first = std::thread::scope(|scope| -> Result<Value> {
        let other = scope.spawn(|| success(&sb, &add));
        let first = success(&sb, &add)?;
        ensure!(
            other
                .join()
                .map_err(|_| anyhow::anyhow!("concurrent request panicked"))??
                == first
        );
        Ok(first)
    })?;
    let id = first[0]["id"].as_str().context("forward ID")?;
    request(&local)?;
    success(&sb, &["open", id, "--path", "/web"])?;
    sb.wait_for("local opener", Duration::from_secs(3), |s| {
        s.shim_calls()
            .iter()
            .any(|(_, _, url)| url == &format!("http://127.0.0.1:{local}/web"))
    })?;
    success(&sb, &["pin", id])?;
    let preview = sb.workspan(["machine", "connect", "--pick-stage", "preview", "fixture"])?;
    ensure!(
        preview
            .stdout
            .contains(&format!(":{local} -> :{remote}  active pinned")),
        "{}",
        preview.output()
    );
    let second = success(
        &sb,
        &["forward", "fixture", &remote, "--local", &free_port()?],
    )?;
    success(
        &sb,
        &["stop", second[0]["id"].as_str().context("second ID")?],
    )?;
    request(&local)?;
    drop(reserved);
    let back = success(&sb, &["reverse", "fixture", &remote, "--remote", &reverse])?;
    let back_id = back[0]["id"].as_str().context("reverse ID")?;
    request(&reverse)?;
    #[cfg(target_os = "linux")]
    let _other_loopback = TcpListener::bind(format!("127.0.0.2:{reverse}"))?;
    ensure!(ports(&sb, &["pin", back_id])?["error"]["code"] == "reverse_not_pinnable");
    break_transport(&sb)?;
    sb.wait_for(
        "only the local forward to recover",
        Duration::from_secs(12),
        |s| {
            success(s, &["list"]).is_ok_and(|rows| {
                rows.as_array().is_some_and(|r| r.len() == 1)
                    && rows[0]["id"] == id
                    && rows[0]["state"] == "active"
            })
        },
    )?;
    ensure!(
        TcpListener::bind(format!("127.0.0.1:{reverse}")).is_ok(),
        "reverse survived disconnect"
    );
    request(&local)?;
    sb.tmux(&["new-session", "-d", "-s", "workspace", "sleep", "60"])?;
    success(&sb, &["stop", id])?;
    ensure!(success(&sb, &["list"])?[0]["state"] == "stopped");
    let replacement = TcpListener::bind(format!("127.0.0.1:{local}"))?;
    ensure!(ports(&sb, &["open", id])?["error"]["code"] == "not_active");
    ensure!(success(&sb, &["restore"])?[0]["reason"] == "port_in_use");
    drop(replacement);
    ensure!(success(&sb, &["restore", "--startup"])?[0]["state"] == "pending");
    ensure!(success(&sb, &["restore", "--startup"])? == serde_json::json!([]));
    sb.wait_for("restored mapping", Duration::from_secs(10), |s| {
        success(s, &["list"]).is_ok_and(|rows| rows[0]["state"] == "active")
    })?;
    success(&sb, &["unpin", id])?;
    request(&local)?;
    success(&sb, &["stop", id])?;
    ensure!(success(&sb, &["list"])? == serde_json::json!([]));
    Ok(())
}

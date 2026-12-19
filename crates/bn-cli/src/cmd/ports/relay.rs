//! A server can override an SSH -R TCP bind with GatewayPorts=yes. Ask it
//! only for a private Unix socket; the peer's Rust process owns the TCP bind.
use super::{error, loopback, ssh::Process, Result, Spec};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub(super) fn start(mut command: Command, spec: &Spec) -> Result<(Process, String)> {
    TcpStream::connect_timeout(&spec.local_addr(), Duration::from_secs(2))
        .map_err(|_| error("not_ready", "the selected local service is not listening"))?;
    let family = if spec.ipv6 { " --ipv6" } else { "" };
    command.arg(format!(
        "{} workspan machine ports relay {}{family}",
        crate::cmd::agent::mesh::REMOTE_PATH,
        spec.remote
    ));
    let mut peer = Process(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let stdout = peer
        .0
        .stdout
        .take()
        .ok_or_else(|| error("reverse_unavailable", "missing peer output"))?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        if BufReader::new(stdout.take(256))
            .read_line(&mut line)
            .is_ok()
        {
            let _ = tx.send(line);
        }
    });
    let response = rx.recv_timeout(Duration::from_secs(6)).unwrap_or_default();
    if response.trim() == "BUSY" {
        return Err(error("port_in_use", "remote loopback port is in use"));
    }
    if let Some(token) = response.trim().strip_prefix("WORKSPAN-LOOPBACK/1 ") {
        if token.len() == 12 && token.bytes().all(|c| c.is_ascii_alphanumeric()) && peer.alive() {
            return Ok((peer, format!("/tmp/ws-{token}/s")));
        }
    }
    Err(error(
        "reverse_unavailable",
        "cannot guarantee a loopback listener; the peer needs a compatible Workspan",
    ))
}

pub(super) fn serve(port: u16, ipv6: bool) -> Result<()> {
    if port == 0 || std::env::var_os("SSH_CONNECTION").is_none() {
        return Err(error("invalid_relay", "expected an SSH relay request"));
    }
    let listener = match TcpListener::bind((loopback(ipv6), port)) {
        Ok(listener) => listener,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            println!("BUSY");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    let dir = tempfile::Builder::new()
        .prefix("ws-")
        .rand_bytes(12)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let socket = dir.path().join("s");
    let token = dir
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("ws-"))
        .ok_or_else(|| error("invalid_relay", "invalid relay path"))?;
    println!("WORKSPAN-LOOPBACK/1 {token}");
    io::stdout().flush()?;
    thread::spawn(move || {
        for client in listener.incoming().map_while(std::result::Result::ok) {
            let _ = bridge(client, &socket);
        }
    });
    // Closing the SSH channel closes stdin, including when the master disappears.
    io::copy(&mut io::stdin(), &mut io::sink())?;
    Ok(())
}

fn bridge(mut client: TcpStream, socket: &Path) -> io::Result<()> {
    let mut tunnel = UnixStream::connect(socket)?;
    let mut request = client.try_clone()?;
    let mut outbound = tunnel.try_clone()?;
    thread::spawn(move || {
        let _ = io::copy(&mut request, &mut outbound);
        let _ = outbound.shutdown(Shutdown::Write);
    });
    thread::spawn(move || {
        let _ = io::copy(&mut tunnel, &mut client);
        let _ = client.shutdown(Shutdown::Write);
    });
    Ok(())
}

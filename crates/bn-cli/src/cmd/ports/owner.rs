//! One short-lived tmux owner per active host. Mutation and SSH control
//! requests run on one thread, including recovery after transport loss.
use super::{error, ssh, store, Request, Result, Row, Spec};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

struct Entry {
    row: Row,
    link: Option<ssh::Link>,
}

struct Owner<'a> {
    host: &'a str,
    connection: Option<ssh::Connection>,
    entries: BTreeMap<String, Entry>,
}

impl Owner<'_> {
    fn snapshot(&self, path: &std::path::Path, previous: &mut Vec<u8>) -> Result<()> {
        let rows: Vec<_> = self.entries.values().map(|e| &e.row).collect();
        let bytes = serde_json::to_vec(&rows)?;
        if bytes != *previous {
            bn_core::fs::write_atomic(path, &bytes)?;
            *previous = bytes;
        }
        Ok(())
    }

    fn link(&mut self, spec: &Spec) -> Result<ssh::Link> {
        if !spec.reverse {
            ssh::available(spec)?;
        }
        let conn = match &mut self.connection {
            Some(conn) => conn,
            slot @ None => slot.insert(ssh::Connection::connect(self.host)?),
        };
        let mut link = conn.add(spec)?;
        if let Err(e) = conn.verify(spec, &mut link) {
            let _ = conn.cancel(spec, &link);
            return Err(e);
        }
        Ok(link)
    }

    fn add(&mut self, spec: Spec, consumer: String) -> Result<Row> {
        if spec.host != self.host {
            return Err(error("wrong_owner", "host mismatch"));
        }
        spec.validate()?;
        let id = spec.id();
        if let Some(existing) = self.entries.get_mut(&id) {
            if spec.reverse {
                return Err(error("already_active", "reverse port is already forwarded"));
            }
            existing.row.spec.fixed |= spec.fixed;
            existing.row.consumers.insert(consumer);
            return Ok(existing.row.clone());
        }
        let link = self.link(&spec)?;
        let mut row = spec.row("active");
        row.consumers.insert(consumer);
        self.entries.insert(
            id,
            Entry {
                row: row.clone(),
                link: Some(link),
            },
        );
        Ok(row)
    }

    fn remove(&mut self, id: &str, consumer: &str) -> Result<Row> {
        let entry = self
            .entries
            .get_mut(id)
            .ok_or_else(|| error("not_active", id))?;
        if !entry.row.consumers.contains(consumer) {
            return Err(error(
                "not_owned",
                "this mapping belongs to another consumer",
            ));
        }
        if entry.row.consumers.len() > 1 {
            entry.row.consumers.remove(consumer);
            return Ok(entry.row.clone());
        }
        if let (Some(conn), Some(link)) = (&self.connection, &entry.link) {
            conn.cancel(&entry.row.spec, link)?;
        }
        let stopped = entry.row.spec.row("stopped");
        self.entries.remove(id);
        Ok(stopped)
    }

    fn handle(&mut self, request: Request) -> store::Reply {
        let row = match request {
            Request::List => {
                return Ok(self
                    .entries
                    .values()
                    .map(|entry| entry.row.clone())
                    .collect())
            }
            Request::Add(spec, consumer) => self.add(spec, consumer)?,
            Request::Restore(spec) => {
                spec.validate()?;
                if spec.reverse
                    || spec.host != self.host
                    || !store::pins()?.contains_key(&spec.id())
                {
                    return Err(error("invalid_pin", "not a saved local forward"));
                }
                let entry = self.entries.entry(spec.id()).or_insert_with(|| Entry {
                    row: spec.row("pending"),
                    link: None,
                });
                entry.row.consumers.insert(super::CLI.into());
                entry.row.clone()
            }
            Request::Remove(id, consumer) => self.remove(&id, &consumer)?,
            Request::Check(id) => {
                let entry = self
                    .entries
                    .get_mut(&id)
                    .ok_or_else(|| error("not_active", &id))?;
                let (Some(conn), Some(link)) = (&mut self.connection, &mut entry.link) else {
                    return Err(error("not_active", "mapping is pending"));
                };
                conn.verify(&entry.row.spec, link)?;
                entry.row.clone()
            }
        };
        Ok(vec![row])
    }

    fn check_children(&mut self) {
        let mut abandoned = Vec::new();
        for (id, entry) in &self.entries {
            for name in &entry.row.consumers {
                if let Some(pid) = name
                    .strip_prefix("plan:")
                    .and_then(|pid| pid.parse::<i32>().ok())
                {
                    if pid > 0 && !bn_core::signal::process_exists(pid) {
                        abandoned.push((id.clone(), name.clone()));
                    }
                }
            }
        }
        for (id, name) in abandoned {
            let _ = self.remove(&id, &name);
        }
        if self.connection.as_mut().is_some_and(|c| !c.alive()) {
            self.connection.take();
        }
        self.entries.retain(|_, entry| {
            if self.connection.is_none() || entry.link.as_mut().is_some_and(|l| !l.alive()) {
                if entry.row.spec.reverse {
                    if let (Some(conn), Some(link)) = (&self.connection, &entry.link) {
                        let _ = conn.cancel(&entry.row.spec, link);
                    }
                    return false;
                }
                entry.link = None;
                entry.row.state = "pending".into();
                entry.row.reason = Some("disconnected".into());
            }
            true
        });
    }

    fn recover(&mut self) -> bool {
        let pending: Vec<_> = self
            .entries
            .values()
            .filter(|e| e.link.is_none())
            .map(|e| e.row.spec.clone())
            .collect();
        let mut ok = true;
        for spec in pending {
            let result = self.link(&spec);
            if let Some(entry) = self.entries.get_mut(&spec.id()) {
                match result {
                    Ok(link) => {
                        entry.link = Some(link);
                        entry.row.state = "active".into();
                        entry.row.reason = None;
                    }
                    Err(e) => {
                        let unavailable = e.code == "ssh_unavailable";
                        entry.row.reason = Some(e.code);
                        ok = false;
                        if unavailable && self.connection.is_none() {
                            break;
                        }
                    }
                }
            }
        }
        ok
    }
}

fn read(stream: &UnixStream) -> Result<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    Ok(serde_json::from_reader(std::io::BufReader::new(
        stream.take(8192),
    ))?)
}

pub(super) fn serve(host: &str) -> Result<()> {
    let socket = store::socket(host)?;
    let _guard = store::lock(&socket.with_extension("owner"), false)?;
    let snapshot = socket.with_extension("json");
    let mut previous = Vec::new();
    let _ = fs::remove_file(&snapshot);
    match socket.symlink_metadata() {
        Ok(meta) if meta.file_type().is_socket() => fs::remove_file(&socket)?,
        Ok(_) => return Err(error("storage", "unexpected file at owner socket")),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let listener = UnixListener::bind(&socket)?;
    let (tx, rx) = mpsc::sync_channel(8);
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(std::result::Result::ok) {
            if tx.send(stream).is_err() {
                break;
            }
        }
    });
    let mut owner = Owner {
        host,
        connection: None,
        entries: BTreeMap::new(),
    };
    let mut next = Instant::now();
    let mut delay = 1;
    loop {
        let received = rx.recv_timeout(Duration::from_secs(1));
        owner.check_children();
        match received {
            Ok(stream) => {
                let reply = read(&stream).and_then(|request| owner.handle(request));
                if owner.entries.is_empty() {
                    owner.connection.take();
                    let _ = fs::remove_file(&snapshot);
                    fs::remove_file(&socket)?;
                    serde_json::to_writer(stream, &reply)?;
                    return Ok(());
                }
                owner.snapshot(&snapshot, &mut previous)?;
                let _ = serde_json::to_writer(stream, &reply);
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if owner.entries.is_empty() {
            break;
        }
        owner.snapshot(&snapshot, &mut previous)?;
        if Instant::now() >= next && owner.entries.values().any(|e| e.link.is_none()) {
            delay = if owner.recover() {
                1
            } else {
                (delay * 2).min(30)
            };
            next = Instant::now() + Duration::from_secs(delay);
            owner.snapshot(&snapshot, &mut previous)?;
        }
    }
    let _ = fs::remove_file(snapshot);
    fs::remove_file(socket)?;
    Ok(())
}

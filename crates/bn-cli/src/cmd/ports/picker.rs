use super::{error, execute, forward, list, open, Config, PortsCmd, Result, Row, Spec, CLI};
use std::io::{self, Write};

fn describe(row: &Row) -> String {
    let direction = if row.spec.reverse { "<-" } else { "->" };
    let pin = if row.pinned { " pinned" } else { "" };
    format!(
        "{} {direction} :{}  {}{pin}",
        row.spec.local_addr(),
        row.spec.remote,
        row.state
    )
}

pub(crate) fn preview(host: &str) -> Vec<String> {
    match list(Some(host)) {
        Ok(rows) => rows.iter().map(describe).collect(),
        Err(e) => vec![format!("Ports unavailable: {}", e.code)],
    }
}

pub(crate) fn actions(host: &str) -> Vec<(String, String)> {
    let mut choices = Vec::new();
    for row in list(Some(host)).unwrap_or_default() {
        let mut add = |action: &str, label: &str| {
            choices.push((
                format!("{action} {}", row.id),
                format!("{label}  {}", describe(&row)),
            ));
        };
        if !row.spec.reverse {
            if row.state != "pending" {
                add("http", "Open HTTP");
                add("https", "Open HTTPS");
            }
            if row.pinned {
                add("unpin", "Unpin");
            } else if row.state == "active" {
                add("pin", "Pin");
            }
        }
        if row.consumers.contains(CLI) {
            add("stop", "Stop");
        }
    }
    choices.push(("forward".into(), "Forward a port…".into()));
    choices
}

fn apply(cfg: &Config, host: &str, action: &str) -> Result<Row> {
    if action == "forward" {
        eprint!("Remote port on {host}: ");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        let port = line
            .trim()
            .parse()
            .map_err(|_| error("invalid_port", "enter a port number"))?;
        let fixed = super::app_ports().contains(&(host.to_owned(), port));
        return forward(
            cfg,
            Spec {
                host: host.into(),
                local: port,
                remote: port,
                fixed,
                ipv6: false,
                reverse: false,
            },
            true,
        );
    }
    let (verb, id) = action
        .split_once(' ')
        .ok_or_else(|| error("unknown", action))?;
    let row = list(Some(host))?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| error("not_active", "the mapping changed; refresh the picker"))?;
    let command = match verb {
        "http" | "https" if !row.spec.reverse => {
            let selected = if row.state == "active" {
                row
            } else {
                forward(cfg, row.spec, true)?
            };
            return open(&selected.id, verb, "/");
        }
        "pin" => PortsCmd::Pin { id: row.id },
        "unpin" => PortsCmd::Unpin { id: row.id },
        "stop" => PortsCmd::Stop { id: row.id },
        _ => return Err(error("unknown", verb)),
    };
    execute(cfg, command, true)?
        .pop()
        .ok_or_else(|| error("not_active", id))
}

pub(crate) fn pick(cfg: &Config, host: &str, action: &str) {
    match apply(cfg, host, action) {
        Ok(row) => println!("{}  {}", row.id, describe(&row)),
        Err(e) => eprintln!("{}", e.message),
    }
}

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bn_core::cmds::{self, display_text, Record, State, TimelineRead};
use bn_core::resolver::Resolved;
use clap::Parser;

#[derive(Parser)]
#[command(name = "workspan cmd runs")]
struct Runs {
    #[arg(long, group = "mode")]
    json: bool,
    #[arg(long, group = "mode")]
    status: bool,
    #[arg(long, group = "mode")]
    badge: bool,
    #[arg(long, group = "mode", value_name = "ID")]
    logs: Option<String>,
    #[arg(long, group = "mode", value_name = "ID")]
    rerun: Option<String>,
    #[arg(long, group = "mode")]
    pick: bool,
    #[arg(long)]
    tmux: bool,
    #[arg(long, default_value = ".")]
    path: PathBuf,
    #[arg(long, value_name = "TASK_UID", conflicts_with_all = ["status", "badge", "logs", "rerun", "pick", "tmux", "path"])]
    timeline: Option<String>,
    #[arg(long, value_name = "NODE=RUNS_ROOT", requires = "timeline")]
    source: Vec<String>,
}

pub(super) fn parse(args: &[String], ctx: Option<&Resolved>, json: bool) -> i32 {
    let mut argv = vec!["runs"];
    if json && !args.iter().any(|arg| arg == "--json") {
        argv.push("--json");
    }
    let options =
        match Runs::try_parse_from(argv.into_iter().chain(args.iter().map(String::as_str))) {
            Ok(options) => options,
            Err(e) => {
                let _ = e.print();
                return e.exit_code();
            }
        };
    match options.execute(ctx) {
        Ok(code) => code,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => 130,
        Err(e) => {
            eprintln!("runs: {e}");
            if options.status || options.badge {
                print!("RUNS ERROR");
            }
            if options.pick && io::stdin().is_terminal() {
                let _ = prompt("Press Enter to close.");
            }
            1
        }
    }
}

impl Runs {
    fn execute(&self, ctx: Option<&Resolved>) -> io::Result<i32> {
        if let Some(uid) = &self.timeline {
            let read = TimelineRead::new(uid, &self.source, self.json).ok_or_else(|| {
                io::Error::other(
                    "invalid task UID or source; expected unique NODE=RUNS_ROOT sources",
                )
            })?;
            return read.emit(false, io::stdout().lock(), io::stderr().lock());
        }
        if let Some(id) = &self.logs {
            return show_log(&find(&self.path, id)?);
        }
        if let Some(id) = &self.rerun {
            return super::run::rerun(&find(&self.path, id)?, ctx);
        }
        if self.pick {
            return pick(&self.path, ctx);
        }
        let mut records = cmds::history(&self.path)?;
        if self.status || self.badge {
            print!("{}", summary(&records, self.badge, self.tmux));
        } else if self.json {
            for record in &mut records {
                record.command = bn_core::log::redact_args(&record.command);
            }
            serde_json::to_writer(io::stdout().lock(), &records)?;
            println!();
        } else {
            for record in records {
                println!(
                    "{}  {}  {}  {:.1}s",
                    record.id,
                    display_text(&record.label),
                    record.state.label(),
                    record.duration
                );
            }
        }
        Ok(0)
    }
}

fn summary(records: &[Record], badge: bool, tmux: bool) -> String {
    let Some(latest) = records.first() else {
        return String::new();
    };
    let mut seen = HashSet::new();
    let mut running = Vec::new();
    let mut failed = Vec::new();
    let mut unknown = Vec::new();
    for rec in records {
        let newest = seen.insert(&rec.label);
        match rec.state {
            State::Running => running.push(rec),
            State::Failed | State::TimedOut if newest => failed.push(rec),
            State::Unknown if newest => unknown.push(rec),
            _ => {}
        }
    }
    let chosen = running
        .first()
        .or_else(|| failed.first())
        .or_else(|| unknown.first())
        .copied()
        .unwrap_or(latest);
    if badge && chosen.state == State::Passed {
        return String::new();
    }
    let state = chosen.state.label();
    let mut text = if badge {
        state.to_owned()
    } else {
        format!(
            "{} {state}",
            display_text(&chosen.label)
                .chars()
                .take(24)
                .collect::<String>()
        )
    };
    let is_failure = matches!(chosen.state, State::Failed | State::TimedOut);
    if chosen.state == State::Running {
        if !badge {
            text.push_str(&format!(" {}s", chosen.duration as u64));
        }
        if running.len() > 1 {
            if badge {
                text.push_str(&running.len().to_string());
            } else {
                text.push_str(&format!(" +{}", running.len() - 1));
            }
        }
    } else if is_failure && !badge {
        text.push_str(&format!(" {}", chosen.exit_code.unwrap_or_default()));
    }
    if !failed.is_empty() && !is_failure {
        text.push_str(&format!(" !{}", failed.len()));
    }
    if !unknown.is_empty() && chosen.state != State::Unknown {
        text.push_str(&format!(" ?{}", unknown.len()));
    }
    if !tmux {
        return text;
    }
    let (dark, light) = if !failed.is_empty() {
        ("#f7768e", "#f52a65")
    } else if !unknown.is_empty() || chosen.state == State::Cancelled {
        ("#e0af68", "#8c6c3e")
    } else if !running.is_empty() {
        ("#7dcfff", "#007197")
    } else {
        ("#9ece6a", "#587539")
    };
    let color = if std::env::var("BN_TMUX_THEME").as_deref() == Ok("light") {
        light
    } else {
        dark
    };
    format!("#[fg={color}] {} #[default]", text.replace('#', "##"))
}

fn find(path: &Path, id: &str) -> io::Result<Record> {
    if !cmds::valid_id(id) {
        return Err(io::Error::other("invalid run id"));
    }
    cmds::history(path)?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| io::Error::other(format!("run id not found in this worktree: {id}")))
}

fn show_log(record: &Record) -> io::Result<i32> {
    io::copy(&mut File::open(&record.log)?, &mut io::stdout().lock())?;
    Ok(0)
}

fn prompt(message: &str) -> io::Result<String> {
    print!("{message}");
    io::stdout().flush()?;
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(answer.trim().to_ascii_lowercase())
}

fn select(records: &[Record]) -> io::Result<Option<String>> {
    let mut fzf = Command::new("fzf")
        .args([
            "--reverse",
            "--delimiter",
            "\t",
            "--with-nth",
            "2",
            "--header",
            "Command runs: Enter inspects, Esc closes",
        ])
        .env("PATH", cmds::job_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                io::Error::other("fzf is not installed; use --json, --logs or --rerun")
            } else {
                e
            }
        })?;
    let mut rows = Vec::new();
    for rec in records {
        writeln!(
            rows,
            "{}\t{} {} {:.1}s",
            rec.id,
            display_text(&rec.label)
                .chars()
                .take(40)
                .collect::<String>(),
            rec.state.label(),
            rec.duration
        )?;
    }
    if let Some(mut input) = fzf.stdin.take() {
        std::thread::spawn(move || {
            let _ = crate::write_child_stdin(&mut input, &rows);
        });
    }
    let selected = fzf.wait_with_output()?;
    match selected.status.code() {
        Some(1 | 130) => Ok(None),
        Some(0) => Ok(String::from_utf8_lossy(&selected.stdout)
            .split_once('\t')
            .map(|(id, _)| id.to_owned())),
        _ => Err(io::Error::other(format!(
            "fzf exited with status {}",
            selected.status
        ))),
    }
}

fn pick(path: &Path, ctx: Option<&Resolved>) -> io::Result<i32> {
    loop {
        let records = cmds::history(path)?;
        if records.is_empty() {
            prompt("No command runs in this worktree. Press Enter to close.")?;
            return Ok(0);
        }
        let Some(id) = select(&records)? else {
            return Ok(0);
        };
        let record = find(path, &id)?;
        println!(
            "\n{}: {}",
            display_text(&record.label),
            record.state.label()
        );
        println!("cwd: {}", display_text(&record.cwd.to_string_lossy()));
        let args = bn_core::log::redact_args(&record.command);
        let command = args
            .iter()
            .map(|s| crate::wt::shell_single_quote(s))
            .collect::<Vec<_>>()
            .join(" ");
        println!("command: {}", display_text(&command));
        println!("log: {}", display_text(&record.log.to_string_lossy()));
        println!("l: logs | r: rerun with current environment | Enter: back | q: close");
        match prompt("> ")?.as_str() {
            "q" => return Ok(0),
            "l" => match Command::new("less")
                .arg("--")
                .arg(&record.log)
                .env("PATH", cmds::job_path())
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    return Err(io::Error::other(format!(
                        "less exited with status {status}"
                    )))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    show_log(&record)?;
                    prompt("\nPress Enter to return.")?;
                }
                Err(e) => return Err(e),
            },
            "r" if prompt("Run this command again? [y/N] ")? == "y" => {
                let code = super::run::rerun(&find(path, &id)?, ctx)?;
                prompt(&format!("\nExited {code}. Press Enter to return."))?;
            }
            _ => {}
        }
    }
}

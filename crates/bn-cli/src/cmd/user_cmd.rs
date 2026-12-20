//! `workspan cmd` — list, scaffold, and run your own commands (see [`bn_core::cmds`]).
use crate::*;

use bn_core::cmds;
use bn_core::resolver::JobScope;

mod args;
#[cfg(unix)]
mod run;
#[cfg(unix)]
mod runs;
#[cfg(unix)]
mod setup;
#[cfg(unix)]
mod window;

/// The tmux status line and runs picker must never dispatch a worktree's `runs.sh`.
pub(crate) fn tmux_runs(args: &[String]) -> i32 {
    #[cfg(unix)]
    {
        let ctx = if args
            .iter()
            .any(|arg| arg == "--pick" || arg == "--rerun" || arg.starts_with("--rerun="))
        {
            std::env::current_dir()
                .ok()
                .and_then(|cwd| resolver::resolve(&Config::load(), &cwd).ok())
        } else {
            None
        };
        runs::parse(args, ctx.as_ref(), false)
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        eprintln!("workspan: command runs require a POSIX platform");
        2
    }
}

pub(crate) fn emit_inspected_timeline(read: bn_core::cmds::TimelineRead, json: bool) -> i32 {
    match read.emit(json, std::io::stdout().lock(), std::io::stderr().lock()) {
        Ok(code) => code,
        Err(error) => crate::fail_json(
            json,
            "inspect",
            "inspection_unavailable",
            &format!("timeline reader unavailable: {error}"),
        ),
    }
}

pub(crate) fn emit_cmd(
    cfg: &Config,
    name: Option<String>,
    args: Vec<String>,
    new: Option<String>,
    scope: &str,
    which: bool,
    json: bool,
) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let ctx = resolver::resolve(cfg, &cwd).ok();
    if let Some(new) = new {
        return scaffold(cfg, ctx.as_ref(), &new, scope, json);
    }
    let Some(name) = name else {
        return list(cfg, ctx.as_ref(), json);
    };
    let Some(cmd) = cmds::find(cfg, ctx.as_ref(), &name) else {
        eprintln!(
            "workspan cmd: no command '{name}' (looked branch → project → repo → global); \
             `workspan cmd` lists them, `workspan cmd --new {name}` makes one"
        );
        return 2;
    };
    if which {
        if !(json && json_ok("cmd-which", serde_json::to_value(&cmd).unwrap_or_default())) {
            println!("{}", cmd.path.display());
        }
        return 0;
    }
    if cfg!(windows) {
        eprintln!("workspan cmd: commands require a POSIX platform; use WSL on Windows");
        return 2;
    }
    execute(&cmd, &args, &cwd, ctx.as_ref(), json)
}

fn execute(
    cmd: &cmds::CmdRef,
    args: &[String],
    cwd: &std::path::Path,
    ctx: Option<&Resolved>,
    _json: bool,
) -> i32 {
    #[cfg(unix)]
    if cmd.native {
        return match cmd.name.as_str() {
            "run" => run::parse(args, cwd, ctx),
            "runs" => runs::parse(args, ctx, _json),
            "setup-workspan" => setup::parse(args, cwd, ctx),
            "window" => window::parse(args, cwd, ctx),
            _ => unreachable!(),
        };
    }
    match cmds::command(cmd, args, cwd, ctx).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            eprintln!("workspan cmd: failed to run {}: {e}", cmd.path.display());
            127
        }
    }
}

fn list(cfg: &Config, ctx: Option<&Resolved>, json: bool) -> i32 {
    let all = cmds::list(cfg, ctx);
    if json && json_ok("cmd-list", serde_json::json!({ "commands": all })) {
        return 0;
    }
    if all.is_empty() {
        println!("No commands yet. Make one with `workspan cmd --new <name>`.");
        return 0;
    }
    let width = all.iter().map(|c| c.name.len()).max().unwrap_or(0);
    for c in &all {
        let description = if c.description.is_empty() {
            "(no # description:)"
        } else {
            &c.description
        };
        println!("{:width$}  {:7}  {description}", c.name, c.scope.label());
    }
    0
}

fn scaffold(cfg: &Config, ctx: Option<&Resolved>, name: &str, scope: &str, json: bool) -> i32 {
    let scope = match scope {
        "global" => JobScope::Global,
        "repo" => JobScope::Repo,
        "project" => JobScope::Project,
        "branch" => JobScope::Branch,
        other => {
            eprintln!("workspan cmd: unknown --scope '{other}' (global, repo, project, branch)");
            return 2;
        }
    };
    let Some(dir) = cmds::scope_dir(cfg, ctx, scope) else {
        eprintln!(
            "workspan cmd: no {} tier here (repo/project need a worktree; branch needs a non-main branch)",
            scope.label()
        );
        return 2;
    };
    match cmds::scaffold(&dir, name) {
        Ok(path) => {
            let shown = path.display().to_string();
            if !(json
                && json_ok(
                    "cmd-new",
                    serde_json::json!({ "name": name, "path": shown }),
                ))
            {
                println!("{shown}");
                println!("Edit it, then run `workspan cmd {name}`.");
            }
            0
        }
        Err(e) => {
            eprintln!(
                "workspan cmd: {}: {e}",
                dir.join(format!("{name}.sh")).display()
            );
            1
        }
    }
}

/// `workspan cmd --pick` (tmux `prefix c`): choose a command in fzf, type its arguments, run it, and hold
/// the output until Enter so a popup does not close over it.
pub(crate) fn emit_pick(cfg: &Config) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let ctx = resolver::resolve(cfg, &cwd).ok();
    let all = cmds::list(cfg, ctx.as_ref());
    if all.is_empty() {
        println!("No commands yet. Make one with `workspan cmd --new <name>`.");
        return hold(0);
    }
    let Some(row) = fzf_with_preview(&pick_rows(&all)) else {
        return 0;
    };
    let Some(cmd) = all
        .iter()
        .find(|c| row.split('\t').next().map(str::trim) == Some(c.name.as_str()))
    else {
        return 0;
    };
    let usage = cmd.usage.as_deref().unwrap_or(&cmd.name);
    print!("{usage}\nargs> ");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return 1;
    }
    let args = match args::split(line.trim_end_matches(['\r', '\n'])) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("workspan cmd: {e}");
            return hold(2);
        }
    };
    hold(execute(cmd, &args, &cwd, ctx.as_ref(), false))
}

/// The first three fields are visible; the remaining fields are a direct preview invocation.
fn pick_rows(all: &[cmds::CmdRef]) -> Vec<String> {
    let width = all.iter().map(|c| c.name.len()).max().unwrap_or(0);
    let bat = bn_core::mcp::command_on_path("bat", &cmds::job_path());
    all.iter()
        .map(|c| {
            let (tool, option, content) = if c.native {
                (
                    "printf",
                    "%s\\n",
                    c.usage.as_deref().unwrap_or(&c.name).to_owned(),
                )
            } else if bat {
                ("bat", "--color=always", c.path.display().to_string())
            } else {
                ("cat", "--", c.path.display().to_string())
            };
            format!(
                "{:width$}\t{:7}\t{}\t{tool}\t{option}\t{content}",
                c.name,
                c.scope.label(),
                cmds::display_text(&c.description),
            )
        })
        .collect()
}

/// fzf over [`pick_rows`] with the highlighted script shown on the right (bat when installed).
fn fzf_with_preview(rows: &[String]) -> Option<String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("fzf")
        .env("PATH", cmds::job_path())
        .env("BAT_STYLE", "plain")
        .args([
            "--reverse",
            "--read0",
            "--delimiter",
            "\t",
            "--with-nth",
            "1..3",
            "--header",
            "workspan cmd · enter runs, esc cancels",
            "--preview",
            "{4} {5} {6..}",
            "--preview-window",
            "right,55%,wrap",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let input = rows.join("\0");
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let out = child.wait_with_output().ok()?;
    let row = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    (out.status.success() && !row.is_empty()).then_some(row)
}

fn hold(code: i32) -> i32 {
    print!("\n[exit {code}] press enter to close");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let _ = std::io::stdin().read_line(&mut String::new());
    code
}

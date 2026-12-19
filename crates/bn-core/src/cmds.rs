//! `workspan cmd` — native foreground runs, tmux windows and user commands invoked by the CLI or MCP.
//!
//! A command is a job script in everything but intent. It resolves through the same tiers
//! (branch → project → repo → global, see [`resolver::script_tier_dirs`]) under `cmds/` instead
//! of `jobs/`, so a cron's scripts and your hand-run wrappers never share a listing. Unlike a job
//! it takes arguments, runs in the caller's directory, and is not recorded to the cron ledger.
//!
//! The script's leading comments describe it: `# description: ...` is the one line `workspan cmd` and
//! agents see, `# usage: ...` says what arguments it takes.
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::resolver::{self, Config, JobScope, Resolved};

pub mod build;
mod records;
mod timeline;

pub use records::{history, records_root, valid_id, workspace, Correlation, Record, State};
pub use timeline::{display_text, TimelineRead};

/// How many leading lines are searched for the `# description:` / `# usage:` header.
const HEADER_LINES: usize = 20;

/// Captured output kept per stream for a caller that reads it back (an agent): the tail wins.
const CAPTURE_BYTES: usize = 32 * 1024;

/// One resolvable command.
#[derive(Debug, Clone, Serialize)]
pub struct CmdRef {
    pub name: String,
    pub scope: JobScope,
    pub path: PathBuf,
    /// The `# description:` line, empty when the script has none.
    pub description: String,
    /// The `# usage:` line, when the script has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<String>,
    #[serde(skip)]
    pub native: bool,
}

const BUILTINS: [(&str, &str, &str); 4] = [
    ("run", "Run a foreground command with live output, private logs, heartbeats and inactivity warnings",
     "run [--label name] [--interval seconds] [--idle-after seconds] [--timeout seconds] [--log path] -- command..."),
    ("runs", "Inspect retained command runs, task timelines, logs and exact-command reruns",
     "runs [--json | --status | --badge | --logs id | --rerun id | --pick] [--timeline TASK_UID [--source NODE=RUNS_ROOT]]"),
    ("setup-workspan", "Detect project manifests and write declarative build, publish, image and ship jobs in .bn/jobs",
     "setup-workspan [-n|--dry-run] [-f|--force] [--mcp claude|copilot]"),
    ("window", "Open a tmux window in this repo's session (cwd here), optionally running a command in it; prints the window target",
     "window [-n name] [-d dir] [-f] [-- command...]"),
];

fn builtin(name: &str) -> Option<CmdRef> {
    let (_, description, usage) = BUILTINS.iter().find(|(key, ..)| *key == name)?;
    Some(CmdRef {
        name: name.into(),
        scope: JobScope::Global,
        path: format!("native:{name}").into(),
        description: (*description).into(),
        usage: Some((*usage).into()),
        native: true,
    })
}

/// The `cmds/` dirs for `ctx`, highest precedence first.
pub fn dirs(cfg: &Config, ctx: Option<&Resolved>) -> Vec<(JobScope, PathBuf)> {
    resolver::script_tier_dirs(cfg, ctx, "cmds", resolver::cmds_dir())
}

/// A command name is a plain file stem: lowercase letters, digits, `-` and `_`, not starting with
/// a separator. Keeps a name from ever being a path (`../x`) or a flag (`-x`).
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The bridge still ships scripts for old binaries. Only replace those, not users'
/// scripts in the private tiers, a standalone config directory or `$BN_CMDS_DIR`.
fn shipped_bridge(dir: &Path) -> bool {
    if std::env::var_os("BN_CMDS_DIR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    resolver::shipped_root().is_some_and(|root| {
        let shipped = root.join("config/cmds");
        dir == shipped
            || matches!((dir.canonicalize(), shipped.canonicalize()), (Ok(a), Ok(b)) if a == b)
    })
}

/// Resolve `name` to the highest-tier command or its built-in default.
pub fn find(cfg: &Config, ctx: Option<&Resolved>, name: &str) -> Option<CmdRef> {
    if !valid_name(name) {
        return None;
    }
    for (scope, dir) in dirs(cfg, ctx) {
        let path = dir.join(format!("{name}.sh"));
        if path.is_file() {
            if let Some(native) = builtin(name).filter(|_| shipped_bridge(&dir)) {
                return Some(native);
            }
            return Some(describe(name, scope, path));
        }
    }
    builtin(name)
}

/// Every command in scope, one per name (the tier that would run it), sorted by name.
pub fn list(cfg: &Config, ctx: Option<&Resolved>) -> Vec<CmdRef> {
    let mut out: Vec<CmdRef> = Vec::new();
    for (scope, dir) in dirs(cfg, ctx) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.path().is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name
                .to_string_lossy()
                .strip_suffix(".sh")
                .map(str::to_string)
            else {
                continue;
            };
            if valid_name(&name)
                && !out.iter().any(|c| c.name == name)
                && !(builtin(&name).is_some() && shipped_bridge(&dir))
            {
                out.push(describe(&name, scope, entry.path()));
            }
        }
    }
    for (name, ..) in BUILTINS {
        if !out.iter().any(|cmd| cmd.name == name) {
            out.extend(builtin(name));
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn describe(name: &str, scope: JobScope, path: PathBuf) -> CmdRef {
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let (description, usage) = parse_header(&text);
    CmdRef {
        name: name.to_string(),
        scope,
        path,
        description: description.unwrap_or_default(),
        usage,
        native: false,
    }
}

/// `(description, usage)` from a script's leading `# description:` / `# usage:` comments.
pub fn parse_header(text: &str) -> (Option<String>, Option<String>) {
    let field = |key: &str| {
        text.lines().take(HEADER_LINES).find_map(|line| {
            let rest = line.trim().strip_prefix('#')?.trim_start();
            let value = rest.strip_prefix(key)?.strip_prefix(':')?.trim();
            (!value.is_empty()).then(|| value.to_string())
        })
    };
    (field("description"), field("usage"))
}

/// The directory `workspan cmd new --scope <scope>` writes into, or `None` when that tier does not exist
/// for `ctx` (branch on `main`, project/repo/branch outside a worktree). Global means your
/// private, synced `<personal_root>/cmds`, never the shipped dir.
pub fn scope_dir(cfg: &Config, ctx: Option<&Resolved>, scope: JobScope) -> Option<PathBuf> {
    if scope == JobScope::Global {
        return Some(cfg.personal_root.join("cmds"));
    }
    dirs(cfg, ctx)
        .into_iter()
        .find_map(|(s, dir)| (s == scope).then_some(dir))
}

/// Reserve `<dir>/<name>.sh` with metadata only. All executable content belongs to the user.
pub fn scaffold(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    if !valid_name(name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("'{name}' is not a command name (lowercase letters, digits, - and _)"),
        ));
    }
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{name}.sh"));
    let body = format!(
        "# description: TODO one line saying what `{name}` does (shown by `workspan cmd` and to agents)\n\
         # usage: {name} [args...]\n\
         #\n\
         # Run with `workspan cmd {name} [args...]`. It runs in the caller's directory; $BN_CMD_REPO and\n\
         # $BN_CMD_BRANCH name the worktree it was called from (empty outside one), and\n\
         # $BN_CMD_LIB is the shipped shell helpers dir.\n\
         # Add your own shell commands below. Arguments are available as \"$@\".\n"
    );
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::io::Write::write_all(&mut file, body.as_bytes())?;
    Ok(path)
}

/// The process for running `cmd` with `args` from `cwd`. Stdio is left to the caller.
pub fn command(
    cmd: &CmdRef,
    args: &[String],
    cwd: &Path,
    ctx: Option<&Resolved>,
) -> std::process::Command {
    let mut command = if cmd.native {
        let bin = std::env::var_os("BN_BIN")
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .map(|path| path.with_file_name("workspan"))
                    .filter(|path| path.is_file())
            })
            .unwrap_or_else(|| "workspan".into());
        let mut command = std::process::Command::new(bin);
        command
            .args(["cmd", &cmd.name, "--"])
            .env("BN_NO_CATCHUP", "1");
        command
    } else {
        let mut command = std::process::Command::new("/bin/sh");
        command.arg(&cmd.path);
        command
    };
    command.args(args).current_dir(cwd);
    set_env(&mut command, &cmd.name, ctx);
    command
}

pub fn set_env(command: &mut std::process::Command, name: &str, ctx: Option<&Resolved>) {
    command
        .env("PATH", job_path())
        .env("BN_CMD_NAME", name)
        .env("BN_CMD_REPO", ctx.map(|c| c.repo.as_str()).unwrap_or(""))
        .env(
            "BN_CMD_BRANCH",
            ctx.map(|c| c.branch.as_str()).unwrap_or(""),
        )
        .env("BN_CMD_LIB", resolver::jobs_dir().join("lib"));
}

/// The PATH every process workspan spawns to run the user's own scripts gets.
///
/// The leading entry is this executable's own directory, and it is load-bearing: on a stock install
/// that is the *only* place `workspan` exists (`~/.bn/bin`), and a scheduler shell — launchd, systemd,
/// cron — inherits none of the profile that normally puts it on PATH. A hand-rolled
/// `~/.local/bin:~/.bin:$PATH` left every `run:` command that called `workspan` exiting 127 with
/// `/bin/sh: workspan: command not found`.
///
/// Job scripts, `run:` commands, staff gathers, harness dispatches, the `verify`/`build` gates and
/// `workspan cmd` all take their PATH from here. Re-deriving the prelude at a call site is what produced
/// that 127, so there is one of these.
pub fn job_path() -> String {
    let home = dirs::home_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = std::env::var("PATH").unwrap_or_default();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    [
        exe_dir,
        format!("{home}/.local/bin"),
        format!("{home}/.bin"),
        path,
    ]
    .into_iter()
    .filter(|entry| !entry.is_empty())
    .collect::<Vec<_>>()
    .join(":")
}

/// What a captured run produced.
#[derive(Debug, Clone, Serialize)]
pub struct Captured {
    /// The exit code; `None` when killed at the timeout or by a signal.
    pub code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Run `command` with no stdin, capture both streams (last [`CAPTURE_BYTES`] of each), and kill it
/// at `timeout`. A script that leaves a background child holding its stdout open (a tmux server, a
/// daemon) still returns once the script itself exits: the readers are not waited on past that.
pub fn run_captured(
    command: std::process::Command,
    timeout: Duration,
) -> std::io::Result<Captured> {
    capture(command, timeout, false)
}

/// Passive reads need no binary. Keep execution, signal handling and interactive
/// I/O in the CLI process, separate from the MCP server's stdio transport.
pub fn run_for_agent(
    cmd: &CmdRef,
    args: &[String],
    cwd: &Path,
    ctx: Option<&Resolved>,
    timeout: Duration,
) -> std::io::Result<Captured> {
    if cmd.native && cmd.name == "runs" {
        if let Some(read) = TimelineRead::parse(args) {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let (mut stdout, mut stderr) = (Tail::default(), Tail::default());
                let result = read
                    .emit(false, &mut stdout, &mut stderr)
                    .map(|code| Captured {
                        code: Some(code),
                        timed_out: false,
                        stdout: stdout.text(),
                        stderr: stderr.text(),
                    });
                let _ = tx.send(result);
            });
            return match rx.recv_timeout(timeout) {
                Ok(result) => result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(Captured {
                    code: None,
                    timed_out: true,
                    stdout: String::new(),
                    stderr: String::new(),
                }),
                Err(_) => Err(io::Error::other("timeline reader stopped")),
            };
        }
    }
    capture(command(cmd, args, cwd, ctx), timeout, cmd.native)
}

fn capture(
    mut command: std::process::Command,
    timeout: Duration,
    supervised: bool,
) -> std::io::Result<Captured> {
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let out = spawn_reader(child.stdout.take());
    let err = spawn_reader(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let (code, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (status.code(), false);
        }
        if Instant::now() >= deadline {
            // Killing the supervisor outright would orphan its owned process group.
            if supervised
                && crate::signal::send_signal(child.id() as i32, crate::signal::signal_term())
                    .is_ok()
            {
                let grace = Instant::now() + Duration::from_secs(8);
                while child.try_wait()?.is_none() && Instant::now() < grace {
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            break (None, true);
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let grace = Duration::from_millis(500);
    Ok(Captured {
        code,
        timed_out,
        stdout: out.recv_timeout(grace).unwrap_or_default(),
        stderr: err.recv_timeout(grace).unwrap_or_default(),
    })
}

#[derive(Default)]
struct Tail(std::collections::VecDeque<u8>);

impl Tail {
    fn text(mut self) -> String {
        String::from_utf8_lossy(self.0.make_contiguous()).into_owned()
    }
}

impl Write for Tail {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let kept = &bytes[bytes.len().saturating_sub(CAPTURE_BYTES)..];
        self.0
            .drain(..(self.0.len() + kept.len()).saturating_sub(CAPTURE_BYTES));
        self.0.extend(kept);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn spawn_reader(stream: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut stream) = stream {
        std::thread::spawn(move || {
            let mut tail = Tail::default();
            let _ = io::copy(&mut stream, &mut tail);
            let _ = tx.send(tail.text());
        });
    } else {
        let _ = tx.send(String::new());
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_file_stems_never_paths_or_flags() {
        assert!(valid_name("window"));
        assert!(valid_name("open-pr_2"));
        for bad in ["", "-x", "../x", "a/b", "Window", "a.sh", "_x"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn header_reads_description_and_usage_from_leading_comments() {
        let text = "# description: Open a tmux window\n#usage: window [cmd]\n";
        assert_eq!(
            parse_header(text),
            (
                Some("Open a tmux window".to_string()),
                Some("window [cmd]".to_string())
            )
        );
        assert_eq!(parse_header("# no metadata\n"), (None, None));
    }

    #[test]
    fn a_script_directory_does_not_shadow_a_runnable_lower_tier_command() {
        let root = tempfile::tempdir().unwrap();
        let cfg = Config {
            personal_root: root.path().join("personal"),
            ..crate::test_support::config(root.path())
        };
        let dirs = dirs(&cfg, None);
        let higher = &dirs[0].1;
        std::fs::create_dir_all(higher.join("hello.sh")).unwrap();
        let lower = &dirs[1].1;
        let path = scaffold(lower, "hello").unwrap();

        let listed = list(&cfg, None);
        let hello = listed.iter().find(|c| c.name == "hello").unwrap();
        assert_eq!(hello.path, path);
        assert_eq!(find(&cfg, None, "hello").unwrap().path, path);
    }

    #[test]
    fn scaffold_reserves_user_script_metadata_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = scaffold(dir.path(), "hello").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.lines().all(|line| line.starts_with('#')));
        let (description, usage) = parse_header(&text);
        assert!(description.unwrap().contains("hello"));
        assert_eq!(usage.as_deref(), Some("hello [args...]"));
        assert!(scaffold(dir.path(), "hello").is_err(), "never overwrites");
        assert!(scaffold(dir.path(), "../evil").is_err());
    }

    #[test]
    fn window_replaces_the_shipped_bridge_but_not_a_user_command() {
        use crate::test_support::{env_lock, EnvGuard};

        let _guard = env_lock();
        let root = tempfile::tempdir().unwrap();
        let _config = EnvGuard::set("BN_CONFIG_DIR", root.path().join("config"));
        let _cmds = EnvGuard::remove("BN_CMDS_DIR");
        let cfg = crate::test_support::config(root.path());
        scaffold(&root.path().join("config/repo/config/cmds"), "window").unwrap();
        assert!(find(&cfg, None, "window").unwrap().native);
        let personal = scaffold(&root.path().join("cmds"), "window").unwrap();
        let windows = list(&cfg, None)
            .into_iter()
            .filter(|cmd| cmd.name == "window")
            .collect::<Vec<_>>();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].path, personal);
        assert_eq!(find(&cfg, None, "window").unwrap().path, personal);
    }

    #[cfg(unix)]
    #[test]
    fn agent_timeline_reads_even_without_a_cli_and_never_creates_the_cache() {
        use crate::test_support::{env_lock, EnvGuard};

        let _guard = env_lock();
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("absent");
        let _cache = EnvGuard::set("XDG_CACHE_HOME", &cache);
        let _bin = EnvGuard::set("BN_BIN", "/bin/false");
        let out = run_for_agent(
            &builtin("runs").unwrap(),
            &["--timeline".into(), "fixture".into(), "--json".into()],
            root.path(),
            None,
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(out.code, Some(0));
        let data: serde_json::Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(data["sources"][0]["status"], "no_retained_data");
        assert!(!cache.exists());
    }

    #[cfg(unix)]
    #[test]
    fn captured_run_passes_args_and_kills_at_timeout() {
        let mut ok = std::process::Command::new("printf");
        ok.args(["%s\n", "a b"]);
        let out = run_captured(ok, Duration::from_secs(10)).unwrap();
        assert_eq!(
            (out.code, out.stdout.as_str(), out.stderr.as_str()),
            (Some(0), "a b\n", "")
        );
        let mut fail = std::process::Command::new("cat");
        fail.arg("not a file/in this directory");
        let out = run_captured(fail, Duration::from_secs(10)).unwrap();
        assert_eq!(out.code, Some(1));
        assert!(out.stderr.contains("not a file/in this directory"));
        let mut slow = std::process::Command::new("sleep");
        slow.arg("5");
        let out = run_captured(slow, Duration::from_millis(100)).unwrap();
        assert!(out.timed_out && out.code.is_none());
    }
}

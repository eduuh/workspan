use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bn_core::cmds::{self, Correlation, Record, State};
use bn_core::flock::{self, FlockOutcome};
use bn_core::resolver::Resolved;
use clap::Parser;
use tempfile::NamedTempFile;

#[allow(
    clippy::duplicate_mod,
    reason = "instantiate the owned-group supervisor with a full log sink rather than verify's capped attachment"
)]
#[path = "../verify/process.rs"]
mod process;
type GateLog = Arc<Mutex<Log>>;

fn seconds(value: &str) -> Result<Duration, &'static str> {
    value
        .parse::<f64>()
        .ok()
        .and_then(|n| Duration::try_from_secs_f64(n).ok())
        .filter(|d| !d.is_zero() && Instant::now().checked_add(*d).is_some())
        .ok_or("must be a positive finite number")
}

#[derive(Parser)]
#[command(name = "workspan cmd run", trailing_var_arg = true)]
pub(super) struct Options {
    #[arg(long)]
    label: Option<String>,
    #[arg(long, value_parser = seconds, default_value = "60", allow_negative_numbers = true)]
    interval: Duration,
    #[arg(long, value_parser = seconds, default_value = "180", allow_negative_numbers = true)]
    idle_after: Duration,
    #[arg(long, value_parser = seconds, allow_negative_numbers = true)]
    timeout: Option<Duration>,
    #[arg(long)]
    log: Option<PathBuf>,
    #[arg(required = true)]
    command: Vec<String>,
}

pub(super) fn parse(args: &[String], cwd: &Path, ctx: Option<&Resolved>) -> i32 {
    let options = match Options::try_parse_from(
        std::iter::once("run").chain(args.iter().map(String::as_str)),
    ) {
        Ok(options) => options,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    match options.execute(cwd, ctx, None) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("run: {e}");
            1
        }
    }
}

pub(super) fn rerun(rec: &Record, ctx: Option<&Resolved>) -> io::Result<i32> {
    if rec.state == State::Running {
        return Err(io::Error::other("command is still running"));
    }
    if rec.cleanup_complete == Some(false) {
        return Err(io::Error::other(
            "command cleanup is incomplete; refusing to rerun",
        ));
    }
    if cmds::workspace(&rec.cwd)? != rec.workspace {
        return Err(io::Error::other(
            "original working directory no longer belongs to this workspace",
        ));
    }
    let task = std::env::var("BN_CMD_TASK_UID")
        .ok()
        .filter(|v| !v.is_empty());
    if task != rec.correlation.task_uid {
        return Err(io::Error::other(
            "ambiguous rerun task attribution: explicitly select the original task UID",
        ));
    }
    let timing = |n: f64| seconds(&n.to_string()).map_err(io::Error::other);
    Options {
        label: Some(rec.label.clone()),
        interval: timing(rec.interval)?,
        idle_after: timing(rec.idle_after)?,
        timeout: rec.timeout_seconds.map(timing).transpose()?,
        log: None,
        command: rec.command.clone(),
    }
    .execute(&rec.cwd, ctx, Some(&rec.correlation))
}

struct Log {
    file: File,
    last_output: Instant,
    error: Option<io::Error>,
}

impl Log {
    fn push(&mut self, bytes: &[u8]) {
        self.last_output = Instant::now();
        if self.error.is_none() {
            if let Err(e) = self.file.write_all(bytes) {
                self.error = Some(e);
                // Let the supervisor unwind the whole group on log storage failure.
                let _ = bn_core::signal::send_signal(std::process::id() as i32, libc::SIGTERM);
            }
        }
    }
}

fn open_log(path: Option<&Path>) -> io::Result<(File, PathBuf)> {
    if let Some(path) = path {
        let path = std::path::absolute(path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        return Ok((file, path.canonicalize()?));
    }
    let root = cmds::records_root()?;
    let dir = root
        .parent()
        .ok_or_else(|| io::Error::other("invalid command cache"))?;
    fs::create_dir_all(dir)?;
    let (file, path) = tempfile::Builder::new()
        .prefix("run-")
        .suffix(".log")
        .tempfile_in(dir)?
        .keep()?;
    Ok((file, path.canonicalize()?))
}

fn timestamp() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

struct Retained {
    record: Record,
    path: PathBuf,
    _lock: File,
}

impl Retained {
    fn new(record: Record) -> io::Result<Self> {
        let path = record.path()?;
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid run directory"))?;
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(cmds::records_root()?, fs::Permissions::from_mode(0o700))?;
        let lock = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path.with_extension("lock"))?;
        match flock::try_lock(&lock) {
            FlockOutcome::Acquired => Ok(Self {
                record,
                path,
                _lock: lock,
            }),
            FlockOutcome::Held => Err(io::Error::other("command run lock already held")),
            FlockOutcome::Failed(e) => Err(io::Error::other(e)),
        }
    }

    fn save(&mut self, duration: f64, result: Option<&ResultCode>) -> io::Result<()> {
        let rec = &mut self.record;
        rec.duration = duration;
        if let Some(result) = result {
            rec.finished_at = Some(timestamp());
            rec.exit_code = Some(result.code);
            rec.signal = result.signal;
            rec.cleanup_complete = Some(true);
            rec.state = result.state;
        }
        let mut file = NamedTempFile::new_in(
            self.path
                .parent()
                .ok_or_else(|| io::Error::other("invalid record path"))?,
        )?;
        serde_json::to_writer(file.as_file_mut(), rec)?;
        writeln!(file)?;
        file.persist(&self.path)?;
        Ok(())
    }
}

struct ResultCode {
    code: i32,
    state: State,
    signal: Option<i32>,
}

impl ResultCode {
    fn failed(code: i32) -> Self {
        Self {
            code,
            state: State::Failed,
            signal: None,
        }
    }
}

struct Reporter<'a> {
    start: Instant,
    label: &'a str,
    path: &'a Path,
    retained: Option<Retained>,
    output: mpsc::SyncSender<String>,
}

impl Reporter<'_> {
    fn report(&mut self, action: &str, idle: Option<Duration>, result: Option<&ResultCode>) {
        let elapsed = self.start.elapsed().as_secs_f64();
        let mut text = format!(
            "{action}: {} | {elapsed:.1}s elapsed | log: {}",
            self.label,
            self.path.display()
        );
        if let Some(result) = result {
            text.push_str(&format!(" | exit {}", result.code));
        }
        if let Some(idle) = idle {
            text.push_str(&format!(
                " | WARNING: no output for {:.1}s; progress unknown",
                idle.as_secs_f64()
            ));
        }
        let _ = self.output.try_send(text);
        if let Some(retained) = &mut self.retained {
            if let Err(e) = retained.save(elapsed, result) {
                let _ = self
                    .output
                    .try_send(format!("run: could not record status: {e}"));
            }
        }
    }
}

impl Options {
    fn execute(
        &self,
        cwd: &Path,
        ctx: Option<&Resolved>,
        original: Option<&Correlation>,
    ) -> io::Result<i32> {
        let (file, path) = open_log(self.log.as_deref())?;
        let start = Instant::now();
        let log = Arc::new(Mutex::new(Log {
            file,
            last_output: start,
            error: None,
        }));
        let signals = process::Signals::install()?;
        let mut command = Command::new(&self.command[0]);
        command.args(&self.command[1..]).current_dir(cwd);
        cmds::set_env(
            &mut command,
            if original.is_some() { "runs" } else { "run" },
            ctx,
        );
        let mut correlation = Correlation::current();
        if let Some(previous) = original {
            for (key, field, old) in [
                (
                    "BN_CMD_ATTEMPT_ID",
                    &mut correlation.attempt_id,
                    &previous.attempt_id,
                ),
                (
                    "BN_CMD_SESSION_ID",
                    &mut correlation.session_id,
                    &previous.session_id,
                ),
                (
                    "BN_CMD_VERIFICATION_RUN_ID",
                    &mut correlation.verification_run_id,
                    &previous.verification_run_id,
                ),
            ] {
                if field == old {
                    command.env_remove(key);
                    *field = None;
                }
            }
        }
        let label = self
            .label
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                Path::new(&self.command[0])
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&self.command[0])
            });
        let retain = || {
            Retained::new(Record {
                id: Record::new_id()?,
                workspace: cmds::workspace(cwd)?,
                cwd: cwd.canonicalize()?,
                command: self.command.clone(),
                label: label.to_owned(),
                interval: self.interval.as_secs_f64(),
                idle_after: self.idle_after.as_secs_f64(),
                started_at: timestamp(),
                finished_at: None,
                duration: 0.0,
                state: State::Running,
                exit_code: None,
                log: path.clone(),
                correlation,
                timeout_seconds: self.timeout.map(|d| d.as_secs_f64()),
                signal: None,
                cleanup_complete: None,
            })
        };
        let retained = retain()
            .inspect_err(|e| eprintln!("run: could not record status: {e}"))
            .ok();
        let (output, messages) = mpsc::sync_channel::<String>(64);
        let mut stderr = File::from(io::stderr().as_fd().try_clone_to_owned()?);
        let _guard = IgnoreBrokenPipe::install();
        let writer = std::thread::spawn(move || {
            for message in messages {
                let _ = writeln!(stderr, "{message}");
            }
        });
        let mut reporter = Reporter {
            start,
            label,
            path: &path,
            retained,
            output,
        };
        reporter.report("Starting", None, None);
        let result = self.supervise(&mut command, &log, &signals, &mut reporter);
        reporter.report("Finished", None, Some(&result));
        drop(reporter);
        if self.timeout.is_some() || signals.received().is_some() {
            let until = Instant::now() + Duration::from_secs(1);
            while !writer.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if writer.is_finished() || (self.timeout.is_none() && signals.received().is_none()) {
            let _ = writer.join();
        }
        Ok(result.code)
    }

    fn supervise(
        &self,
        command: &mut Command,
        log: &GateLog,
        signals: &process::Signals,
        reporter: &mut Reporter<'_>,
    ) -> ResultCode {
        if let Err(e) = process::preflight(self.timeout.is_some()) {
            let _ = reporter.output.try_send(format!("run: {e}"));
            return ResultCode::failed(126);
        }
        if let Some(signal) = signals.received() {
            return ResultCode {
                code: 128 + signal,
                state: State::Cancelled,
                signal: None,
            };
        }
        let deadline = self.timeout.map(|timeout| Instant::now() + timeout);
        let mut deadline_reported = false;
        let result = std::thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel::<()>();
            let heartbeat = &mut *reporter;
            let reported = &mut deadline_reported;
            scope.spawn(move || {
                let mut next = Instant::now() + self.interval;
                let mut due = deadline;
                loop {
                    let wake = due.map_or(next, |end| end.min(next));
                    if !matches!(
                        stopped.recv_timeout(wake.saturating_duration_since(Instant::now())),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                    let now = Instant::now();
                    if due.is_some_and(|end| now >= end) {
                        due = None;
                        if signals.received().is_none() {
                            heartbeat.report("Timed out", None, None);
                            *reported = true;
                        }
                    }
                    if now < next {
                        continue;
                    }
                    let idle = log
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .last_output
                        .elapsed();
                    heartbeat.report(
                        "Still running",
                        (idle >= self.idle_after).then_some(idle),
                        None,
                    );
                    next = now + self.interval;
                }
            });
            let result = process::run(command, true, true, log, deadline, signals);
            drop(stop);
            result
        });
        let result = match result {
            Ok(result) => result,
            Err(e) => {
                let action = if e.spawn_failed {
                    "could not start"
                } else {
                    "could not supervise"
                };
                let _ = reporter
                    .output
                    .try_send(format!("run: {action} {}: {}", reporter.label, e.error));
                return ResultCode::failed(if !e.spawn_failed {
                    1
                } else if e.error.kind() == io::ErrorKind::NotFound {
                    127
                } else {
                    126
                });
            }
        };
        let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
        if result.truncated {
            log.push(b"\n[run: output drain truncated after owned process cleanup]\n");
        }
        if let Some(e) = &log.error {
            let _ = reporter
                .output
                .try_send(format!("run: could not write log: {e}"));
            return ResultCode::failed(1);
        }
        let signal = result.status.signal();
        let code = result
            .status
            .code()
            .unwrap_or_else(|| 128 + signal.unwrap_or(0));
        let state = if result.timed_out {
            if !deadline_reported {
                reporter.report("Timed out", None, None);
            }
            State::TimedOut
        } else if result.cancelled.is_some() || signal.is_some() || signals.received().is_some() {
            State::Cancelled
        } else if code == 0 {
            State::Passed
        } else {
            State::Failed
        };
        ResultCode {
            code: if result.timed_out { 124 } else { code },
            state,
            signal,
        }
    }
}

struct IgnoreBrokenPipe;

impl IgnoreBrokenPipe {
    #[allow(
        unsafe_code,
        reason = "closed downstream consumers must not kill the process supervisor"
    )]
    fn install() -> Self {
        // SAFETY: SIG_IGN is a valid signal disposition; child processes reset it at exec.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
        Self
    }
}

impl Drop for IgnoreBrokenPipe {
    fn drop(&mut self) {
        crate::reset_sigpipe();
    }
}

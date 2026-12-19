//! `workspan verify`/`workspan gate` — run the repo verification gate in a snapshot.
use crate::*;
use bn_core::proof::{TerminalOutcome, VerificationIdentity, VerificationOutcome};

mod process;

/// One step in the repo's verification gate (#454, #758).
#[derive(Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum VerifyTarget {
    /// `[repo.<name>].verify`: a native command line, run with `sh -c <cmd>`. Not snapshotted —
    /// there's no shared `jobs/` file to race.
    Command {
        label: String,
        #[serde(rename = "command")]
        cmd: String,
    },
    /// A workspan job script (`jobs/<name>.sh`), run with `sh <path>` after a copy-on-run snapshot.
    Script {
        label: String,
        path: std::path::PathBuf,
    },
    Recipe {
        label: String,
        path: std::path::PathBuf,
    },
}

impl VerifyTarget {
    fn job(label: &str, path: std::path::PathBuf) -> Self {
        let label = label.to_owned();
        if path.extension().is_some_and(|ext| ext == "json") {
            Self::Recipe { label, path }
        } else {
            Self::Script { label, path }
        }
    }

    /// The step label shown while the gate runs.
    pub(crate) fn label(&self) -> &str {
        match self {
            Self::Command { label, .. }
            | Self::Script { label, .. }
            | Self::Recipe { label, .. } => label,
        }
    }

    fn execute(
        &self,
        cwd: &std::path::Path,
        mut run: impl FnMut(&mut std::process::Command) -> std::io::Result<i32>,
    ) -> std::io::Result<i32> {
        let shell = || std::process::Command::new("/bin/sh");
        match self {
            Self::Command { cmd, .. } => run(shell().arg("-c").arg(cmd)),
            Self::Script { path, .. } => {
                let snapshot = snapshot_gate_script(path, &std::env::temp_dir())
                    .unwrap_or_else(|_| path.clone());
                let result = run(shell().arg(&snapshot));
                cleanup_snapshot(&snapshot, path);
                result
            }
            Self::Recipe { path, .. } => {
                // Snapshot the recipe once. A pre-land gate always executes in its
                // disposable checkout, not in the worktree the file came from.
                let recipe = bn_core::cmds::build::Recipe::read(path)?;
                recipe.execute(cwd, &[], &mut |argv| {
                    run(std::process::Command::new(&argv[0]).args(&argv[1..]))
                })
            }
        }
    }
}

/// The ordered, fail-fast verification gate shared by `workspan verify` and pre-land `workspan gate`.
#[derive(Debug)]
pub(crate) struct VerifyGate {
    targets: Vec<VerifyTarget>,
}

impl VerifyGate {
    /// The label recorded in note progress / JSON / gate verdicts.
    pub(crate) fn label(&self) -> String {
        self.targets
            .iter()
            .map(VerifyTarget::label)
            .collect::<Vec<_>>()
            .join("+")
    }

    fn emit_preview(
        &self,
        cwd: &std::path::Path,
        as_json: bool,
        timeout: Option<std::time::Duration>,
    ) {
        if as_json {
            let data = serde_json::json!({
                "dry_run": true,
                "job": self.label(),
                "cwd": cwd,
                "steps": self.targets,
                "timeout_seconds": timeout.map(|duration| duration.as_secs_f64()),
            });
            println!("{}", Envelope::success("verify", data).to_json());
        } else {
            println!("verify {}: DRY RUN (not executed)", self.label());
            println!("working directory: {}", cwd.display());
            if let Some(timeout) = timeout {
                println!(
                    "execution deadline: {}s (after admission)",
                    timeout.as_secs_f64()
                );
            }
            for (index, target) in self.targets.iter().enumerate() {
                match target {
                    VerifyTarget::Command { cmd, .. } => {
                        println!("{}. command: {cmd}", index + 1);
                    }
                    VerifyTarget::Script { label, path } | VerifyTarget::Recipe { label, path } => {
                        println!("{}. {label}: {}", index + 1, path.display());
                    }
                }
            }
        }
    }
}

/// Resolve what the verify gate runs for `ctx` (#454, #758), shared by `workspan verify`
/// ([`emit_verify`]) and the pre-land gate ([`crate::wt::merge::gate_head`]): an explicit `--job`
/// (a workspan job that must exist), else the repo's configured native `[repo.<name>].verify` command,
/// else every available conventional workspan job in build → test → lint order. Explicit and configured
/// gates remain authoritative single-target overrides.
pub(crate) fn resolve_verify_target(
    cfg: &Config,
    ctx: &Resolved,
    job: Option<&str>,
) -> Result<Option<VerifyGate>, String> {
    // An explicit --job forces a file-backed job (never the configured command) and must resolve.
    if let Some(j) = job {
        return match resolver::job_script(cfg, Some(ctx), j) {
            Some((_, path)) => Ok(Some(VerifyGate {
                targets: vec![VerifyTarget::job(j, path)],
            })),
            None => Err(format!(
                "no '{j}' job for {} — create {}/{j}.sh or {j}.json",
                ctx.repo,
                cfg.notes_dir_for(&ctx.repo)
                    .join("jobs")
                    .join(&ctx.repo)
                    .display()
            )),
        };
    }
    // The repo's native verify command, when configured — the repo-agnostic gate.
    if let Some(cmd) = cfg.repo_verify(&ctx.repo) {
        return Ok(Some(VerifyGate {
            targets: vec![VerifyTarget::Command {
                label: cmd.to_string(),
                cmd: cmd.to_string(),
            }],
        }));
    }
    let targets = ["build", "test", "lint"]
        .into_iter()
        .filter_map(|label| {
            resolver::job_script(cfg, Some(ctx), label)
                .map(|(_, path)| VerifyTarget::job(label, path))
        })
        .collect::<Vec<_>>();
    Ok((!targets.is_empty()).then_some(VerifyGate { targets }))
}

/// Copy-on-run snapshot for the verify gate. `script` is a SHARED job file (`jobs/<name>.sh`)
/// resolved across branch/repo/global tiers, so a background job-script/symlink refresh
/// (refresh-all's git fast-forward, install.sh re-linking `jobs/`) can rewrite it mid-run. Copy it
/// to a private, per-process temp (`<dir>/bn-verify-<pid>.sh`), mark it executable, and return that
/// path so the gate runs a stable file no concurrent writer can truncate. The caller removes it
/// after the run.
pub(crate) fn snapshot_gate_script(
    script: &std::path::Path,
    dir: &std::path::Path,
) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    let snap = dir.join(format!("bn-verify-{}.sh", std::process::id()));
    std::fs::copy(script, &snap)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&snap, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(snap)
}

/// Remove a copy-on-run snapshot after the gate has run. No-op when `run_path` is the shared
/// script itself (the snapshot fell back), so we never delete a real `jobs/<name>.sh`.
pub(crate) fn cleanup_snapshot(run_path: &std::path::Path, original: &std::path::Path) {
    if run_path != original {
        let _ = std::fs::remove_file(run_path);
    }
}

/// How long a build waits for a pool slot before running anyway.
///
/// Generous, because a real workspace build is minutes and three waiting builds drain well inside
/// this. Bounded at all, because the alternative to running ungated is not running — and a merge
/// that never lands is a worse failure than a machine that is briefly too busy. See
/// [`bn_core::build_slots`] for why this fails open.
const BUILD_WAIT_MAX_SECS: u64 = 900;

/// How often to re-ask for a slot while waiting. A build is minutes long, so half a second is far
/// below the noise floor and costs one lock acquisition.
const BUILD_POLL_MS: u64 = 500;

/// Take a slot from the machine's build pool, waiting for one if every slot is busy.
///
/// The choke point for *all* heavy verification: both `workspan verify` and the `workspan wt merge` pre-land
/// gate reach a build through this function, so neither has to remember to throttle and neither can
/// be changed into forgetting. A finishing wave — several agents landing at once, each running a
/// full build while other agents are mid-turn — is the case this exists for.
///
/// Returns `None` when the wait budget ran out, meaning *run anyway*: the caller proceeds exactly as
/// it did before this pool existed.
fn build_slot(label: &str, cwd: &std::path::Path) -> Option<bn_core::build_slots::Ticket> {
    use bn_core::build_slots::{self as build, Admission};
    let repo = repo_root(cwd)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cap = build::observe_slots();
    let alive = build::pid_alive;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(BUILD_WAIT_MAX_SECS);
    let mut announced = false;
    loop {
        match build::try_acquire(label, &repo, cap, bn_core::util::now_epoch_secs(), &alive) {
            // An unreadable or unwritable pool must not stop a build; that would make a throttle
            // into a single point of failure for landing anything.
            Err(_) => return None,
            Ok(Admission::Granted(t)) => return Some(t),
            Ok(Admission::Full(held)) => {
                if !announced {
                    announced = true;
                    let who = held
                        .iter()
                        .map(|h| format!("{}/{}", h.repo, h.label))
                        .collect::<Vec<_>>()
                        .join(", ");
                    eprintln!(
                        "→ waiting for a build slot ({}/{cap} busy: {who})",
                        held.len()
                    );
                }
                if std::time::Instant::now() >= deadline {
                    eprintln!(
                        "→ build slot never freed after {BUILD_WAIT_MAX_SECS}s — running anyway"
                    );
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(BUILD_POLL_MS));
            }
        }
    }
}

/// Execute an ordered verification gate, stopping at the first failing step. Job scripts are
/// snapshotted independently immediately before execution; configured commands run via `sh -c`.
/// Captured mode echoes child output to stderr so JSON stdout remains clean.
///
/// Holds a build-pool slot for the whole run — see [`build_slot`].
pub(crate) fn run_verify_gate(
    gate: &VerifyGate,
    cwd: &std::path::Path,
    stream: bool,
    cargo_target_dir: Option<&std::path::Path>,
) -> Result<i32, String> {
    run_verify_gate_to(gate, cwd, stream, cargo_target_dir, None)
}

/// A shared, bounded copy of a gate's output, kept to attach as proof.
pub(crate) type GateLog = std::sync::Arc<std::sync::Mutex<bn_core::proof::tee::CappedLog>>;

/// [`run_verify_gate`], also teeing every step's output into `log` when given. The terminal sees
/// exactly what it did before; the log gets a bounded copy.
pub(crate) fn run_verify_gate_to(
    gate: &VerifyGate,
    cwd: &std::path::Path,
    stream: bool,
    cargo_target_dir: Option<&std::path::Path>,
    log: Option<&GateLog>,
) -> Result<i32, String> {
    let options = VerifyOptions {
        timeout: None,
        identity: VerificationIdentity::new()?,
    };
    Ok(outcome_code(&run_verify_gate_observed(
        gate,
        cwd,
        stream,
        cargo_target_dir,
        log,
        options,
        || {},
    )))
}

pub(crate) struct VerifyOptions {
    pub(crate) timeout: Option<std::time::Duration>,
    pub(crate) identity: VerificationIdentity,
}

pub(crate) fn outcome_code(outcome: &VerificationOutcome) -> i32 {
    match outcome.terminal {
        TerminalOutcome::Passed if outcome.successful() => 0,
        TerminalOutcome::TimedOut => 124,
        TerminalOutcome::Cancelled => 128 + outcome.signal.unwrap_or(libc::SIGTERM),
        _ => outcome.exit_code.filter(|code| *code != 0).unwrap_or(1),
    }
}

pub(crate) fn run_verify_gate_observed(
    gate: &VerifyGate,
    cwd: &std::path::Path,
    stream: bool,
    cargo_target_dir: Option<&std::path::Path>,
    log: Option<&GateLog>,
    options: VerifyOptions,
    before_spawn: impl FnOnce(),
) -> VerificationOutcome {
    let _slot = build_slot(&gate.label(), cwd);
    let inherit_stdin = stream || log.is_some();
    let log = log.cloned().unwrap_or_default();
    let mut outcome = VerificationOutcome {
        version: 1,
        identity: options.identity,
        ..VerificationOutcome::default()
    };
    let signals =
        process::preflight(options.timeout.is_some()).and_then(|_| process::Signals::install());
    before_spawn();
    let start = std::time::Instant::now();
    outcome.started_at = bn_core::util::now_stamp();
    let deadline = options
        .timeout
        .and_then(|timeout| start.checked_add(timeout));
    if options.timeout.is_some() && deadline.is_none() {
        outcome.terminal = TerminalOutcome::Failed;
        log.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(b"invalid execution deadline\n");
    } else {
        match signals {
            Ok(signals) => execute_gate(
                gate,
                cwd,
                stream,
                inherit_stdin,
                cargo_target_dir,
                &log,
                deadline,
                &signals,
                &mut outcome,
            ),
            Err(error) => {
                outcome.terminal = TerminalOutcome::SpawnFailed;
                let message = format!("could not prepare verification: {error}\n");
                log.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(message.as_bytes());
                eprintln!("verify: {message}");
            }
        }
    }
    outcome.cleanup_complete = true;
    outcome.finished_at = bn_core::util::now_stamp();
    outcome.elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    outcome.truncated |= log.lock().unwrap_or_else(|e| e.into_inner()).finish().1;
    outcome
}

#[allow(clippy::too_many_arguments)]
fn execute_gate(
    gate: &VerifyGate,
    cwd: &std::path::Path,
    stream: bool,
    inherit_stdin: bool,
    cargo_target_dir: Option<&std::path::Path>,
    log: &GateLog,
    deadline: Option<std::time::Instant>,
    signals: &process::Signals,
    outcome: &mut VerificationOutcome,
) {
    let gate_path = crate::cmd::cron::job_path();
    let aggregate = gate.targets.len() > 1;

    for target in &gate.targets {
        outcome.exit_code = None;
        outcome.signal = None;
        if aggregate {
            eprintln!("→ verify {}", target.label());
        }
        if let Some(signal) = signals.received() {
            outcome.terminal = TerminalOutcome::Cancelled;
            outcome.signal = Some(signal);
            return;
        }
        if deadline.is_some_and(|end| std::time::Instant::now() >= end) {
            outcome.terminal = TerminalOutcome::TimedOut;
            return;
        }
        let line = format!("$ {} ({})\n", target.label(), cwd.display());
        log.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(line.as_bytes());
        outcome.terminal = TerminalOutcome::Unknown;
        let result = target.execute(cwd, |cmd| {
            use std::os::unix::process::ExitStatusExt;
            outcome.exit_code = None;
            outcome.signal = signals.received();
            if outcome.signal.is_some() {
                outcome.terminal = TerminalOutcome::Cancelled;
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            if deadline.is_some_and(|end| std::time::Instant::now() >= end) {
                outcome.terminal = TerminalOutcome::TimedOut;
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            cmd.current_dir(cwd).env("PATH", &gate_path);
            if let Some(target_dir) = cargo_target_dir {
                cmd.env("CARGO_TARGET_DIR", target_dir);
            }
            let result =
                process::run(cmd, stream, inherit_stdin, log, deadline, signals).map_err(|e| {
                    if e.spawn_failed {
                        outcome.terminal = TerminalOutcome::SpawnFailed;
                    }
                    e.error
                })?;
            outcome.exit_code = result.status.code();
            outcome.signal = result.cancelled.or_else(|| result.status.signal());
            outcome.truncated |= result.truncated;
            // An interrupted or expired command must never enter a fallback step,
            // even when its TERM handler deliberately returns success.
            if result.timed_out {
                outcome.terminal = TerminalOutcome::TimedOut;
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            if outcome.signal.is_some() {
                outcome.terminal = TerminalOutcome::Cancelled;
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            Ok(outcome.exit_code.unwrap_or(1))
        });
        match result {
            Ok(code) => {
                outcome.exit_code = Some(code);
                outcome.terminal = if code == 0 {
                    TerminalOutcome::Passed
                } else {
                    TerminalOutcome::Failed
                };
            }
            Err(_)
                if matches!(
                    outcome.terminal,
                    TerminalOutcome::TimedOut | TerminalOutcome::Cancelled
                ) =>
            {
                return
            }
            Err(error) => {
                if outcome.terminal != TerminalOutcome::SpawnFailed {
                    outcome.terminal = TerminalOutcome::Failed;
                }
                outcome.exit_code = None;
                let message = format!("failed to run {}: {error}\n", target.label());
                log.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(message.as_bytes());
            }
        }
        if outcome.terminal != TerminalOutcome::Passed {
            return;
        }
    }
}

/// Resolve the worktree root even when verification starts in a subdirectory.
fn repo_root(dir: &std::path::Path) -> std::path::PathBuf {
    crate::git::git_capture(&["rev-parse", "--show-toplevel"], Some(dir), true)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dir.to_path_buf())
}

/// Run the verification gate and record its result, or preview it without execution or writes.
/// Executed runs exit with the first failing step's status so an agent can gate "done" on them.
pub(crate) fn emit_verify(cfg: &Config, args: VerifyCommandArgs, as_json: bool) {
    let VerifyCommandArgs {
        gate: VerifyArgs { job, for_, timeout },
        dry_run,
    } = args;
    let cwd = std::env::current_dir().unwrap_or_default();
    let Ok(ctx) = resolver::resolve(cfg, &cwd) else {
        fail("workspan verify: not in a git repo");
    };
    // Resolve what to gate on (#454, #758): an explicit --job, else the repo's native
    // `[repo].verify` command, else every available build/test/lint job.
    let target = match resolve_verify_target(cfg, &ctx, job.as_deref()) {
        Ok(Some(t)) => t,
        Ok(None) => fail(&format!(
            "workspan verify: no build, test, or lint job for {} — create one under {}",
            ctx.repo,
            cfg.notes_dir_for(&ctx.repo)
                .join("jobs")
                .join(&ctx.repo)
                .display()
        )),
        Err(msg) => fail(&format!("workspan verify: {msg}")),
    };
    if dry_run {
        target.emit_preview(&cwd, as_json, timeout);
        return;
    }
    let job_name = target.label();
    let log = GateLog::default();
    let mut identity = VerificationIdentity::new().unwrap_or_else(|e| fail(&e));
    identity.task_uid = bn_core::pipeline::gate::governing_task(cfg, &ctx.repo, &ctx.branch)
        .and_then(|task| task.uid().map(str::to_string));
    let inputs = bn_core::proof::fingerprint::inputs(cfg, &ctx.repo);
    let root = repo_root(&cwd);
    let mut before = None;
    let mut verification = run_verify_gate_observed(
        &target,
        &cwd,
        !as_json,
        None,
        Some(&log),
        VerifyOptions { timeout, identity },
        || before = inputs.map(|inputs| bn_core::proof::fingerprint::capture(&root, inputs)),
    );
    if let Some(before) = before {
        verification.workspace = Some(bn_core::proof::fingerprint::WorkspaceBinding {
            before,
            after: bn_core::proof::fingerprint::capture(&root, inputs.unwrap_or_default()),
        });
    }
    let code = outcome_code(&verification);
    let pass = verification.successful();
    let workspace_stable = verification
        .workspace
        .as_ref()
        .map(|binding| binding.stable().is_some());
    if workspace_stable == Some(false) {
        eprintln!("workspan verify: workspace changed or capture incomplete; this run cannot prove current workspace readiness");
    }

    // Keep the run as proof, then record the outcome in the note's Progress pointing at it.
    let head = if inputs.is_none() {
        bn_core::proof::head(cfg, &ctx)
    } else {
        bn_core::proof::Head::default()
    };
    let proof = crate::cmd::proof::record_run_outcome(
        cfg,
        &ctx,
        crate::cmd::proof::Run {
            kind: bn_core::proof::Kind::Verify,
            job: &job_name,
            code,
            log: &log,
            sha: head.sha,
            dirty: head.dirty,
            for_: &for_,
        },
        Some(verification.clone()),
    );
    let bullet = format!(
        "{} — verify {job_name}: {}{}",
        bn_core::util::now_stamp(),
        if pass { "PASS ✓" } else { "FAIL ✗" },
        proof
            .as_deref()
            .map(|p| format!(" → proof {p}"))
            .unwrap_or_default()
    );
    let _ = bn_core::task_doc::append_context(cfg, &ctx, "Validation", &bullet);

    if as_json {
        // The command succeeded in *determining* the result; the gate outcome is `pass` (and the
        // process exit code below), so the envelope always carries the data — never drops `pass`.
        let data = serde_json::json!({ "job": job_name, "pass": pass, "code": code, "proof": proof, "verification": verification, "workspace_stable": workspace_stable });
        println!("{}", Envelope::success("verify", data).to_json());
    } else if pass {
        println!("verify {job_name}: PASS ✓");
    } else if verification.terminal == TerminalOutcome::TimedOut {
        println!("verify {job_name}: TIMED OUT (partial output retained)");
    } else {
        println!("verify {job_name}: FAIL ✗");
    }
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed_options() -> VerifyOptions {
        VerifyOptions {
            timeout: Some(std::time::Duration::from_secs(1)),
            identity: VerificationIdentity::new().unwrap(),
        }
    }

    #[test]
    fn recipe_keeps_one_snapshot_identity_and_deadline_across_steps() {
        use bn_core::test_support::{config, env_lock, EnvGuard};
        let _lock = env_lock();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let _state = EnvGuard::set("BN_STATE_DIR", root.join("state"));
        let jobs = root.join("jobs/demo");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::write(
            jobs.join("test.json"),
            r#"{"steps":[
                {"argv":["mv","jobs/demo/test.json","moved.json"]},
                {"argv":["printenv","CARGO_TARGET_DIR"]},
                {"argv":["sleep","5"],"fallback":["touch","should-not-run"]}
            ]}"#,
        )
        .unwrap();
        let ctx = Resolved {
            repo: "demo".into(),
            branch: "main".into(),
        };
        let gate = resolve_verify_target(&config(root), &ctx, Some("test"))
            .unwrap()
            .unwrap();
        let options = timed_options();
        let identity = options.identity.clone();
        let log = GateLog::default();
        let result = run_verify_gate_observed(
            &gate,
            root,
            false,
            Some(&root.join("shared-target")),
            Some(&log),
            options,
            || {},
        );
        assert_eq!(result.identity, identity);
        assert_eq!(result.terminal, TerminalOutcome::TimedOut);
        assert_eq!(outcome_code(&result), 124);
        assert!(result.cleanup_complete);
        assert!(root.join("moved.json").exists());
        assert!(!root.join("should-not-run").exists());
        let output = log.lock().unwrap().finish().0;
        assert!(String::from_utf8_lossy(&output).contains("shared-target"));
    }

    #[test]
    fn deadline_is_gate_wide_and_cannot_pass_after_term_exit_zero() {
        let _lock = bn_core::test_support::env_lock();
        let temp = tempfile::tempdir().unwrap();
        let _state =
            bn_core::test_support::EnvGuard::set("BN_STATE_DIR", temp.path().join("state"));
        let gate = VerifyGate {
            targets: vec![
                VerifyTarget::Command { label: "first".into(), cmd: "sleep 0.3".into() },
                VerifyTarget::Command {
                    label: "second".into(),
                    cmd: "trap 'exit 0' TERM; echo partial-out; echo partial-err >&2; sleep 0.9; echo must-not-finish".into(),
                },
                VerifyTarget::Command { label: "never".into(), cmd: "echo must-not-run".into() },
            ],
        };
        let log = GateLog::default();
        let result = run_verify_gate_observed(
            &gate,
            temp.path(),
            false,
            None,
            Some(&log),
            timed_options(),
            || {},
        );
        assert_eq!(result.terminal, TerminalOutcome::TimedOut);
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(outcome_code(&result), 124);
        assert!(!result.successful());
        assert!(result.cleanup_complete);
        let text = String::from_utf8(log.lock().unwrap().finish().0).unwrap();
        assert!(
            text.contains("partial-out") && text.contains("partial-err"),
            "{text}"
        );
        assert!(
            !text.contains("must-not-finish") && !text.contains("must-not-run"),
            "{text}"
        );
        let raw = VerifyGate {
            targets: vec![VerifyTarget::Command {
                label: "raw".into(),
                cmd: "exit 124".into(),
            }],
        };
        let result =
            run_verify_gate_observed(&raw, temp.path(), false, None, None, timed_options(), || {});
        assert_eq!(result.terminal, TerminalOutcome::Failed);
        assert_eq!(outcome_code(&result), 124);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn deadline_escalates_after_leader_exit_without_killing_unrelated_process() {
        let _lock = bn_core::test_support::env_lock();
        let temp = tempfile::tempdir().unwrap();
        let _state =
            bn_core::test_support::EnvGuard::set("BN_STATE_DIR", temp.path().join("state"));
        struct Sentinel(std::process::Child);
        impl Drop for Sentinel {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut sentinel = Sentinel(
            std::process::Command::new("sleep")
                .arg("100")
                .spawn()
                .unwrap(),
        );
        let pidfile = temp.path().join("owned.pid");
        let gate = VerifyGate {
            targets: vec![VerifyTarget::Command {
                label: "descendant".into(),
                cmd: format!(
                    "sh -c 'trap \"\" TERM; echo $$ > {}; echo descendant-ready; exec sleep 100' &",
                    pidfile.display()
                ),
            }],
        };
        let log = GateLog::default();
        let result = run_verify_gate_observed(
            &gate,
            temp.path(),
            false,
            None,
            Some(&log),
            timed_options(),
            || {},
        );
        assert_eq!(result.terminal, TerminalOutcome::TimedOut);
        assert!(result.cleanup_complete);
        assert!(sentinel.0.try_wait().unwrap().is_none());
        let pid = std::fs::read_to_string(pidfile).unwrap();
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
            assert_eq!(
                stat.rsplit_once(')').unwrap().1.split_whitespace().next(),
                Some("Z")
            );
        }
        let text = String::from_utf8(log.lock().unwrap().finish().0).unwrap();
        assert!(text.contains("descendant-ready"));
    }

    #[test]
    fn preview_targets_expose_the_command_or_resolved_script_path() {
        let command = VerifyTarget::Command {
            label: "test".to_string(),
            cmd: "cargo test && cargo clippy".to_string(),
        };
        let script = VerifyTarget::Script {
            label: "lint".to_string(),
            path: std::path::PathBuf::from("/jobs/lint.sh"),
        };

        assert_eq!(
            serde_json::to_value(command).unwrap(),
            serde_json::json!({
                "kind": "command", "label": "test", "command": "cargo test && cargo clippy"
            })
        );
        assert_eq!(
            serde_json::to_value(script).unwrap(),
            serde_json::json!({"kind": "script", "label": "lint", "path": "/jobs/lint.sh"})
        );
    }

    /// A teed run keeps both streams and the step header in the log, and still reports the
    /// step's own exit code.
    #[test]
    fn a_teed_gate_captures_both_streams_and_the_exit_code() {
        let _lock = bn_core::test_support::env_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let _state =
            bn_core::test_support::EnvGuard::set("BN_STATE_DIR", temp.path().join("state"));
        let gate = VerifyGate {
            targets: vec![VerifyTarget::Command {
                label: "noisy".to_string(),
                cmd: "echo to-out; echo to-err >&2; exit 3".to_string(),
            }],
        };
        let log = GateLog::default();
        let code = run_verify_gate_to(&gate, temp.path(), false, None, Some(&log)).expect("runs");
        assert_eq!(code, 3);
        let (bytes, truncated) = log.lock().unwrap().finish();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!truncated);
        assert!(text.starts_with("$ noisy"), "{text}");
        assert!(text.contains("to-out") && text.contains("to-err"), "{text}");
    }

    /// A verify gate runs the user's own script, which routinely shells out to `workspan`. It must get
    /// the same PATH every other job process gets — the one whose leading entry is workspan's own
    /// directory. Re-deriving `~/.local/bin:~/.bin:$PATH` here is what left staff gathers exiting
    /// 127 under the scheduler, so assert the shared prelude rather than an equivalent-looking
    /// string.
    #[test]
    fn the_verify_gate_runs_under_the_shared_job_path() {
        let _lock = bn_core::test_support::env_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let _state =
            bn_core::test_support::EnvGuard::set("BN_STATE_DIR", temp.path().join("state"));
        let observed = temp.path().join("path.txt");
        let gate = VerifyGate {
            targets: vec![VerifyTarget::Command {
                label: "echo-path".to_string(),
                cmd: format!("printf %s \"$PATH\" > {}", observed.display()),
            }],
        };

        let code = run_verify_gate(&gate, temp.path(), false, None).expect("gate runs");

        assert_eq!(code, 0, "the echo-path gate should succeed");
        let path = std::fs::read_to_string(&observed).expect("gate wrote its PATH");
        assert_eq!(path, crate::cmd::cron::job_path());
        let exe_dir = std::env::current_exe()
            .expect("current exe")
            .parent()
            .expect("exe dir")
            .to_string_lossy()
            .into_owned();
        assert_eq!(path.split(':').next(), Some(exe_dir.as_str()));
    }
}

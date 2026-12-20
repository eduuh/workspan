//! `workspan forge-agent` and the `forge-agent` job: work Forge activities assigned to an agent member.
//!
//! One tick, under a machine-wide lock so two overlapping ticks never both claim:
//! 1. **Reconcile** every run this node holds against `workspan agent live`: heartbeat a running agent;
//!    report `completed` once it ran `workspan agent done`; report `blocked` when its window is gone or it
//!    overran `max_runtime_mins`. A finished or dead run's window is killed with `workspan agent kill`.
//!    A heartbeat that comes back `lost` means another node owns the task now, so ours is killed.
//! 2. **Claim** one task if there is capacity: ask Forge for claimable tasks, pick the first whose
//!    repo is cloned here, claim it (Forge's conditional update makes exactly one node win), and
//!    `workspan dispatch` an agent onto it. A dispatch that fails releases the claim straight away.
//!
//! The rules live in [`bn_core::forge_app::agent`]; this file is the IO around them. Forge is reached
//! through `workspan-mcp --forge-call`, so this binary needs no HTTP client.

use crate::*;
use bn_core::forge_app::agent::{self as fa, Endpoint, LiveView, Run, RunAction, Runs};
use serde_json::{json, Value};
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Subcommand, Debug)]
pub(crate) enum ForgeAgentCmd {
    /// Show whether this machine is opted in, which Forge server it uses, and the runs it holds.
    Status,
    /// Run one tick now: reconcile held runs, then claim and dispatch at most one task.
    RunOnce,
    /// Give a task back to Forge without finishing it, and kill its local agent if one is running.
    Release {
        /// The Forge activity id.
        id: String,
    },
    /// Experimental: connect this machine in one step. Uses the Forge MCP entry, or the
    /// `workspan forge login` key (running `forge login` first when there is none), checks the
    /// connection, then runs a tick straight away.
    Connect {
        /// Use a pasted `fam_` agent key instead of the OAuth sign-in (for pipes and scripts).
        #[arg(long, conflicts_with = "automate")]
        paste: bool,
        /// Mint a `fam_` agent key by automating a dedicated browser profile (`workspan forge
        /// login`) instead of the OAuth sign-in.
        #[arg(long)]
        automate: bool,
        /// Then connect every mesh machine too, sending the key over ssh stdin.
        #[arg(long)]
        mesh: bool,
        /// Make Forge the task provider (`[tasks] provider = "forge"` in this machine's config.toml)
        /// without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Experimental: tick every `--every` seconds in the foreground, so work is picked up in
    /// seconds rather than at the next five-minute tick. Ctrl-C stops it.
    Watch {
        /// Seconds between ticks.
        #[arg(long, default_value_t = 30)]
        every: u64,
    },
}

/// `workspan forge-agent <sub>`.
pub(crate) fn emit_forge_agent(cfg: &Config, action: ForgeAgentCmd, json: bool) -> i32 {
    match action {
        ForgeAgentCmd::Status => status(cfg, json),
        ForgeAgentCmd::RunOnce => tick(cfg, true),
        ForgeAgentCmd::Release { id } => release(cfg, &id, json),
        ForgeAgentCmd::Connect {
            paste,
            automate,
            mesh,
            yes,
        } => connect(cfg, paste, automate, mesh, yes, json),
        ForgeAgentCmd::Watch { every } => watch(cfg, every),
    }
}

/// The `forge-agent` job, run from the five-minute tick. Silent and 0 when not opted in.
pub(crate) fn job_forge_agent(cfg: &Config, _ctx: Option<&Resolved>) -> i32 {
    tick(cfg, false)
}

fn state_path() -> PathBuf {
    bn_core::resolver::state_dir()
        .join("forge-agent")
        .join("runs.json")
}

fn load_runs() -> Runs {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_runs(runs: &Runs) {
    let path = state_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(runs).unwrap_or_default();
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// The file the Forge entry is read from: `BN_FORGE_AGENT_MCP_CONFIG`, else
/// `[forge_agent] mcp_config`, else `~/.claude.json`.
fn mcp_config_path(cfg: &Config) -> Option<PathBuf> {
    std::env::var("BN_FORGE_AGENT_MCP_CONFIG")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .or_else(|| cfg.forge_agent.mcp_config.clone())
        .map(|p| match p.strip_prefix("~/") {
            Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
            None => PathBuf::from(p),
        })
        .or_else(|| Some(dirs::home_dir()?.join(".claude.json")))
}

/// The Forge entry from the MCP config; when experimental and there is none, the
/// `workspan forge login` key against `[tasks] forge_url`.
fn endpoint(cfg: &Config) -> Option<Endpoint> {
    let from_mcp = mcp_config_path(cfg)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| fa::discover_endpoint(&text, &cfg.forge_agent));
    from_mcp.or_else(|| {
        if !fa::experimental(&cfg.forge_agent) {
            return None;
        }
        let (token, source) = bn_core::forge_app::resolve_token().ok()?;
        match source {
            // An OAuth access token has no `fam_` shape to check; the server is the judge.
            bn_core::forge_app::TokenSource::OAuth(_) => (cfg.forge_agent.enabled != Some(false))
                .then(|| Endpoint {
                    name: "forge-oauth".into(),
                    url: cfg.tasks_forge_url.clone(),
                    token,
                }),
            _ => fa::login_endpoint(&cfg.tasks_forge_url, &token, &cfg.forge_agent),
        }
    })
}

/// How a tick reaches Forge. Default: one `workspan-mcp --forge-call` process per call.
/// Experimental: one in-process MCP session reused by every call in the tick.
enum Forge {
    Subprocess(Endpoint),
    Session(bn_core::forge_app::client::McpHttp),
}

impl Forge {
    fn open(cfg: &Config, ep: Endpoint) -> Forge {
        if fa::experimental(&cfg.forge_agent) {
            Forge::Session(bn_core::forge_app::client::McpHttp::new(ep.url, ep.token))
        } else {
            Forge::Subprocess(ep)
        }
    }

    /// One Forge tool call. `Err` carries a readable reason.
    fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        match self {
            Forge::Subprocess(ep) => call(ep, tool, arguments),
            Forge::Session(mcp) => mcp
                .call_tool(tool, arguments)
                .map_err(|e| format!("{tool}: {e}")),
        }
    }
}

/// Who this node is to Forge: `workspan@<machine>`.
fn claimer() -> String {
    format!("bn@{}", bn_core::worker::node_id())
}

/// One Forge tool call through `workspan-mcp --forge-call`. `Err` carries a readable reason.
fn call(ep: &Endpoint, tool: &str, arguments: Value) -> Result<Value, String> {
    let req = json!({ "url": ep.url, "token": ep.token, "tool": tool, "arguments": arguments });
    let mut child = Command::new(crate::mcp::resolve_bn_mcp())
        .arg("--forge-call")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not run workspan-mcp: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(req.to_string().as_bytes())
            .map_err(|e| format!("writing to workspan-mcp: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for workspan-mcp: {e}"))?;
    let reply: Value = String::from_utf8_lossy(&out.stdout)
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str(l).ok())
        .ok_or_else(|| format!("{tool}: workspan-mcp gave no reply"))?;
    if reply["ok"].as_bool() == Some(true) {
        Ok(reply["result"].clone())
    } else {
        Err(format!(
            "{tool}: {}",
            reply["error"].as_str().unwrap_or("failed")
        ))
    }
}

/// `workspan agent live`, keyed by `(repo lowercased, branch)`, with each row's kill target.
fn live_agents() -> Vec<(String, String, String, LiveView)> {
    let Ok(out) = bn_core::bn_subprocess::run(&["agent", "live"], None) else {
        return Vec::new();
    };
    out.json
        .as_ref()
        .and_then(|j| j["data"]["agents"].as_array())
        .map(|rows| {
            rows.iter()
                .map(|r| {
                    let s = |k: &str| r[k].as_str().unwrap_or_default().to_string();
                    let view = LiveView {
                        has_window: r["has_window"].as_bool().unwrap_or(false),
                        state: s("state"),
                    };
                    (s("repo").to_ascii_lowercase(), s("branch"), s("target"), view)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn live_for<'a>(
    live: &'a [(String, String, String, LiveView)],
    run: &Run,
) -> Option<&'a (String, String, String, LiveView)> {
    // Windows are named with slashes dashed, so accept either spelling of the branch.
    let dashed = run.branch.replace('/', "-");
    live.iter().find(|(repo, branch, _, _)| {
        repo.eq_ignore_ascii_case(&run.repo) && (*branch == run.branch || *branch == dashed)
    })
}

fn kill(target: &str) {
    let _ = bn_core::bn_subprocess::run(&["agent", "kill", target], None);
}

/// The PR recorded on a run's branch note, if any. `workspan pr` reads the worktree it runs in.
fn pr_url(run: &Run) -> Option<String> {
    let wt = PathBuf::from(run.worktree.as_deref()?);
    let out = bn_core::bn_subprocess::run(&["pr", "--show"], Some(&wt)).ok()?;
    out.json.as_ref()?["data"]["url"].as_str().map(str::to_string)
}

fn tick(cfg: &Config, verbose: bool) -> i32 {
    let say = |msg: &str| {
        if verbose {
            println!("{msg}");
        }
    };
    let Some(ep) = endpoint(cfg) else {
        say("forge-agent: not opted in (no Forge MCP entry with a fam_ key, or disabled)");
        return 0;
    };
    let forge = Forge::open(cfg, ep);

    let lock_path = state_path().with_file_name("tick.lock");
    if let Some(dir) = lock_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let lock = match bn_core::flock::open_lock_file(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("forge-agent: {e}");
            return 1;
        }
    };
    let _lock = match bn_core::flock::try_lock(&lock) {
        bn_core::flock::FlockOutcome::Acquired => bn_core::flock::LockGuard::new(lock),
        bn_core::flock::FlockOutcome::Held => {
            say("forge-agent: another tick is running");
            return 0;
        }
        bn_core::flock::FlockOutcome::Failed(e) => {
            eprintln!("forge-agent: lock: {e}");
            return 1;
        }
    };

    let me = claimer();
    let fc = &cfg.forge_agent;
    let mut runs = load_runs();
    let mut failed = false;

    // 1. Reconcile what we hold.
    let live = live_agents();
    let now = bn_core::util::now_epoch_secs();
    let mut kept = Vec::new();
    for run in std::mem::take(&mut runs.runs) {
        let row = live_for(&live, &run);
        let action = fa::reconcile(&run, row.map(|r| &r.3), now, fc.max_runtime_mins);
        let target = row.map_or_else(|| run.target(), |r| r.2.clone());
        match action {
            RunAction::Heartbeat => {
                let args = json!({"id": run.activity_id, "claimer": me, "leaseSeconds": fc.lease_secs});
                match forge.call( "heartbeat_activity", args) {
                    Ok(v) if v["ok"].as_bool() == Some(true) => kept.push(run),
                    Ok(v) => {
                        say(&format!(
                            "forge-agent: lost {} ({}); stopping {target}",
                            run.activity_id,
                            fa::reply_reason(&v).unwrap_or("rejected")
                        ));
                        kill(&target);
                    }
                    // Forge unreachable: keep running and try again next tick. The lease covers
                    // a missed beat or two.
                    Err(e) => {
                        eprintln!("forge-agent: {e}");
                        failed = true;
                        kept.push(run);
                    }
                }
            }
            RunAction::Complete | RunAction::Block(_) => {
                let (outcome, summary) = match &action {
                    RunAction::Complete => (
                        "completed",
                        format!("Done by {me} on branch {}.", run.branch),
                    ),
                    RunAction::Block(why) => ("blocked", format!("{me}: {why} (branch {}).", run.branch)),
                    RunAction::Heartbeat => unreachable!(),
                };
                let mut args = json!({
                    "id": run.activity_id, "claimer": me, "outcome": outcome, "summary": summary,
                });
                if let Some(pr) = pr_url(&run) {
                    args["prUrl"] = json!(pr);
                }
                kill(&target);
                match forge.call( "finish_activity", args) {
                    Ok(v) => say(&format!(
                        "forge-agent: {} {} → {outcome}{}",
                        run.activity_id,
                        run.title,
                        fa::reply_reason(&v)
                            .map(|r| format!(" (forge: {r})"))
                            .unwrap_or_default()
                    )),
                    // The window is already gone; keep the run so the report is retried.
                    Err(e) => {
                        eprintln!("forge-agent: {e}");
                        failed = true;
                        kept.push(run);
                    }
                }
            }
        }
    }
    runs.runs = kept;
    save_runs(&runs);

    // 2. Claim one more if there is room.
    if runs.runs.len() >= fc.max_concurrent {
        say("forge-agent: at capacity");
        return i32::from(failed);
    }
    let list = match forge.call(
        "list_bn_tasks",
        json!({"includeCompletedSinceDays": 0, "claimable": true}),
    ) {
        Ok(v) => fa::parse_task_list(&v),
        Err(e) => {
            eprintln!("forge-agent: {e}");
            return 1;
        }
    };
    let repos: Vec<(String, String)> = bn_core::lifecycle::cloned_repo_dirs(cfg)
        .into_iter()
        .filter_map(|(name, dir)| Some((name, bn_core::forge::origin_url(&dir)?)))
        .collect();
    let Some((task, repo)) = fa::pick_task(&list, &runs, &repos, fc.max_concurrent) else {
        say(&format!(
            "forge-agent: nothing to claim ({} claimable, none for a repo cloned here)",
            list.len()
        ));
        return i32::from(failed);
    };

    let claim = forge.call(
        "claim_activity",
        json!({"id": task.id, "claimer": me, "leaseSeconds": fc.lease_secs}),
    );
    match claim {
        Ok(v) if v["claimed"].as_bool() == Some(true) => {}
        Ok(v) => {
            say(&format!(
                "forge-agent: {} not claimed ({})",
                task.id,
                fa::reply_reason(&v).unwrap_or("rejected")
            ));
            return i32::from(failed);
        }
        Err(e) => {
            eprintln!("forge-agent: {e}");
            return 1;
        }
    }

    let branch = fa::branch_for(task);
    let brief = fa::brief(task);
    let agent_flag = match &fc.harness {
        Some(h) => format!("--agent={h}"),
        None => "--agent".to_string(),
    };
    let args = [
        "dispatch",
        brief.as_str(),
        "--repo",
        repo.as_str(),
        "--branch",
        branch.as_str(),
        "--name",
        task.title.as_str(),
        agent_flag.as_str(),
        "--yolo",
        "--no-plan-review",
    ];
    // Declared as the target repo's own dispatch so the cross-repo-session guard lets it through.
    let home = dirs::home_dir();
    let out = bn_core::bn_subprocess::run_with_env(
        &args,
        home.as_deref(),
        &[("BN_WORKER_REPO", repo.as_str())],
    );
    let data = out
        .as_ref()
        .ok()
        .and_then(|o| o.json.as_ref())
        .map(|j| j["data"].clone())
        .unwrap_or(Value::Null);
    if data["agent_launched"].as_bool() != Some(true) {
        let why = match &out {
            Err(e) => e.to_string(),
            Ok(o) => o
                .json
                .as_ref()
                .and_then(|j| j["error"]["message"].as_str())
                .or_else(|| data["reason"].as_str())
                .unwrap_or("agent did not launch")
                .to_string(),
        };
        eprintln!("forge-agent: dispatch for {} failed: {why}; releasing", task.id);
        let _ = forge.call(
            "release_activity",
            json!({"id": task.id, "claimer": me, "reason": format!("dispatch failed: {why}")}),
        );
        return 1;
    }

    runs.runs.push(Run {
        activity_id: task.id.clone(),
        title: task.title.clone(),
        repo: repo.clone(),
        branch: data["branch"].as_str().unwrap_or(&branch).to_string(),
        worktree: data["worktree"].as_str().map(str::to_string),
        claimed_at: bn_core::util::now_epoch_secs(),
    });
    save_runs(&runs);
    say(&format!(
        "forge-agent: claimed {} \"{}\" → {repo}:{branch}",
        task.id, task.title
    ));
    i32::from(failed)
}

fn status(cfg: &Config, json: bool) -> i32 {
    if json {
        let data = agent_status_json(cfg);
        println!("{}", Envelope::success("forge_agent", data).to_json());
    } else {
        print_agent_status(cfg);
    }
    0
}

/// The agent loop's state on this machine, for `forge-agent status --json` and the `agent` key of
/// `workspan forge status --json`.
pub(crate) fn agent_status_json(cfg: &Config) -> Value {
    let ep = endpoint(cfg);
    json!({
        "enabled": ep.is_some(),
        "experimental": fa::experimental(&cfg.forge_agent),
        "server": ep.as_ref().map(|e| e.name.clone()),
        "url": ep.as_ref().map(|e| e.url.clone()),
        "claimer": claimer(),
        "max_concurrent": cfg.forge_agent.max_concurrent,
        "runs": load_runs().runs,
    })
}

/// The agent loop's state on this machine, as text.
pub(crate) fn print_agent_status(cfg: &Config) {
    match endpoint(cfg) {
        Some(e) => println!("agent      on — {} ({}) as {}", e.name, e.url, claimer()),
        None => println!("agent      off — run `workspan forge connect` to opt this machine in"),
    }
    let runs = load_runs();
    if runs.runs.is_empty() {
        println!("runs       none");
    }
    for r in &runs.runs {
        println!("run        {}  {}  {}", r.activity_id, r.target(), r.title);
    }
}

fn release(cfg: &Config, id: &str, json: bool) -> i32 {
    let Some(ep) = endpoint(cfg) else {
        fail_json(json, "forge_agent", "not_enabled", "forge-agent is not opted in");
    };
    let forge = Forge::open(cfg, ep);
    let mut runs = load_runs();
    if let Some(pos) = runs.runs.iter().position(|r| r.activity_id == id) {
        let run = runs.runs.remove(pos);
        let live = live_agents();
        let target = live_for(&live, &run).map_or_else(|| run.target(), |r| r.2.clone());
        kill(&target);
        save_runs(&runs);
    }
    match forge.call(
        "release_activity",
        json!({"id": id, "claimer": claimer(), "reason": "released by hand"}),
    ) {
        Ok(v) => {
            if json {
                println!("{}", Envelope::success("forge_agent", v).to_json());
            } else {
                println!("released {id}");
            }
            0
        }
        Err(e) => fail_json(json, "forge_agent", "release_failed", &e),
    }
}

/// Where Forge shows the MCP connection details (client id and secret).
const FORGE_KEY_PAGE: &str = "https://forge.wira360.com/settings?tab=family";

/// OAuth sign-in in the default browser. The client secret comes from an earlier sign-in, or is
/// asked for once (hidden) and kept in `forge-oauth.json`.
pub(crate) fn oauth_sign_in(cfg: &Config, timeout: std::time::Duration) -> Result<(), String> {
    use bn_core::forge_app::oauth;
    let path = oauth::path();
    let prior = oauth::load(&path);
    let client_id = prior
        .as_ref()
        .map_or(oauth::DEFAULT_CLIENT_ID.to_string(), |s| s.client_id.clone());
    let secret = match prior.map(|s| s.client_secret).filter(|s| !s.is_empty()) {
        Some(s) => s,
        None => {
            if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                return Err(format!(
                    "no Forge OAuth client secret yet: run `workspan forge login` in a terminal \
                     (the secret is under MCP connection at {FORGE_KEY_PAGE})"
                ));
            }
            eprint!(
                "Paste the Client secret from MCP connection at {FORGE_KEY_PAGE} (hidden), then Enter: "
            );
            let _ = std::io::stderr().flush();
            crate::mcp::read_hidden()
                .map(|s| bn_core::forge_app::normalize_pasted_key(&s))
                .filter(|s| !s.is_empty())
                .ok_or("no client secret was pasted")?
        }
    };
    eprintln!(
        "Sign in to Forge in your browser (waiting up to {} seconds)...",
        timeout.as_secs()
    );
    let open = |url: &str| {
        open_in_browser(url);
        eprintln!("If no browser opened, visit:\n  {url}");
    };
    oauth::sign_in(
        &path,
        &cfg.tasks_forge_url,
        &client_id,
        &secret,
        timeout,
        &open,
    )
    .map(|_| eprintln!("Signed in; saved to {}", path.display()))
    .map_err(|e| e.to_string())
}

/// Open `url` in the default browser. Best effort: the URL is printed either way.
fn open_in_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = Command::new(opener)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

const EXPERIMENTAL_HINT: &str =
    "experimental: set `[forge_agent] experimental = true` or BN_FORGE_EXPERIMENTAL=1";

/// `workspan forge connect`: find or mint a key, prove the connection, tick at once.
fn connect(cfg: &Config, paste: bool, automate: bool, mesh: bool, yes: bool, json: bool) -> i32 {
    if !fa::experimental(&cfg.forge_agent) {
        fail_json(json, "forge_agent", "experimental_off", EXPERIMENTAL_HINT);
    }
    if cfg.forge_agent.enabled == Some(false) {
        fail_json(json, "forge_agent", "disabled", "[forge_agent] enabled = false");
    }
    if endpoint(cfg).is_none() {
        // No credential yet. Default: OAuth sign-in in the default browser, as Forge's "MCP
        // connection" settings describe. `--paste` takes a `fam_` agent key; `--automate` mints
        // one through the playwright profile.
        if paste || automate {
            let exe = std::env::current_exe().unwrap_or_else(|_| "workspan".into());
            let mut login = Command::new(exe);
            login.args(["forge", "login"]);
            if paste {
                login.arg("--paste");
            } else {
                login.arg("--automate");
            }
            if !login.status().is_ok_and(|s| s.success()) {
                fail_json(json, "forge_agent", "login_failed", "workspan forge login did not finish");
            }
        } else if let Err(e) = oauth_sign_in(cfg, std::time::Duration::from_secs(300)) {
            fail_json(json, "forge_agent", "sign_in_failed", &e);
        }
    }
    let Some(ep) = endpoint(cfg) else {
        fail_json(
            json,
            "forge_agent",
            "no_agent_key",
            "no agent fam_ key found after login (Forge MCP entry or `workspan forge login`)",
        );
    };

    let started = std::time::Instant::now();
    let mcp = bn_core::forge_app::client::McpHttp::new(ep.url.clone(), ep.token.clone());
    let claimable = mcp
        .call_tool(
            "list_bn_tasks",
            json!({"includeCompletedSinceDays": 0, "claimable": true}),
        )
        .map(|v| fa::parse_task_list(&v).len());
    let ms = started.elapsed().as_millis();
    let claimable = match claimable {
        Ok(n) => n,
        Err(e) => fail_json(json, "forge_agent", "connect_failed", &format!("{}: {e}", ep.url)),
    };
    let provider = make_forge_default(cfg, yes, json);
    if json {
        let data = json!({
            "server": ep.name, "url": ep.url, "claimer": claimer(),
            "latency_ms": ms, "claimable": claimable, "provider": provider,
        });
        println!("{}", Envelope::success("forge_agent", data).to_json());
        let code = tick(cfg, false);
        return if mesh { connect_mesh(&ep, false).max(code) } else { code };
    }
    println!(
        "forge-agent: connected to {} ({}) as {} in {ms}ms — {claimable} claimable",
        ep.url,
        ep.name,
        claimer()
    );
    let code = tick(cfg, true);
    if mesh { connect_mesh(&ep, true).max(code) } else { code }
}

/// Make Forge the task provider in **this machine's** config.toml. Not the shared one: a machine
/// whose workspan cannot sign in to Forge yet would lose every `workspan task`, so each machine
/// switches when it connects. Asks on a terminal unless `yes`; never asks under `--json`.
/// Returns the provider in effect afterwards.
fn make_forge_default(cfg: &Config, yes: bool, json: bool) -> &'static str {
    use bn_core::task_store::TaskProviderKind;
    if cfg.tasks_provider == TaskProviderKind::ForgeApp {
        return "forge";
    }
    let path = bn_core::resolver::machine_config_path();
    if !yes {
        if json || !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            return "file";
        }
        print!(
            "Make Forge the task provider on this machine ({})?\n  \
             Tasks in tasks.txt stay there and stop showing in `workspan task`. [y/N] ",
            path.display()
        );
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().read_line(&mut answer);
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!("provider stays file; `workspan forge connect --yes` switches it later");
            return "file";
        }
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let Some(updated) = fa::with_forge_provider(&text) else {
        return "forge";
    };
    match std::fs::write(&path, updated) {
        Ok(()) => {
            if !json {
                println!("provider = \"forge\" set in {}", path.display());
            }
            "forge"
        }
        Err(e) => {
            eprintln!("forge connect: could not write {}: {e}", path.display());
            "file"
        }
    }
}

/// Connect every mesh machine: `forge login --paste` with the key on ssh stdin (never argv), then
/// `forge connect` there. 1 when any machine failed.
fn connect_mesh(ep: &Endpoint, verbose: bool) -> i32 {
    use crate::cmd::agent::mesh::{tunnel_hosts, REMOTE_PATH};
    if ep.name == "forge-oauth" {
        // An OAuth access token expires and is tied to this machine's sign-in; handing it (or the
        // refresh token) to other machines would share one session. Each machine signs in itself.
        eprintln!(
            "forge-agent: --mesh needs a fam_ agent key; with an OAuth sign-in, run \
             `workspan forge connect` on each machine"
        );
        return 1;
    }
    let hosts = tunnel_hosts();
    if hosts.is_empty() {
        eprintln!("forge-agent: no mesh machines (workspan machine join / workspan machine setup)");
        return 1;
    }
    let remote = format!(
        "{REMOTE_PATH} workspan forge login --paste >/dev/null && \
         BN_FORGE_EXPERIMENTAL=1 workspan forge connect"
    );
    let mut failed = 0;
    for host in &hosts {
        let child = Command::new("ssh")
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", host.as_str()])
            .arg(&remote)
            .stdin(Stdio::piped())
            .stdout(if verbose { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::piped())
            .spawn();
        let out = child.and_then(|mut c| {
            if let Some(mut stdin) = c.stdin.take() {
                writeln!(stdin, "{}", ep.token)?;
            }
            c.wait_with_output()
        });
        match out {
            // Quiet (`--json`) keeps stdout to the one envelope.
            Ok(o) if o.status.success() => {
                if verbose {
                    let line = String::from_utf8_lossy(&o.stdout);
                    println!("{host}: {}", line.lines().next().unwrap_or("connected"));
                }
            }
            Ok(o) => {
                failed += 1;
                let err = String::from_utf8_lossy(&o.stderr);
                eprintln!("{host}: failed — {}", err.lines().last().unwrap_or("ssh error"));
            }
            Err(e) => {
                failed += 1;
                eprintln!("{host}: failed — {e}");
            }
        }
    }
    if failed == 0 && verbose {
        println!(
            "mesh: {} machine(s) connected. For their own ticks to use experimental mode, set \
             `[forge_agent] experimental = true` in the shared config.toml.",
            hosts.len()
        );
    }
    i32::from(failed > 0)
}

/// `workspan forge watch`: tick in a loop until interrupted.
fn watch(cfg: &Config, every: u64) -> i32 {
    if !fa::experimental(&cfg.forge_agent) {
        eprintln!("workspan forge watch: {EXPERIMENTAL_HINT}");
        return 2;
    }
    let every = std::time::Duration::from_secs(every.max(10));
    loop {
        tick(cfg, true);
        std::thread::sleep(every);
    }
}

//! The **opt-in** orchestrator MCP server (`workspan-mcp --orchestrate`) — the cross-worktree surface the
//! "friend" drives. It is deliberately SEPARATE from the scoped [`crate::server::BnServer`]: that
//! server is locked to one worktree so an agent can't touch unrelated repos, and this one is its
//! escape hatch, registered only in the orchestrator's own environment.
//!
//! Every tool composes the real `workspan` CLI (resolved binary path, never a bare PATH guess) rather than
//! re-implementing dispatch/fleet/attention logic — so there is one source of truth (the CLI) and
//! bn-core stays tmux-free. The tools are thin: resolve `workspan`, run a subcommand with `--json`, hand
//! the envelope back.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerInfo};
use rmcp::{tool, tool_handler, tool_router, ErrorData, ServerHandler};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

pub struct BnOrchestratorServer;

impl Default for BnOrchestratorServer {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScopeArgs {
    /// Only this repo (default: the repo this server runs in, or every repo outside one). `all`
    /// for every repo, only when the user asked about work beyond this one.
    #[serde(default)]
    repo: Option<String>,
}

impl ScopeArgs {
    fn argv<'a>(&'a self, command: &[&'a str]) -> Vec<&'a str> {
        let mut argv = command.to_vec();
        if let Some(repo) = self.repo.as_deref().filter(|r| !r.is_empty()) {
            argv.extend(["--repo", repo]);
        }
        argv
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SpinUpArgs {
    /// Target repo by name (a bare repo under the bare root). Works from anywhere.
    repo: String,
    /// The goal / item to work on — becomes the new branch note's Goal and the agent's seed. May be
    /// free text, or an issue/PR URL (its title is resolved).
    goal: String,
    /// Branch to create (default: derived from the goal as `dispatch/<slug>`). For attention
    /// fanout, pass a unique branch (e.g. `dispatch/<slug>-<attn-id>`) so items can't collide.
    #[serde(default)]
    branch: Option<String>,
    /// Base branch to fork from (default: main).
    #[serde(default)]
    base: Option<String>,
    /// Agent to launch in the worktree window: `copilot` (default) or `claude`. Empty/absent →
    /// copilot. Pass a literal `none` to open a plain shell window with no agent.
    #[serde(default)]
    agent: Option<String>,
    /// Workflow skill to seed the agent with (see the workspan skill prompts): its rendered body becomes
    /// the agent's process, ending with a `workspan reflect "skill:<name> — …"` line. Defaults to
    /// `ship-solo`; pass `debug` for a repro-first bugfix.
    #[serde(default)]
    skill: Option<String>,
    /// Gate "done" on verification: the ship agent must run `workspan verify` (the repo's build/test/lint gate)
    /// and only report done once it passes. Default false.
    #[serde(default)]
    verify: bool,
    /// Trusted-repo autonomy: launch the agent without approval prompts so it runs clean instead of
    /// wedging on first-run trust/MCP prompts. Only for repos the user trusts. Default false.
    #[serde(default)]
    yolo: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateWorktreeArgs {
    /// Target repo by name, as `workspan_repos` / `workspan repos list` spells it.
    repo: String,
    /// Branch to check out. An existing local or remote branch is used as-is; otherwise a new
    /// branch is cut from `base`.
    branch: String,
    /// Base branch a NEW branch forks from (default: the repo's default branch).
    #[serde(default)]
    base: Option<String>,
    /// Cut a named worktree at `<repo>/<branch>` instead of leasing a warm pool slot. Slower (no
    /// cached deps) and never reclaimed automatically; use only when the pool is unavailable.
    #[serde(default)]
    cold: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkspaceRepo {
    /// Repo name, as `workspan_repos` / `workspan repos list` spells it.
    repo: String,
    /// Branch for this repo (default: the workspace's `branch`).
    #[serde(default)]
    branch: Option<String>,
    /// Mesh machine to lease it on (its ssh alias, as `workspan machine mesh` lists it), or `auto`
    /// to let the mesh choose one that has the repo. Default: this machine.
    #[serde(default)]
    host: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateWorkspaceArgs {
    /// Workspace name: one plain path component, e.g. `auth-rework`.
    name: String,
    /// The repos the work touches. The first is the primary: `task` is bound to it.
    repos: Vec<WorkspaceRepo>,
    /// Branch for repos given without one (default: the workspace name).
    #[serde(default)]
    branch: Option<String>,
    /// Base branch new branches fork from (default: each repo's default branch).
    #[serde(default)]
    base: Option<String>,
    /// Workspan task id that owns the work: claimed for the primary repo, closed when the
    /// workspace is done.
    #[serde(default)]
    task: Option<String>,
    /// Cut named worktrees instead of leasing pool slots. Only when the pool is unavailable.
    #[serde(default)]
    cold: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkspaceNameArgs {
    /// Workspace name, as create_workspace / list_workspaces gives it.
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FinishWorkspaceArgs {
    /// Workspace name.
    name: String,
    /// Release now even if some PRs are still open, discarding uncommitted changes. Only when
    /// the user asked to abandon the work.
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReturnWorktreeArgs {
    /// Absolute path of the pool slot, as create_worktree / create_workspace returned it.
    worktree: String,
    /// Return it even with uncommitted changes (which are discarded) or with a shell or dev server
    /// still in it. Never takes it from a live agent.
    #[serde(default)]
    force: bool,
    /// Schedule the return instead: the slot goes back within minutes of the last process leaving
    /// it. Use this for the worktree you are working in.
    #[serde(default)]
    when_idle: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FreshnessArgs {
    /// Only this repo (default: every cloned repo).
    #[serde(default)]
    repo: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WarmArgs {
    /// Repo whose pool to warm.
    repo: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CloneRepoArgs {
    /// Git URL: `https://…`, `ssh://…` or `git@host:owner/repo.git`. No other form is accepted.
    url: String,
    /// Repo name to clone as (default: the URL's basename without `.git`).
    #[serde(default)]
    name: Option<String>,
}

/// A value that becomes one path component or ref on a git command line: non-empty, not a flag,
/// and free of the characters that would let it mean something else.
fn plain_name(what: &str, value: &str) -> Result<(), ErrorData> {
    let bad = value.is_empty()
        || value.starts_with('-')
        || value.contains("..")
        || value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\');
    if bad {
        return Err(ErrorData::invalid_params(
            format!("{what} '{value}' is not a plain name"),
            None,
        ));
    }
    Ok(())
}

/// An ssh alias, the rule `agent launch --host` applies: never a flag, nothing but alias characters.
fn ssh_host(host: &str) -> Result<(), ErrorData> {
    let ok = !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !ok {
        return Err(ErrorData::invalid_params(
            format!("host '{host}' is not a mesh machine name"),
            None,
        ));
    }
    Ok(())
}

/// A workspace name becomes a file name: a plain name with no `/`.
fn workspace_name(name: &str) -> Result<(), ErrorData> {
    plain_name("name", name)?;
    if name.contains('/') {
        return Err(ErrorData::invalid_params("name must not contain '/'", None));
    }
    Ok(())
}

/// Only network transports a person would paste: `https://`, `ssh://`, or scp-style
/// `user@host:path`. Everything else is refused before git sees it — `ext::` runs an arbitrary
/// command, `file://` and bare paths read the local disk, and a leading `-` is an option.
fn check_clone_url(url: &str) -> Result<(), ErrorData> {
    let refuse = |why: &str| {
        Err(ErrorData::invalid_params(
            format!("clone_repo: {why}; pass an https://, ssh:// or git@host:owner/repo.git URL"),
            None,
        ))
    };
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return refuse("the URL is empty or contains whitespace");
    }
    if url.starts_with('-') {
        return refuse("the URL looks like an option");
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("ssh://") {
        return Ok(());
    }
    let scp = url.split_once(':').is_some_and(|(login, path)| {
        let host_ok = |h: &str| {
            !h.is_empty()
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
        };
        !path.is_empty()
            && !path.starts_with(':')
            && !path.starts_with('/')
            && login.split_once('@').is_some_and(|(user, host)| {
                !user.is_empty()
                    && user
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
                    && host_ok(host)
            })
    });
    if scp {
        Ok(())
    } else {
        refuse("that transport is not allowed")
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    /// The agent's tmux window, as `repo:branch` (the `target` from `list_agents`).
    target: String,
    /// The message to send.
    msg: String,
    /// Fire-and-forget for a LONG task (implement + PR): run the turn detached and return now; the
    /// agent reports back with `workspan agent done`. Use this for anything that will take minutes — a
    /// blocking send would time out. Default false (waits for the reply, good for quick questions).
    #[serde(default)]
    detach: bool,
}

#[tool_router]
impl BnOrchestratorServer {
    pub fn new() -> Self {
        Self
    }

    /// Run `workspan --json <args...>` and return the parsed JSON envelope. Errors carry the CLI's stderr.
    fn run_bn(&self, args: &[&str]) -> Result<Value, ErrorData> {
        self.run_bn_env(args, &[])
    }

    /// Like [`Self::run_bn`], but sets extra env on the child. `spin_up_work` uses it to declare
    /// `BN_WORKER_REPO=<target>` so the CLI's cross-repo-session guard treats a spin-up as the
    /// target repo's own session (this server runs from its own worktree, so it would otherwise
    /// look like a stray cross-repo hop and be blocked).
    fn run_bn_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Result<Value, ErrorData> {
        let out = bn_core::bn_subprocess::run_with_env(args, None, envs)
            .map_err(|e| ErrorData::internal_error(format!("failed to run {e}"), None))?;
        if !out.success {
            let stderr = out.stderr.trim();
            let stdout = out.stdout.trim();
            let detail = if stderr.is_empty() { stdout } else { stderr };
            return Err(ErrorData::internal_error(
                format!("workspan {}: {detail}", args.join(" ")),
                None,
            ));
        }
        // The `--json` envelope is the LAST line, but some subcommands (e.g. dispatch's tmux
        // window-open) print a human line to stdout first. Take the last JSON-parseable line so we
        // tolerate that leading noise instead of choking on it.
        out.json.ok_or_else(|| {
            ErrorData::internal_error(
                format!("workspan {} returned no JSON envelope", args.join(" ")),
                None,
            )
        })
    }

    #[tool(
        name = "list_attention",
        description = "The open attention list for this repo (`repo: all` for every repo), each item annotated with a triage class: \"review\" (a finished agent's completion — source `agent`; review/merge its result, don't re-dispatch), \"auto\" (fully routable to a worktree — has both repo and branch — safe to spin up unattended), or \"confirm\" (no repo/branch, or a judgment call — ask first). Use this to decide what to spin_up_work autonomously, what to surface, and which agents just finished."
    )]
    async fn listattention(
        &self,
        Parameters(a): Parameters<ScopeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // Two lanes since #242: `attn list` is the actionable open set (completions filtered
        // out); the finished-agent completions this tool classifies as "review" live in the
        // feed's review inbox. Read both so a done agent still surfaces here.
        let env = self.run_bn(&a.argv(&["attn", "list"]))?;
        let mut items = env
            .get("data")
            .and_then(|d| d.get("items"))
            .and_then(|i| i.as_array())
            .cloned()
            .unwrap_or_default();
        let feed = self.run_bn(&a.argv(&["feed"]))?;
        items.extend(
            feed.get("data")
                .and_then(|d| d.get("completed"))
                .and_then(|i| i.as_array())
                .cloned()
                .unwrap_or_default(),
        );
        let classify = |it: &Value| -> &'static str {
            let has = |k: &str| {
                it.get(k)
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty())
            };
            let source = it.get("source").and_then(|v| v.as_str()).unwrap_or("");
            let title = it.get("title").and_then(|v| v.as_str()).unwrap_or("");
            // A finished agent's completion push (source `agent`, "done: …") is NOT new work to
            // spin up — it's a result to review/merge. Classify it apart so the buddy never
            // re-dispatches a done item.
            if source == "agent" || title.starts_with("done:") {
                "review"
            } else if has("repo") && has("branch") {
                // Auto only when the item routes to a specific worktree — the unambiguous case
                // (e.g. an auto-review PR). Anything without repo+branch needs a human to place it.
                "auto"
            } else {
                "confirm"
            }
        };
        let annotated: Vec<Value> = items
            .iter()
            .map(|it| {
                let mut o = it.clone();
                if let Some(map) = o.as_object_mut() {
                    map.insert("triage".into(), json!(classify(it)));
                }
                o
            })
            .collect();
        let count = |cls: &str| {
            annotated
                .iter()
                .filter(|it| it.get("triage").and_then(|v| v.as_str()) == Some(cls))
                .count()
        };
        Ok(CallToolResult::structured(json!({
            "items": annotated,
            "auto": count("auto"),
            "confirm": count("confirm"),
            "review": count("review"),
        })))
    }

    #[tool(
        name = "list_agents",
        description = "The joined live agent fleet across all worktrees and both harnesses (Copilot + Claude): one row per repo:branch with its tmux state (working/waiting/done), health (active/idle/stuck), and whether a window exists. This is \"what are all my agents doing right now\"."
    )]
    async fn list_agents(
        &self,
        Parameters(_a): Parameters<EmptyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let env = self.run_bn(&["agent", "live"])?;
        Ok(CallToolResult::structured(
            env.get("data").cloned().unwrap_or(json!({})),
        ))
    }

    #[tool(
        name = "create_worktree",
        description = "Get a working directory for a branch in any cloned repo, with no agent, task or tmux window: leases a warm pool slot (deps already cached), checks the branch out there (cutting it from `base` if it is new), and returns `worktree` — the path to work in. Idempotent: asking again for the same branch returns the same directory with `created: false`, and a branch already checked out elsewhere returns that directory. The default branch returns the repo's main worktree. If the pool is full the call fails with what to do; pass `cold: true` only then. When finished, hand a pooled slot back with return_worktree. For work spanning several repos use create_workspace instead. Find repo names with workspan_repos or `workspan repos list`."
    )]
    async fn create_worktree(
        &self,
        Parameters(a): Parameters<CreateWorktreeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        plain_name("repo", &a.repo)?;
        plain_name("branch", &a.branch)?;
        let mut args: Vec<String> = vec![
            "wt".into(),
            "pool".into(),
            "get".into(),
            format!("--repo={}", a.repo),
        ];
        if let Some(b) = a.base.as_deref().filter(|s| !s.is_empty()) {
            plain_name("base", b)?;
            args.push(format!("--base={b}"));
        }
        if a.cold {
            args.push("--cold".into());
        }
        args.push("--".into());
        args.push(a.branch.clone());
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let env = self.run_bn_env(&argv, &[("BN_WORKER_REPO", &a.repo)])?;
        Ok(CallToolResult::structured(
            env.get("data").cloned().unwrap_or(env),
        ))
    }

    /// Run `workspan --json <args>` and hand back the envelope's data.
    fn data(&self, args: &[String]) -> Result<CallToolResult, ErrorData> {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let env = self.run_bn(&argv)?;
        Ok(CallToolResult::structured(
            env.get("data").cloned().unwrap_or(env),
        ))
    }

    #[tool(
        name = "create_workspace",
        description = "Start one piece of work that spans several repos: leases a worktree in every repo (warm pool slots, each on its branch — by default one branch named after the workspace), all or nothing, and returns `entries` with each repo's `worktree` path. Idempotent: calling again returns the same paths and adds any repo not yet in it. A repo may live on another mesh machine: give it `host` (an ssh alias from the mesh, or `auto`), and its worktree is leased there over ssh; its `worktree` path is on that machine. The workspace is done only when EVERY repo's PR is merged or closed; check with workspace_status, then call finish_workspace to return every slot (and close `task`, if given). Nothing finishes it for you."
    )]
    async fn create_workspace(
        &self,
        Parameters(a): Parameters<CreateWorkspaceArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        workspace_name(&a.name)?;
        if a.repos.is_empty() {
            return Err(ErrorData::invalid_params(
                "repos must name at least one repo",
                None,
            ));
        }
        let mut args: Vec<String> = vec!["wt".into(), "workspace".into(), "create".into()];
        for r in &a.repos {
            plain_name("repo", &r.repo)?;
            if r.repo.contains(':') {
                return Err(ErrorData::invalid_params("repo must not contain ':'", None));
            }
            let mut spec = r.repo.clone();
            if let Some(b) = r.branch.as_deref().filter(|s| !s.is_empty()) {
                plain_name("branch", b)?;
                if b.contains('@') {
                    return Err(ErrorData::invalid_params(
                        "branch must not contain '@'",
                        None,
                    ));
                }
                spec = format!("{spec}:{b}");
            }
            if let Some(h) = r.host.as_deref().filter(|s| !s.is_empty()) {
                ssh_host(h)?;
                spec = format!("{spec}@{h}");
            }
            args.push(format!("--repo={spec}"));
        }
        for (flag, value) in [("branch", &a.branch), ("base", &a.base), ("task", &a.task)] {
            if let Some(v) = value.as_deref().filter(|s| !s.is_empty()) {
                plain_name(flag, v)?;
                args.push(format!("--{flag}={v}"));
            }
        }
        if a.cold {
            args.push("--cold".into());
        }
        args.push("--".into());
        args.push(a.name.clone());
        self.data(&args)
    }

    #[tool(
        name = "workspace_status",
        description = "One workspace's repos: each worktree path, its host machine (with `reachable` for another machine), branch, PR state (MERGED/OPEN/CLOSED/NONE), uncommitted and unpushed-ahead counts, plus `done` (every PR merged or closed) and `pending` (the repos still open)."
    )]
    async fn workspace_status(
        &self,
        Parameters(a): Parameters<WorkspaceNameArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        workspace_name(&a.name)?;
        self.data(&[
            "wt".into(),
            "workspace".into(),
            "status".into(),
            "--".into(),
            a.name,
        ])
    }

    #[tool(
        name = "list_workspaces",
        description = "Every multi-repo workspace on this machine, with its repos, branches and worktree paths."
    )]
    async fn list_workspaces(
        &self,
        Parameters(_a): Parameters<EmptyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.data(&["wt".into(), "workspace".into(), "list".into()])
    }

    #[tool(
        name = "finish_workspace",
        description = "Release a workspace whose work is done: if every PR is merged or closed, returns every slot and closes its task; otherwise reports `pending` and changes nothing. A repo with uncommitted changes is kept (reported in `kept`). `force: true` releases regardless and discards uncommitted work — only when the user abandons the work."
    )]
    async fn finish_workspace(
        &self,
        Parameters(a): Parameters<FinishWorkspaceArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        workspace_name(&a.name)?;
        let mut args: Vec<String> = vec!["wt".into(), "workspace".into(), "finish".into()];
        if a.force {
            args.push("--force".into());
        }
        args.extend(["--".into(), a.name]);
        self.data(&args)
    }

    #[tool(
        name = "return_worktree",
        description = "Hand one pool slot back (from create_worktree, or a workspace repo you are dropping): resets it for the next tenant, keeping its cached deps. Nothing returns a slot for you: whoever did the work calls this when it is finished. For the worktree you are in, pass `when_idle: true` and it goes back once you have exited; asking create_worktree for the branch again withdraws that. Refuses a slot any live agent, shell or server is working in (in tmux or not), and one with uncommitted changes unless `force`. A workspace repo returned this way leaves its workspace."
    )]
    async fn return_worktree(
        &self,
        Parameters(a): Parameters<ReturnWorktreeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if !std::path::Path::new(&a.worktree).is_absolute() || a.worktree.contains("..") {
            return Err(ErrorData::invalid_params(
                "worktree must be the absolute slot path create_worktree returned",
                None,
            ));
        }
        let mut args: Vec<String> = vec!["wt".into(), "pool".into(), "return".into()];
        if a.force {
            args.push("--force".into());
        }
        if a.when_idle {
            args.push("--when-idle".into());
        }
        args.extend(["--".into(), a.worktree]);
        self.data(&args)
    }

    #[tool(
        name = "worktree_freshness",
        description = "When each repo's pool of worktrees was last warmed: `last_warmed` (the last warm that left every slot current), `commits_behind` main since, how much the repo is used (`last_leased`, `leases_14d`), how many slots are `ready`, and whether the next scheduled warm will refresh it (`due`, `reason`). Changes nothing. Warm a stale one with warm_worktrees."
    )]
    async fn worktree_freshness(
        &self,
        Parameters(a): Parameters<FreshnessArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut args: Vec<String> = vec!["wt".into(), "pool".into(), "freshness".into()];
        if let Some(repo) = a.repo.as_deref().filter(|s| !s.is_empty()) {
            plain_name("repo", repo)?;
            args.push(format!("--repo={repo}"));
        }
        self.data(&args)
    }

    #[tool(
        name = "warm_worktrees",
        description = "Bring a repo's free worktrees to the latest main and build them, so the next create_worktree starts ready. Starts in the background and returns at once; slots in use or holding uncommitted work are skipped. Follow it with worktree_freshness. Repos in regular use are warmed on a schedule already."
    )]
    async fn warm_worktrees(
        &self,
        Parameters(a): Parameters<WarmArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        plain_name("repo", &a.repo)?;
        self.data(&[
            "wt".into(),
            "pool".into(),
            "warm".into(),
            format!("--repo={}", a.repo),
        ])
    }

    #[tool(
        name = "clone_repo",
        description = "Clone a git repo onto this machine in workspan's bare + worktree layout, so it can pool worktrees. Returns the repo name, its git dir and the default branch's worktree. Idempotent: a repo that is already cloned is reported with `created: false`. Accepts only https://, ssh:// and git@host:owner/repo.git URLs. Large repos take minutes. Follow with create_worktree to get a branch to work in."
    )]
    async fn clone_repo(
        &self,
        Parameters(a): Parameters<CloneRepoArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        check_clone_url(&a.url)?;
        let mut args = vec!["wt", "clone", "--", a.url.as_str()];
        if let Some(name) = a.name.as_deref().filter(|s| !s.is_empty()) {
            plain_name("name", name)?;
            if name.contains('/') {
                return Err(ErrorData::invalid_params("name must not contain '/'", None));
            }
            args.push(name);
        }
        let env = self.run_bn(&args)?;
        Ok(CallToolResult::structured(
            env.get("data").cloned().unwrap_or(env),
        ))
    }

    #[tool(
        name = "spin_up_work",
        description = "Spin up isolated work on any repo from anywhere: create a worktree off the base branch, seed its branch note with the goal, open a window in the repo's tmux session, and launch an agent (copilot default; claude also). Each call is fully isolated — its own worktree, tmux window, and note. Re-calling the same branch is idempotent (won't clobber a live note)."
    )]
    async fn spin_up_work(
        &self,
        Parameters(a): Parameters<SpinUpArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // Build argv defensively against flag smuggling: option values use the attached `--k=v`
        // form (so a value starting with `-` is taken literally, never parsed as a flag), and the
        // free-text `goal` is placed after a `--` separator so it can never be read as an option —
        // even if the caller passes goal = "--no-tmux".
        let mut args: Vec<String> = vec!["dispatch".into(), format!("--repo={}", a.repo)];
        if let Some(b) = a.branch.as_deref().filter(|s| !s.is_empty()) {
            args.push(format!("--branch={b}"));
        }
        if let Some(b) = a.base.as_deref().filter(|s| !s.is_empty()) {
            args.push(format!("--base={b}"));
        }
        match a.agent.as_deref().map(str::trim) {
            Some("none") => { /* plain shell window: pass no --agent */ }
            Some(k) if !k.is_empty() => args.push(format!("--agent={k}")),
            _ => args.push("--agent=copilot".into()), // default
        }
        if let Some(s) = a.skill.as_deref().filter(|s| !s.is_empty()) {
            args.push(format!("--skill={s}"));
        }
        if a.verify {
            args.push("--verify".into());
        }
        if a.yolo {
            args.push("--yolo".into());
        }
        args.push("--".into());
        args.push(a.goal.clone());
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        // Declare the target as this dispatch's session so the CLI's cross-repo-session guard
        // treats it as sandbox's own session (spin_up_work is the sanctioned cross-repo path).
        let env = self.run_bn_env(&argv, &[("BN_WORKER_REPO", &a.repo)])?;
        Ok(CallToolResult::structured(
            env.get("data").cloned().unwrap_or(env),
        ))
    }

    #[tool(
        name = "send_to_agent",
        description = "Steer a running agent (repo:branch from list_agents) and get its reply — reliable, works even against a live session. Validated against the live fleet first. For a LONG task (implement + open a PR), set detach:true so it runs in the background and reports back via `workspan agent done` — a blocking send would time out. For a quick question, leave detach false to get the reply."
    )]
    async fn send_to_agent(
        &self,
        Parameters(a): Parameters<SendArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // Validate the target against the live fleet before sending (never send blind).
        let fleet = self.run_bn(&["agent", "live"])?;
        let live = fleet
            .get("data")
            .and_then(|d| d.get("agents"))
            .and_then(|a| a.as_array())
            .map(|agents| {
                agents.iter().any(|ag| {
                    ag.get("target").and_then(|t| t.as_str()) == Some(a.target.as_str())
                        && ag.get("has_window").and_then(|w| w.as_bool()) == Some(true)
                })
            })
            .unwrap_or(false);
        if !live {
            return Err(ErrorData::invalid_params(
                format!(
                    "no live agent window for target '{}' — check list_agents",
                    a.target
                ),
                None,
            ));
        }
        // `--` before the positionals so a target/msg starting with `-` can't smuggle a flag.
        let mut args: Vec<&str> = vec!["agent", "send"];
        if a.detach {
            args.push("--detach");
        }
        args.extend(["--", &a.target, &a.msg]);
        let env = self.run_bn(&args)?;
        Ok(CallToolResult::structured(
            env.get("data").cloned().unwrap_or(env),
        ))
    }

    #[tool(
        name = "plan_day",
        description = "The ranked action queue for this repo, or `repo: all` for every repo (workspan next): failing crons, attention items, PRs awaiting your review, your stale PRs, today's goals, and blockers — most-pressing first. The \"what's up / what to do next today\" read the buddy leads with."
    )]
    async fn plan_day(
        &self,
        Parameters(a): Parameters<ScopeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let env = self.run_bn(&a.argv(&["next"]))?;
        Ok(CallToolResult::structured(
            env.get("data").cloned().unwrap_or(json!({})),
        ))
    }
}

#[tool_handler]
impl ServerHandler for BnOrchestratorServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "bn-orchestrator",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Workspan orchestrator — the opt-in CROSS-WORKTREE surface (separate from the scoped \
                 per-worktree workspan server). Manage the whole desk from anywhere: plan_day for the \
                 ranked next-action queue; list_attention for the attention list (each item tagged \
                 auto vs confirm — spin up the auto ones unattended, ask about the confirm ones); \
                 spin_up_work to create an isolated worktree+tmux window+seeded agent on any repo; \
                 create_worktree for just a working directory on a branch (no agent, no task), \
                 return_worktree to hand one back, and clone_repo to bring a new repo onto the machine; \
                 create_workspace for work spanning several repos, on this or other mesh machines \
                 (a worktree in each, released \
                 together with finish_workspace), with workspace_status and list_workspaces; \
                 worktree_freshness for when each repo's worktrees were last warmed and \
                 warm_worktrees to warm them now; \
                 list_agents for the live fleet (both harnesses) and send_to_agent to steer one. \
                 Every spun-up agent is fully isolated and keeps its own workspan note."
                    .to_string(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_urls_are_limited_to_network_transports() {
        for ok in [
            "https://github.com/o/r.git",
            "HTTPS://dev.azure.com/org/p/_git/r",
            "ssh://git@github.com/o/r.git",
            "git@github.com:o/r.git",
        ] {
            assert!(check_clone_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "--upload-pack=touch /tmp/x",
            "-u",
            "ext::sh -c 'id'",
            "ext::sh",
            "file:///etc",
            "/tmp/local/repo",
            "../repo",
            "http://plain.example/r.git",
            "git://host.example/r.git",
            "fd::3",
            "git@host:/abs/path",
            "-oProxyCommand=x@host:r",
            "https://ok.example/r.git --upload-pack=x",
        ] {
            assert!(check_clone_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_that_could_be_flags_or_paths_are_refused() {
        for ok in ["workspan", "BigMono", "feat/x", "dispatch/a-b_c.1"] {
            assert!(plain_name("branch", ok).is_ok(), "{ok}");
        }
        for bad in ["", "-b", "--cold", "a b", "../up", "a\\b", "x\ny"] {
            assert!(plain_name("branch", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn worktree_and_clone_args_reject_unknown_fields() {
        let args = json!({"repo": "r", "branch": "b"});
        let parsed = serde_json::from_value::<CreateWorktreeArgs>(args).unwrap();
        assert!(!parsed.cold && parsed.base.is_none());
        let args = json!({"repo": "r", "branch": "b", "agent": "claude"});
        assert!(serde_json::from_value::<CreateWorktreeArgs>(args).is_err());
        let args = json!({"url": "https://x/r.git", "depth": 1});
        assert!(serde_json::from_value::<CloneRepoArgs>(args).is_err());
    }

    #[test]
    fn spin_up_work_rejects_the_removed_scout_option() {
        let args = json!({"repo": "repo", "goal": "work", "scout": true});
        assert!(serde_json::from_value::<SpinUpArgs>(args).is_err());
        let args = json!({"repo": "repo", "goal": "work", "skill": "debug", "verify": true});
        let parsed = serde_json::from_value::<SpinUpArgs>(args).unwrap();
        assert_eq!(parsed.skill.as_deref(), Some("debug"));
        assert!(parsed.verify);
    }

    #[test]
    fn workspace_args_reject_unknown_fields_and_path_names() {
        let args = json!({"name": "w", "repos": [{"repo": "a"}, {"repo": "b", "branch": "x"}]});
        let parsed = serde_json::from_value::<CreateWorkspaceArgs>(args).unwrap();
        assert_eq!(parsed.repos[1].branch.as_deref(), Some("x"));
        let args = json!({"name": "w", "repos": [{"repo": "a", "path": "/x"}]});
        assert!(serde_json::from_value::<CreateWorkspaceArgs>(args).is_err());
        let args = json!({"worktree": "/p", "repo": "a"});
        assert!(serde_json::from_value::<ReturnWorktreeArgs>(args).is_err());
        for bad in ["a/b", "-x", "..", ""] {
            assert!(workspace_name(bad).is_err(), "{bad:?}");
        }
        assert!(workspace_name("auth-rework").is_ok());
    }

    #[test]
    fn a_workspace_host_is_a_plain_alias() {
        let args = json!({"name": "w", "repos": [{"repo": "a", "host": "edd"}]});
        let parsed = serde_json::from_value::<CreateWorkspaceArgs>(args).unwrap();
        assert_eq!(parsed.repos[0].host.as_deref(), Some("edd"));
        for ok in ["edd", "auto", "vivs-macbook-pro"] {
            assert!(ssh_host(ok).is_ok(), "{ok}");
        }
        for bad in ["-oProxyCommand=x", "a b", "u@h", "x;y", "a/b"] {
            assert!(ssh_host(bad).is_err(), "{bad:?}");
        }
    }
}

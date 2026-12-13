//! `workspan forge`: the Forge app (forge.wira360.com) as bn's task store, plus the local per-agent
//! worker bridge (list/claim/dispatch/tick) that runs claimed tasks through `workspan dispatch`.
//!
//! Named `forge_app` in code because `bn_core::forge` is the unrelated git-host abstraction. Both
//! halves share the one `workspan forge` word: [`ForgeAppCmd::Login`]/[`ForgeAppCmd::Status`]/
//! [`ForgeAppCmd::Sweep`] administer the family-wide app, and the rest drive one local agent
//! profile's claims — see [`crate::cmd::forge`] for the worker logic itself.
use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum ForgeAppCmd {
    /// Sign in to Forge MCP with OAuth in your default browser. Client credentials are requested
    /// with hidden input and saved with refreshable tokens in `<config_dir>/forge-oauth.json`.
    /// Does not change the task provider or start the agent loop.
    Login {
        /// Read a legacy family key from stdin instead of using OAuth.
        #[arg(long, conflicts_with = "automate")]
        paste: bool,
        /// Use legacy GraphQL agent-key automation; unsupported by OAuth-only Forge servers.
        #[arg(long)]
        automate: bool,
        /// The Forge web app to open with --automate.
        #[arg(long, default_value = "https://forge.wira360.com")]
        web_url: String,
        /// GraphQL API origin for --automate; defaults to `[tasks] forge_url` without `/mcp`.
        #[arg(long)]
        api_url: Option<String>,
        /// Family name for --automate. OAuth asks you to select a family in the browser.
        #[arg(long)]
        family: Option<String>,
        /// Agent member name for --automate, used when the family has none yet.
        #[arg(long, default_value = "Agents")]
        agent_name: String,
        /// `playwright-cli --browser` channel for --automate: chrome or msedge.
        #[arg(long, default_value = "chrome")]
        browser: String,
        /// Seconds to wait for you to finish signing in.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// Create the agent member without asking when using --automate.
        #[arg(long)]
        yes: bool,
    },
    /// Where the key comes from (never the key), whether the MCP session opens, the projects goals
    /// with their repositories, how many agent tasks are open and claimed, and the agent loop's
    /// state on this machine (endpoint, claimer, held runs).
    Status,
    /// Reconcile local todos with Forge, retaining completed history. Forge wins conflicts.
    /// Local commands stay offline; provider = "forge-sync" also syncs every five minutes.
    Sync {
        /// Goal for new todos without goal: metadata; defaults to [tasks] forge_goal.
        #[arg(long)]
        goal: Option<String>,
    },
    /// Give every cloned repo owned by `[tasks] forge_project_owners` a Forge project goal (named
    /// after the repo, tagged Projects, repository set, under the top-level Projects goal). A repo
    /// whose goal already exists is left alone.
    Projects {
        /// List the goals that would be created, and create nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Experimental: connect this machine in one step. Uses a saved sign-in, Forge key or MCP
    /// entry; with none, signs in with OAuth in your default browser (as Forge's MCP connection
    /// settings describe), asking once for the client secret shown there. Then it checks the
    /// connection and runs a tick straight away. `--mesh` connects every mesh machine too.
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
    /// Run one agent-loop tick now: reconcile held runs, then claim and dispatch at most one task.
    RunOnce,
    /// Give a task back to Forge without finishing it, and kill its local agent if one is running.
    Release {
        /// The Forge activity id.
        id: String,
    },
    /// Run the Forge agent loop once: claim open tasks assigned to the agent member whose
    /// repository is cloned and allowed here, start each claim with `workspan dispatch --task`, then
    /// complete tasks whose PR has merged. Nothing runs it automatically; run it by hand or from
    /// your own cron. Each step does its work at most once a minute.
    Sweep {
        /// The most unfinished claims this machine holds at once (claimed, no PR yet).
        #[arg(long, default_value_t = 1)]
        max: usize,
    },
    /// Why this machine would or would not claim one Forge task, check by check (the sweep's own
    /// filters), plus the completion checks once it has a PR. Exits 1 when any check fails.
    Doctor {
        /// The Forge activity id.
        id: String,
        /// The same --max the sweep runs with.
        #[arg(long, default_value_t = 1)]
        max: usize,
    },
    /// List claimable Forge workspan tasks for a local agent profile.
    ///
    /// Reads `~/.config/wira360/agents/<agent>.json`, validates the OAuth-only MCP profile, then
    /// calls Forge MCP `list_bn_tasks` with `claimable=true`. This is read-only: it never claims,
    /// writes notes, or dispatches work.
    List {
        /// Local Forge agent profile name.
        agent: String,
        /// Show one task id from the claimable set.
        #[arg(long)]
        task: Option<String>,
        /// Maximum rows to print.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Claim exactly one Forge workspan task for the profile's claimer.
    Claim {
        /// Local Forge agent profile name.
        agent: String,
        /// Forge activity/task id to claim. Required so workspan never guesses among multiple tasks.
        #[arg(long)]
        task: String,
        /// Forge claim lease length in seconds.
        #[arg(long, default_value_t = 900)]
        lease_seconds: u64,
    },
    /// Claim one Forge workspan task, then dispatch it through existing `workspan dispatch`.
    Dispatch {
        /// Local Forge agent profile name.
        agent: String,
        /// Forge activity/task id to claim before dispatch.
        #[arg(long)]
        task: String,
        /// Target workspan repo. Defaults to the current worktree repo when omitted.
        #[arg(long)]
        repo: Option<String>,
        /// Harness passed to `workspan dispatch --agent`.
        #[arg(long = "agent", default_value = "copilot")]
        agent_harness: String,
        /// Base branch passed to `workspan dispatch --base`.
        #[arg(long)]
        base: Option<String>,
        /// Workflow skill passed to `workspan dispatch --skill`.
        #[arg(long, default_value = "forge-task")]
        skill: String,
        /// Readable task name for the local workspan agent.
        #[arg(long)]
        name: Option<String>,
        /// Gate the dispatched agent on `workspan verify`.
        #[arg(long)]
        verify: bool,
        /// Forge claim lease length in seconds.
        #[arg(long, default_value_t = 900)]
        lease_seconds: u64,
    },
    /// Poll Forge once: reap abandoned claims, then dispatch newly assigned work.
    ///
    /// The unattended half of `workspan forge`. Every in-flight task this agent still holds is checked
    /// against the live fleet: a claim whose worker is gone is released back to Forge rather than
    /// held forever, and a claim whose worker is alive gets its lease extended. Remaining capacity
    /// is then filled from the claimable queue. Designed to run from cron every ~10 minutes.
    Tick {
        /// Local Forge agent profile name.
        agent: String,
        /// Target workspan repo. Defaults to the current worktree repo when omitted.
        #[arg(long)]
        repo: Option<String>,
        /// Harness passed to `workspan dispatch --agent`.
        #[arg(long = "agent", default_value = "copilot")]
        agent_harness: String,
        /// Base branch passed to `workspan dispatch --base`.
        #[arg(long)]
        base: Option<String>,
        /// Workflow skill passed to `workspan dispatch --skill`.
        #[arg(long, default_value = "forge-task")]
        skill: String,
        /// Maximum tasks this agent may have in flight at once.
        #[arg(long, default_value_t = 2)]
        max_active: usize,
        /// Report what the tick would do without claiming, dispatching, or releasing anything.
        #[arg(long)]
        dry_run: bool,
        /// Forge claim lease length in seconds.
        #[arg(long, default_value_t = 900)]
        lease_seconds: u64,
    },
}

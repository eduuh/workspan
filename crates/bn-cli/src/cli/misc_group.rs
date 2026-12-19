use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum CmdMisc {
    /// Exercise a receipt-backed legacy upgrade and rollback in a disposable copy only.
    #[cfg(unix)]
    RehearseRelease {
        /// Directory containing the new release archives.
        directory: std::path::PathBuf,
        /// Isolated legacy user home, including its original binary and config paths.
        #[arg(long)]
        legacy_home: std::path::PathBuf,
        /// Completed legacy installer run directory.
        #[arg(long)]
        receipt: std::path::PathBuf,
        /// Existing scratch directory outside all three inputs.
        #[arg(long)]
        scratch: std::path::PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        revision: String,
    },
    /// Preview an offline installation or upgrade in a dedicated Workspan home. Never imports an unmanaged home.
    #[cfg(unix)]
    InstallRelease {
        directory: std::path::PathBuf,
        /// A new directory, or a home created by this command.
        #[arg(long)]
        root: std::path::PathBuf,
        /// Independently obtained digest of this platform's checksum file.
        #[arg(long)]
        manifest_sha256: String,
        /// Full source commit expected from both binaries.
        #[arg(long)]
        revision: String,
        /// Also install tmux-git, native bindings and the matching configuration catalog.
        #[arg(long)]
        full: bool,
        /// Activate the release. Without this flag the destination is unchanged.
        #[arg(long)]
        apply: bool,
    },
    /// Restore the previous verified release without replacing user settings.
    #[cfg(unix)]
    RollbackRelease {
        #[arg(long)]
        root: std::path::PathBuf,
        /// Manifest digest of the active release to undo.
        #[arg(long)]
        manifest_sha256: String,
        /// Activate the previous release. Defaults to preview.
        #[arg(long)]
        apply: bool,
    },
    /// Check downloaded release archives offline. Optionally stage the core binaries for bridge testing.
    VerifyRelease {
        directory: std::path::PathBuf,
        /// Expected SHA-256 of the platform's checksum manifest, obtained independently.
        #[arg(long)]
        manifest_sha256: String,
        /// Publish only into a new directory; never overwrite an existing installation.
        #[arg(long, requires = "revision")]
        stage: Option<std::path::PathBuf>,
        /// Independently expected full source commit of the staged binary.
        #[arg(long, requires = "stage")]
        revision: Option<String>,
    },
    /// Print a shell completion script: workspan completion <bash|zsh|fish|elvish|powershell>.
    /// Source it from your shell rc, e.g. `source <(workspan completion zsh)`.
    Completion {
        /// Shell to generate completions for.
        shell: Shell,
    },
    /// Print the shell wrappers that make agent placement enforceable: inside a git repo, `claude`
    /// and `copilot` route through `workspan agent launch`, which keeps the main worktree agent-free
    /// (asking what the work is and dispatching into a warm pool slot instead) and refuses a second
    /// agent in a worktree that already has one. Outside a repo they refuse to start, so every
    /// session — including planning — is backed by a repository branch. `agency claude` /
    /// `agency copilot` remain explicit aliases. Source from your shell rc, e.g.
    /// `source <(workspan shell-init zsh)` (bash|zsh).
    ShellInit {
        /// Shell to emit wrappers for (bash or zsh).
        shell: Shell,
    },

    /// Run a .json build recipe or a user .sh script, resolved branch → project → repo → global.
    /// A user script wins within its tier. Use --repo and --branch outside a checkout.
    Build {
        /// Emit a machine-readable JSON envelope instead of human text.
        #[arg(long)]
        json: bool,
        /// Job name (default `build`).
        name: Option<String>,
        /// Resolve the job for this repo instead of the current dir (with `--branch`).
        #[arg(long)]
        repo: Option<String>,
        /// Target branch (with `--repo`).
        #[arg(long)]
        branch: Option<String>,
        /// Extra arguments for the selected job.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    /// Unified token usage + **$ cost** across all agent work (#381), categorized by work-class
    /// (Orchestration / Coding / Scheduled / …). Two clearly-labeled units: **AIC** (the real
    /// Copilot bill) and **$ (API-equiv)** (a cache-aware price-table benchmark). Defaults to a
    /// unified month-to-date report: `workspan cost [--by category|repo|model|harness|machine|day]
    /// [--window <days>] [--live] [--json]`.
    Cost {
        /// Breakdown dimension: category, repo, model, harness, machine, day (omitted = unified).
        #[arg(long)]
        by: Option<String>,
        /// Trailing window in days (default: current month-to-date).
        #[arg(long, value_name = "DAYS")]
        window: Option<i64>,
        /// Show in-flight usage of currently-running agents instead of recorded history.
        #[arg(long)]
        live: bool,
    },
    /// Auto-file a workspan issue on an identified problem (#345 proposal 4): the orchestrator or an
    /// agent captures a bug / friction / blocker as a labeled, **deduped** GitHub issue instead of
    /// relying on a human to file it. `workspan issue file "<title>"` checks the repo's OPEN issues first
    /// and reports the existing one when a title already matches — so re-running is idempotent.
    Issue {
        #[command(subcommand)]
        action: IssueCmd,
    },
    /// Working links: PRs, work items, documentation and dashboards.
    /// Bare `workspan links` opens the fzf picker (this repo's links first, then most used); `workspan links
    /// <query>` opens the one match. `add` requires a category; `group` opens a category-scoped
    /// multi-select picker; `copy` puts selections on the clipboard as Teams-ready hyperlinks.
    /// `check` reports dead and merged links, and `prune` deletes expired ones. Agents save relevant
    /// URLs through MCP. Stored cross-machine as `<work_root>/links.md`, synced with your notes.
    #[command(args_conflicts_with_subcommands = true)]
    Links(LinksArgs),
    /// Reusable **reference** docs, in two scopes. Without `--repo` (#623): per-topic coding
    /// standards / preferences that shape how agents write code and how reviews check diffs — the
    /// sibling of `skills` (reusable *workflow* docs) for reusable *standards*, stored
    /// cross-machine as `<work_root>/references/<name>.md`. With `--repo`: this repo's
    /// **reference notes** — what past sessions discovered about it (how it builds, where the
    /// seams are, which failures mislead), stored beside its branch notes as
    /// `<notes>/<machine>/<repo>/reference/<name>.md` and outliving any one branch.
    ///
    /// Bare `workspan ref` lists (name + one-line summary); `workspan ref <name>` prints one (fuzzy/prefix
    /// match); `workspan ref edit <name>` opens it in $EDITOR (creating from a template if missing);
    /// `workspan ref add <name>` scaffolds a new one; `workspan ref append <name> <text>` records one fact.
    /// Repo notes may nest (`architecture/runtime-concepts`) and keep an `images/` sibling.
    #[command(args_conflicts_with_subcommands = true)]
    Ref {
        #[command(subcommand)]
        action: Option<RefCmd>,
        /// Reference name to print (fuzzy/prefix match). Omit to list all references.
        name: Option<String>,
        #[command(flatten)]
        scope: RefScopeArg,
    },
    /// Fresh-context CRITIC stage (#649): dispatch a leak-proof critic over a PR's diff, then
    /// drive the execute↔critique loop. `workspan critic dispatch --branch <b> --pr <url>` cuts a
    /// **fresh worktree off the PR head** with plan-free execution context and launches a `--fresh` critic
    /// lane seeded with ONLY the diff + done-when criteria (never the approved plan) — so the
    /// critic starts with zero prior turns and can't rationalize the code. The critic reports via
    /// `workspan critic verdict --pass` / `--fail --findings-file <p>`: PASS advances to shippable; FAIL
    /// raises a `task_type=critique` item and re-enters execution, bounded by `--max-iterations`
    /// (default 3), then escalates to a `task_type=planning` human-steer item on exhaustion.
    Critic {
        #[command(subcommand)]
        action: CriticCmd,
    },
    /// A durable, worker-local record of dispatch attempts, queryable over SSH (#719, epic #707
    /// M1). `workspan worker status [--json]` reports this node's capabilities/labels, a capacity
    /// snapshot (RAM/swap/load/disk), its READY/PRESSURE admission verdict, and the SQLite attempt
    /// registry (4-state QUEUED→RUNNING→SUCCEEDED|FAILED; LOST derived at reconcile). `workspan worker
    /// finish <request_id>` closes a running attempt — the tail of the fire-and-forget spawn line.
    Worker {
        #[command(subcommand)]
        action: WorkerCmd,
    },
    /// Agent hooks (guard-git, …) behind the config/workflow/bin shims. Reads the payload on stdin.
    Hook {
        #[command(subcommand)]
        action: HookCmd,
    },
    /// Work Forge activities assigned to an agent member. On automatically when ~/.claude.json has
    /// a Forge MCP server with an agent `fam_` key (`[forge_agent] enabled = false` turns it off);
    /// the `forge-agent` job runs a tick every five minutes: heartbeat or report held runs, then
    /// claim and dispatch at most one task. Superseded by `workspan forge
    /// status|connect|watch|run-once|release`; kept as a hidden alias.
    #[command(hide = true)]
    ForgeAgent {
        #[command(subcommand)]
        action: crate::cmd::forge_agent::ForgeAgentCmd,
    },
    /// A task's place in the pipeline. **Bare** `workspan pipeline` infers it read-only from task and execution state,
    /// plan reviews, attention, verify/PR markers, and live agents (#657); `--all` lists the
    /// fleet, `--repo`/`--branch` targets another worktree. **Subcommands** drive the explicit
    /// per-worktree stage machine (PIPE-A, EPIC #746) through the observable stages
    /// (`pickup → investigate → plan → consensus → execute → validate → critique → ship → learn`):
    /// `set`/`advance` record it, `status` shows the recorded stage + history, `board` lists every
    /// worktree's stage, `badge` renders the compact tmux status glyph.
    Pipeline {
        /// Target a repository together with --branch instead of the current worktree.
        #[arg(long, requires = "branch", conflicts_with = "all")]
        repo: Option<String>,
        /// Target a branch together with --repo instead of the current worktree.
        #[arg(long, requires = "repo", conflicts_with = "all")]
        branch: Option<String>,
        /// List every active local task instead of showing one detailed tracker.
        #[arg(long)]
        all: bool,
        #[command(subcommand)]
        action: Option<PipelineCmd>,
    },
    /// Long-lived coordination-only agents. Controllers capture and route requests, dispatch
    /// workers, and own follow-through; they never implement code themselves.
    Control {
        #[command(subcommand)]
        action: ControlCmd,
    },
    /// Print the running binary's crate version and compile-time build provenance.
    Version,
    /// Your repo fleet as one addressable thing: the inventory of every bare clone, and a
    /// parallel fan-out that runs one command in all of them and reports each repo's own exit
    /// code. Task views already span repos through the configured provider; this is the git side.
    #[command(args_conflicts_with_subcommands = true)]
    Repos {
        #[command(subcommand)]
        action: Option<ReposCmd>,
    },
    /// The blog as your repos' documentation: which posts document which repo, which have
    /// drifted from the code, and the README block that links them.
    #[command(args_conflicts_with_subcommands = true)]
    Blog {
        #[command(subcommand)]
        action: Option<BlogCmd>,
    },
    /// The `--json` contract: the envelope's fields, its version, and what each script-facing
    /// command puts in `data`. `workspan schema <command>` prints one command's shape.
    Schema {
        /// A command tag from `workspan schema` (e.g. `repos`, `wt-list`).
        command: Option<String>,
    },
    /// React to the event log with your own commands: `workspan on add pr_merged -- <cmd>`. Bare
    /// `workspan on` lists the rules; `workspan on tick` is the pass the `reactor` cron runs.
    #[command(args_conflicts_with_subcommands = true)]
    On {
        #[command(subcommand)]
        action: Option<OnCmd>,
    },
}

//! `workspan machine` — the hosts this notes tree holds state for, and repairing a split between two.
//!
//! Machine-scoped state (the event log, metrics, dojo decks) lives under
//! `<personal_root>/<machine>/`. That name is pinned now, but a host whose identity drifted before
//! the pin left two directories behind, each with a partial history.
use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum MachineCmd {
    /// Run a repository's start job on a peer and forward only its declared loopback ports.
    App {
        #[command(subcommand)]
        action: AppCmd,
    },
    /// Ask each managed machine once for version, pool, last build and active windows.
    Fleet {
        /// Repository to check, or BN_FLEET_REPO.
        repo: Option<String>,
    },
    /// Preview a verified upgrade of a receipt-managed peer using archives already on that peer.
    Upgrade {
        host: String,
        /// Absolute release directory on the peer.
        directory: std::path::PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        revision: String,
        /// Activate the verified release on this host only. Defaults to preview.
        #[arg(long)]
        apply: bool,
    },
    /// Choose an existing managed view, or a named workspace's remote window.
    Resume(ResumeArgs),
    #[command(hide = true)]
    HandoffV1,
    /// Private loopback SSH forwards. List known services without connecting or scanning.
    Ports {
        #[command(subcommand)]
        action: Option<PortsCmd>,
    },
    /// Every host this notes tree holds state for, newest activity first — the answer to "did
    /// this laptop write history under more than one name?": workspan machine list.
    List,
    /// Fold another host's append-only history into this machine's: workspan machine merge <from>.
    ///
    /// Merges only the JSONL histories (event log, metrics, dojo decks), interleaved by timestamp
    /// and deduped against what is already here. Live stores and point-in-time snapshots are
    /// left alone — there is no correct way to combine two of those — and the source directory is
    /// never modified or deleted.
    Merge {
        /// The machine name to merge *from* (as shown by `workspan machine list`).
        from: String,
        /// Print what would change and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Put a machine on the mesh over plain ssh, both ways: workspan machine join <name> <user@host[:port]>.
    ///
    /// Writes a `workspan mesh` block into ~/.ssh/config, trusts the machine's key here, and holds a
    /// reverse forward open (tmux window workspan-tunnels:mesh-<name>) so it can ssh back even when this
    /// machine is behind NAT. Two-way joins need a compatible Workspan on the peer so
    /// `workspan agent msg` can reach agents on either side.
    Join {
        /// The name to reach it by (`ssh <name>`), letters, digits and dashes.
        name: String,
        /// Where it is: user@host[:port]. This machine's key must already log in there.
        target: String,
        /// This machine is reachable directly at user@host[:port]; no reverse forward.
        #[arg(long, conflicts_with = "no_back")]
        back: Option<String>,
        /// One way only: the machine never reaches back here.
        #[arg(long)]
        no_back: bool,
        /// Validate and preview the join without SSH or changes.
        #[arg(long)]
        dry_run: bool,
    },
    /// Take a machine off the mesh: its ssh block here, its key, the reverse forward, and this
    /// machine's block there.
    Leave {
        /// The name it joined under.
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// Prepare SSH over authenticated Dev Tunnels for this machine.
    Setup {
        /// Show settings and missing prerequisites without connecting or changing files.
        #[arg(long)]
        dry_run: bool,
        /// Check prerequisites, login and scheduling without changing settings or starting services.
        #[arg(long, conflicts_with = "dry_run")]
        check: bool,
        /// Ask before installing prerequisites or signing in. Never used by the watchdog.
        #[arg(long, conflicts_with = "check")]
        interactive: bool,
        /// Only connect to other hosts; persist the hosting opt-out on this machine.
        #[arg(long, conflicts_with = "host")]
        connect_only: bool,
        /// Explicitly re-enable hosting after a connect-only setup.
        #[arg(long)]
        host: bool,
        /// A second SSH alias (1–20 letters, digits or dashes); empty clears it.
        #[arg(long)]
        nick: Option<String>,
    },
    /// Make this machine a scheduled pool build machine for one repo: machine config, linger,
    /// timers, the WSL keeper, tunnel hosting and a shallow clone. Rerun to check it.
    BuildSetup {
        /// The repository the pool builds here.
        repo: String,
        /// Where to clone it from when it is not cloned yet.
        #[arg(long)]
        url: Option<String>,
        #[arg(long, default_value = "main")]
        branch: String,
        /// Also list the repo in the shared [work] work_repos.
        #[arg(long)]
        work: bool,
        #[arg(long, default_value = "1")]
        depth: String,
        #[arg(long, default_value = "blob:none")]
        filter: String,
        /// Show what would change without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Check the mesh, restore owned transport windows and maintain cached status.
    Maintain {
        /// One reconciliation pass without starting the tmux watchdog.
        #[arg(long)]
        once: bool,
        /// Preview enrolled transports without contacting peers or changing files.
        #[arg(long)]
        dry_run: bool,
    },
    /// Keep WSL running via an explicitly registered Windows scheduled task.
    Wsl {
        #[command(subcommand)]
        action: Option<WslCmd>,
    },
    #[command(hide = true)]
    MeshV1,
    #[command(hide = true)]
    MeshWorker { task: String },
    /// Every mesh node joined from here: whether ssh works each way, its workspan, its live agents.
    Mesh,
    /// Your Tailscale devices as mesh machines: workspan machine tailnet [--sync].
    ///
    /// Mesh machines are your own untagged linux and macOS devices on the tailnet. `--sync` writes
    /// a managed tailnet block per machine into ~/.ssh/config (reached by MagicDNS name over Tailscale
    /// SSH, trust pinned to the host keys in the netmap) and checks `workspan --version` on each.
    /// The tunnel watchdog runs it every pass.
    Tailnet {
        /// Write ssh config and check each machine (otherwise show the last sync).
        #[arg(long)]
        sync: bool,
    },
    /// Send files to one of your Tailscale devices with Taildrop: workspan machine send <file>... <device>.
    ///
    /// The device is a mesh machine's name or any device's tailnet name (a phone too). It lands in
    /// that device's Taildrop inbox; on linux, `tailscale file get <dir>` there collects it.
    ///
    /// For one workspace file: send --workspace NAME [--host HOST] SOURCE DESTINATION.
    /// The workspace path is relative to its checkout; both parent directories must exist.
    Send(SendArgs),
}

#[derive(Subcommand, Debug)]
pub(crate) enum WslCmd {
    /// Inspect both registrations and the local keeper. This is the default.
    Status,
    /// Start this distro at Windows sign-in and recheck it every five minutes.
    Install {
        /// Preview without contacting Windows or creating files.
        #[arg(long)]
        dry_run: bool,
    },
    /// Separately opt into startup before sign-in. Requires elevated Windows rights and S4U.
    Boot {
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove only this installation's unchanged sign-in task, or the boot task with --boot.
    Remove {
        #[arg(long)]
        boot: bool,
        #[arg(long)]
        dry_run: bool,
    },
    #[command(hide = true)]
    Keeper {
        #[arg(long)]
        boot: bool,
    },
}

#[derive(clap::Args, Debug)]
pub(crate) struct ResumeArgs {
    /// Inspect availability without opening a view.
    #[arg(long)]
    pub dry_run: bool,
    /// Resolve an existing workspace instead of this computer's saved views.
    #[arg(long)]
    pub workspace: Option<String>,
    /// Look up the workspace directly on this SSH host, or filter saved views by host.
    #[arg(long)]
    pub host: Option<String>,
    /// Select this row instead of prompting (one-based).
    #[arg(long, conflicts_with = "dry_run")]
    pub select: Option<usize>,
    /// Observe only. Saved read-only views always remain read-only.
    #[arg(long)]
    pub read_only: bool,
}

#[derive(clap::Args, Debug)]
pub(crate) struct SendArgs {
    /// The files then the device, or one source and destination with --workspace.
    #[arg(required = true, num_args = 2..)]
    pub args: Vec<String>,
    /// Transfer one file over SSH instead of using Taildrop.
    #[arg(long)]
    pub workspace: Option<String>,
    /// Select the workspace on this SSH host (no local manifest needed).
    #[arg(long, requires = "workspace")]
    pub host: Option<String>,
    /// Disambiguate a workspace with multiple repositories.
    #[arg(long, requires = "workspace")]
    pub repo: Option<String>,
    /// Copy from the workspace to this computer instead.
    #[arg(long, requires = "workspace")]
    pub retrieve: bool,
    /// Explicitly confirm replacing an existing regular file.
    #[arg(long, requires = "workspace")]
    pub overwrite: bool,
}

#[derive(Subcommand, Debug)]
pub(crate) enum AppCmd {
    /// Start once or reconnect to the existing app. A lost connection never resubmits the job.
    Start {
        host: String,
        repo: String,
        /// Fixed IPv4 callback ports, comma-separated. They are never silently remapped.
        #[arg(long, value_delimiter = ',', required = true)]
        ports: Vec<u16>,
        /// How long to wait for the app. Zero returns immediately if the app is starting.
        #[arg(long, default_value_t = 900)]
        wait_seconds: u64,
    },
    /// Inspect the current request, port readiness and local forwards without starting anything.
    Status { host: String, repo: String },
    /// Cancel the current app generation and release its clean slot and local port consumers.
    Stop { host: String, repo: String },
}

#[derive(Subcommand, Debug)]
pub(crate) enum PortsCmd {
    /// Show live mappings, saved pins and declared application ports.
    List,
    /// Forward a remote service to this computer. Defaults to the same local port.
    Forward {
        host: String,
        port: u16,
        #[arg(long)]
        local: Option<u16>,
        /// Require the original port (e.g. for a sign-in callback).
        #[arg(long)]
        fixed: bool,
        /// Use ::1 instead of 127.0.0.1 on both ends.
        #[arg(long)]
        ipv6: bool,
    },
    /// Expose one local service on the peer's loopback until stopped or disconnected.
    Reverse {
        host: String,
        port: u16,
        #[arg(long)]
        remote: Option<u16>,
        #[arg(long)]
        ipv6: bool,
    },
    /// Open an active local forward in this computer's browser after an HTTP readiness check.
    Open {
        id: String,
        #[arg(long, default_value = "http", value_parser = ["http", "https"])]
        scheme: String,
        #[arg(long, default_value = "/")]
        path: String,
    },
    /// Stop this mapping now. A pin remains saved for the next restore.
    Stop { id: String },
    /// Save a local forward for restart.
    Pin { id: String },
    /// Remove the saved pin without stopping a live forward.
    Unpin { id: String },
    /// Resume pinned local forwards; never remap a port silently.
    Restore {
        /// Claim this tmux server's startup once and queue offline pins.
        #[arg(long)]
        startup: bool,
    },
    #[command(hide = true)]
    Owner { host: String },
    #[command(hide = true)]
    Relay {
        port: u16,
        #[arg(long)]
        ipv6: bool,
    },
}

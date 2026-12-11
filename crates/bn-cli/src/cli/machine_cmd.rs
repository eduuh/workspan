//! `workspan machine` — the hosts this notes tree holds state for, and repairing a split between two.
//!
//! Machine-scoped state (the event log, metrics, dojo decks) lives under
//! `<personal_root>/<machine>/`. That name is pinned now, but a host whose identity drifted before
//! the pin left two directories behind, each with a partial history.
use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum MachineCmd {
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
    /// reverse forward open (tmux window bn-tunnels:mesh-<name>) so it can ssh back even when this
    /// machine is behind NAT. Then `workspan agent msg` reaches agents on either side. Runs the `mesh`
    /// job (config/jobs/mesh.sh).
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
    },
    /// Take a machine off the mesh: its ssh block here, its key, the reverse forward, and this
    /// machine's block there.
    Leave {
        /// The name it joined under.
        name: String,
    },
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
    Send {
        /// The files, then the device.
        #[arg(required = true, num_args = 2..)]
        args: Vec<String>,
    },
}

//! `workspan agent launch --host auto [--need <label>]...`: let the mesh pick the machine.
//!
//! Candidates are this machine, sampled now, and every mesh machine as the mesh directory last
//! recorded it (its `workspan worker status`). The choice and the reasons go to stderr before the
//! launch, which then proceeds exactly as `--host <machine>` (or a local launch) would.

use super::directory;
use bn_core::worker::capacity::{self, Capacity};
use bn_core::worker::place::{place, Candidate};

/// A mesh machine as the directory recorded it; `None` when it did not answer or its workspan
/// predates worker status.
fn remote_candidate(entry: &directory::Entry) -> Option<Candidate> {
    let worker = entry.worker.as_ref().filter(|_| entry.reachable)?;
    let labels = worker["node"]["labels"]
        .as_array()?
        .iter()
        .filter_map(|l| l.as_str().map(str::to_string))
        .collect();
    let capacity: Capacity = serde_json::from_value(worker["capacity"].clone()).ok()?;
    Some(Candidate {
        host: Some(entry.host.clone()),
        labels,
        capacity,
    })
}

/// The machine to launch on (`None` is this one), or exit with every machine's reason.
pub(crate) fn choose(cfg: &crate::Config, harness: Option<&str>, needs: &[String]) -> Option<String> {
    let Some(h) = super::super::Harness::parse(harness) else {
        eprintln!("workspan agent launch: unknown agent '{}' (use: claude | copilot)", harness.unwrap_or_default());
        std::process::exit(2);
    };
    let mut needs = needs.to_vec();
    needs.push(format!("{}{}", bn_core::capability::HARNESS_PREFIX, h.bin()));
    let repo = std::env::current_dir()
        .ok()
        .and_then(|cwd| bn_core::resolver::resolve(cfg, &cwd).ok())
        .map(|ctx| ctx.repo);

    match choose_machine(cfg, &needs, repo.as_deref()) {
        Ok(p) => {
            eprintln!("workspan agent launch: --host auto chose {}", p.why);
            for (name, why) in &p.skipped {
                eprintln!("  {name}: {why}");
            }
            p.host
        }
        Err(skipped) => {
            eprintln!("workspan agent launch: no machine can take this agent (needs {})", needs.join(", "));
            for (name, why) in &skipped {
                eprintln!("  {name}: {why}");
            }
            std::process::exit(1);
        }
    }
}

/// Place work needing every label in `needs` across this machine and the mesh, preferring a warm
/// pool slot for `repo`. `Err` lists every machine with the reason it was passed over.
pub(crate) fn choose_machine(
    cfg: &crate::Config,
    needs: &[String],
    repo: Option<&str>,
) -> Result<bn_core::worker::place::Placement, Vec<(String, String)>> {
    let mut candidates = vec![Candidate {
        host: None,
        labels: bn_core::worker::advertise::advertised_labels(cfg, &cfg.worktree_dir),
        capacity: capacity::sample(&cfg.worktree_dir),
    }];
    let hosts = super::tunnel_hosts();
    let dir = directory::current(&hosts, false);
    for entry in &dir.entries {
        match remote_candidate(entry) {
            Some(c) => candidates.push(c),
            None => eprintln!("  {}: skipped (did not answer, or its workspan reports no worker status)", entry.host),
        }
    }

    place(&candidates, needs, repo)
}

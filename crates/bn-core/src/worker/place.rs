//! Choosing the machine for a new agent: `workspan agent launch --host auto`.
//!
//! Pure. A machine qualifies when it advertises every required label and is not under pressure
//! ([`NodeStatus::Ready`]). Among those, one with a warm pool slot for the repo wins (no cold
//! checkout or dependency install), then the most available memory, then the lowest load per
//! core. The choice comes with its reason, and every machine passed over with why, so "why not
//! my desktop?" has an answer.

use super::capacity::{Capacity, NodeStatus};

/// One machine that could take the agent.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// `None` for this machine; the ssh alias of a mesh machine otherwise.
    pub host: Option<String>,
    pub labels: Vec<String>,
    pub capacity: Capacity,
}

impl Candidate {
    pub fn name(&self) -> &str {
        self.host.as_deref().unwrap_or("this machine")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    /// The chosen machine, `None` meaning this one.
    pub host: Option<String>,
    pub why: String,
    /// Machines passed over, each with its reason.
    pub skipped: Vec<(String, String)>,
}

fn load_per_core(c: &Capacity) -> Option<f64> {
    c.loadavg1
        .filter(|_| c.nproc > 0)
        .map(|l| l / c.nproc as f64)
}

/// Pick a machine for an agent that needs every label in `needs`; a warm `pool:<repo>` slot is
/// preferred when `repo` is given. `Err` carries every machine with the reason it was passed over.
pub fn place(
    candidates: &[Candidate],
    needs: &[String],
    repo: Option<&str>,
) -> Result<Placement, Vec<(String, String)>> {
    let mut skipped = Vec::new();
    let mut fit: Vec<&Candidate> = Vec::new();
    for c in candidates {
        let missing: Vec<&str> = needs
            .iter()
            .filter(|n| !c.labels.iter().any(|l| l == *n))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            skipped.push((
                c.name().to_string(),
                format!("lacks {}", missing.join(", ")),
            ));
        } else if c.capacity.status() != NodeStatus::Ready {
            let load = load_per_core(&c.capacity)
                .map_or(String::new(), |l| format!(" (load {l:.2}/core)"));
            skipped.push((c.name().to_string(), format!("under pressure{load}")));
        } else {
            fit.push(c);
        }
    }
    let warm_label = repo.map(|r| format!("pool:{r}"));
    let warm = |c: &Candidate| warm_label.as_ref().is_some_and(|w| c.labels.contains(w));
    fit.sort_by(|a, b| {
        warm(b)
            .cmp(&warm(a))
            .then(
                b.capacity
                    .mem_available_mb
                    .unwrap_or(0)
                    .cmp(&a.capacity.mem_available_mb.unwrap_or(0)),
            )
            .then(
                load_per_core(&a.capacity)
                    .unwrap_or(f64::MAX)
                    .total_cmp(&load_per_core(&b.capacity).unwrap_or(f64::MAX)),
            )
    });
    let Some(best) = fit.first() else {
        return Err(skipped);
    };
    let mut why = Vec::new();
    if warm(best) {
        why.push(format!("a warm {} slot", repo.unwrap_or_default()));
    }
    if let Some(mb) = best.capacity.mem_available_mb {
        why.push(format!("{:.1} GB free", mb as f64 / 1024.0));
    }
    if let Some(l) = load_per_core(&best.capacity) {
        why.push(format!("load {l:.2}/core"));
    }
    for other in &fit[1..] {
        skipped.push((other.name().to_string(), "ready, ranked lower".to_string()));
    }
    Ok(Placement {
        host: best.host.clone(),
        why: format!(
            "{} of {} ready machine(s): {}",
            best.name(),
            fit.len(),
            why.join(", ")
        ),
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(mem: u64, load: f64, nproc: usize) -> Capacity {
        Capacity {
            mem_total_mb: Some(64_000),
            mem_available_mb: Some(mem),
            swap_total_mb: Some(8_000),
            swap_free_mb: Some(8_000),
            loadavg1: Some(load),
            nproc,
            disk_avail_mb: Some(100_000),
        }
    }

    fn node(host: Option<&str>, labels: &[&str], capacity: Capacity) -> Candidate {
        Candidate {
            host: host.map(str::to_string),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            capacity,
        }
    }

    #[test]
    fn the_ready_machine_with_most_free_memory_wins() {
        let nodes = [
            node(None, &["harness:claude"], cap(8_000, 1.0, 8)),
            node(Some("station"), &["harness:claude"], cap(40_000, 2.0, 16)),
        ];
        let p = place(&nodes, &["harness:claude".into()], None).unwrap();
        assert_eq!(p.host.as_deref(), Some("station"));
        assert!(
            p.why
                .starts_with("station of 2 ready machine(s): 39.1 GB free"),
            "{}",
            p.why
        );
        assert_eq!(
            p.skipped,
            [(
                "this machine".to_string(),
                "ready, ranked lower".to_string()
            )]
        );
    }

    #[test]
    fn a_missing_label_or_pressure_rules_a_machine_out_and_says_why() {
        let nodes = [
            node(None, &["harness:copilot"], cap(60_000, 0.1, 8)),
            node(Some("busy"), &["harness:claude"], cap(60_000, 15.0, 8)),
            node(
                Some("mac"),
                &["harness:claude", "os:macos"],
                cap(4_000, 0.5, 8),
            ),
        ];
        let p = place(&nodes, &["harness:claude".into()], None).unwrap();
        assert_eq!(p.host.as_deref(), Some("mac"));
        assert_eq!(
            p.skipped,
            [
                (
                    "this machine".to_string(),
                    "lacks harness:claude".to_string()
                ),
                (
                    "busy".to_string(),
                    "under pressure (load 1.88/core)".to_string()
                ),
            ]
        );
        let none = place(&nodes, &["harness:claude".into(), "os:linux".into()], None).unwrap_err();
        assert_eq!(none.len(), 3);
    }

    #[test]
    fn a_warm_pool_slot_beats_more_memory() {
        let nodes = [
            node(None, &["harness:claude"], cap(60_000, 0.1, 8)),
            node(
                Some("station"),
                &["harness:claude", "pool:1JS"],
                cap(20_000, 0.5, 8),
            ),
        ];
        let p = place(&nodes, &["harness:claude".into()], Some("1JS")).unwrap();
        assert_eq!(p.host.as_deref(), Some("station"));
        assert!(p.why.contains("a warm 1JS slot"), "{}", p.why);
        let p = place(&nodes, &["harness:claude".into()], Some("workspan")).unwrap();
        assert_eq!(
            p.host, None,
            "no warm slot for this repo anywhere: memory decides"
        );
    }
}

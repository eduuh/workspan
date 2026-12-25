//! `workspan stats ci-time [--days N] [--repo owner/name]`: where a repo's GitHub Actions time
//! goes — how long jobs wait and run, what held the runners meanwhile, and the slowest steps.
//! Read-only.

use bn_core::runner::{gh_json, RealRunner};
use bn_core::util::parse_ts;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// GitHub returns at most this many runs for one filtered listing.
const RUN_CAP: usize = 1000;
const PAGE: usize = 100;
const WORKERS: usize = 16;
const LONG_JOB_SECS: i64 = 15 * 60;

#[derive(Deserialize)]
struct Runs {
    total_count: usize,
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    name: Option<String>,
    path: String,
    head_branch: Option<String>,
    actor: Option<Actor>,
}

#[derive(Deserialize)]
struct Actor {
    login: String,
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<RawJob>,
}

#[derive(Deserialize)]
struct RawJob {
    name: String,
    created_at: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    conclusion: Option<String>,
    runner_name: Option<String>,
    #[serde(default)]
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    name: String,
    started_at: Option<String>,
    completed_at: Option<String>,
}

/// A job that got a runner. Times are epoch seconds.
struct Job {
    workflow: String,
    name: String,
    bot: bool,
    runner: String,
    created: i64,
    started: i64,
    ended: i64,
    succeeded: bool,
    steps: Vec<(String, i64)>,
}

impl Job {
    fn wait(&self) -> i64 {
        (self.started - self.created).max(0)
    }
    fn ran(&self) -> i64 {
        (self.ended - self.started).max(0)
    }
}

fn is_bot(run: &Run) -> bool {
    let branch = run.head_branch.as_deref().unwrap_or_default();
    branch.starts_with("dependabot/")
        || branch.starts_with("renovate/")
        || run.actor.as_ref().is_some_and(|a| a.login.ends_with("[bot]"))
}

/// Dependabot names each of its own runs after the packages it updates, so they share one name here.
fn workflow(run: &Run) -> String {
    if run.path.starts_with("dynamic/dependabot/") {
        return "Dependabot updates".to_string();
    }
    run.name.clone().unwrap_or_default()
}

fn secs(at: &Option<String>) -> Option<i64> {
    at.as_deref().and_then(parse_ts)
}

/// `None` when the job never got a runner, such as one cancelled while queued.
fn job(run: &Run, raw: RawJob) -> Option<Job> {
    let runner = raw.runner_name.filter(|r| !r.is_empty())?;
    Some(Job {
        workflow: workflow(run),
        name: raw.name,
        bot: is_bot(run),
        runner,
        created: secs(&raw.created_at)?,
        started: secs(&raw.started_at)?,
        ended: secs(&raw.completed_at)?,
        succeeded: raw.conclusion.as_deref() == Some("success"),
        steps: raw
            .steps
            .into_iter()
            .filter_map(|s| Some((s.name, secs(&s.completed_at)? - secs(&s.started_at)?)))
            .collect(),
    })
}

/// Seconds people's jobs waited, by the workflow that held the runners at the time; `None` is
/// time when no runner that takes the job was working. Runners that take a job are those seen
/// running the same job in the window. Time behind several jobs is split evenly between them.
fn waited_behind(jobs: &[Job]) -> BTreeMap<Option<(String, bool)>, f64> {
    let mut takes: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
    for j in jobs {
        takes.entry((&j.workflow, &j.name)).or_default().insert(&j.runner);
    }
    let mut behind = BTreeMap::new();
    for (i, waiting) in jobs.iter().enumerate() {
        if waiting.bot || waiting.wait() == 0 {
            continue;
        }
        let (from, to) = (waiting.created, waiting.started);
        let runners = &takes[&(waiting.workflow.as_str(), waiting.name.as_str())];
        let holders: Vec<&Job> = jobs
            .iter()
            .enumerate()
            .filter(|(k, j)| *k != i && j.started < to && j.ended > from)
            .map(|(_, j)| j)
            .filter(|j| runners.contains(j.runner.as_str()))
            .collect();
        let mut marks: Vec<i64> = holders
            .iter()
            .flat_map(|j| [j.started.max(from), j.ended.min(to)])
            .chain([from, to])
            .collect();
        marks.sort_unstable();
        marks.dedup();
        for span in marks.windows(2) {
            let length = (span[1] - span[0]) as f64;
            let on: Vec<&&Job> = holders
                .iter()
                .filter(|j| j.started <= span[0] && j.ended >= span[1])
                .collect();
            if on.is_empty() {
                *behind.entry(None).or_default() += length;
            }
            for j in &on {
                *behind.entry(Some((j.workflow.clone(), j.bot))).or_default() +=
                    length / on.len() as f64;
            }
        }
    }
    behind
}

fn median(mut values: Vec<i64>) -> i64 {
    values.sort_unstable();
    values.get(values.len() / 2).copied().unwrap_or(0)
}

fn who(bot: bool) -> &'static str {
    if bot {
        "bots"
    } else {
        "people"
    }
}

fn hours(secs: f64) -> f64 {
    secs / 3600.0
}

fn report(jobs: &[Job]) {
    let mut groups: BTreeMap<(&str, bool), Vec<&Job>> = BTreeMap::new();
    for j in jobs {
        groups.entry((&j.workflow, j.bot)).or_default().push(j);
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(_, js)| std::cmp::Reverse(js.iter().map(|j| j.ran()).sum::<i64>()));
    println!("\nWorkflows (total and median per job)");
    for ((workflow, bot), js) in groups.iter().take(12) {
        let sum = |f: fn(&Job) -> i64| hours(js.iter().map(|j| f(j)).sum::<i64>() as f64);
        let mid = |f: fn(&Job) -> i64| median(js.iter().map(|j| f(j)).collect()) / 60;
        println!(
            "  {workflow} ({}): {} jobs, waited {:.1}h (median {}m), ran {:.1}h (median {}m)",
            who(*bot),
            js.len(),
            sum(Job::wait),
            mid(Job::wait),
            sum(Job::ran),
            mid(Job::ran),
        );
    }

    let total: i64 = jobs.iter().map(Job::ran).sum();
    let long: Vec<i64> = jobs.iter().map(Job::ran).filter(|r| *r > LONG_JOB_SECS).collect();
    println!(
        "\nJobs over {}m: {} of {}, {:.1}h of {:.1}h run time",
        LONG_JOB_SECS / 60,
        long.len(),
        jobs.len(),
        hours(long.iter().sum::<i64>() as f64),
        hours(total as f64),
    );

    let mut behind: Vec<_> = waited_behind(jobs).into_iter().collect();
    behind.sort_by(|a, b| b.1.total_cmp(&a.1));
    println!("\nPeople's jobs waited behind");
    for (holder, secs) in behind.iter().take(8) {
        let holder = match holder {
            Some((workflow, bot)) => format!("{workflow} ({})", who(*bot)),
            None => "nothing: no matching runner was working".to_string(),
        };
        println!("  {:.1}h {holder}", hours(*secs));
    }

    let mut steps: BTreeMap<(&str, &str), Vec<i64>> = BTreeMap::new();
    for j in jobs.iter().filter(|j| j.succeeded) {
        for (name, took) in &j.steps {
            steps.entry((&j.workflow, name)).or_default().push(*took);
        }
    }
    let mut steps: Vec<_> = steps.into_iter().collect();
    steps.sort_by_key(|(_, took)| std::cmp::Reverse(took.iter().sum::<i64>()));
    println!("\nSlowest steps in successful jobs");
    for ((workflow, step), took) in steps.iter().take(8) {
        println!(
            "  {:.1}h in {} jobs, longest {}m: {workflow} / {step}",
            hours(took.iter().sum::<i64>() as f64),
            took.len(),
            took.iter().max().unwrap_or(&0) / 60,
        );
    }
}

fn get<T: serde::de::DeserializeOwned>(path: &str) -> Option<T> {
    gh_json(&RealRunner, &["api", path])
}

pub(crate) fn run(days: u32, repo: Option<&str>) -> i32 {
    let repo = repo.unwrap_or("{owner}/{repo}");
    let since = bn_core::util::now_epoch_secs() - i64::from(days) * 86_400;
    let Some(since) = bn_core::util::epoch_to_rfc3339_utc(since) else {
        eprintln!("ci-time: --days is out of range");
        return 2;
    };
    let mut runs: Vec<Run> = Vec::new();
    let mut total = 0;
    for page in 1..=RUN_CAP / PAGE {
        let path = format!(
            "repos/{repo}/actions/runs?status=completed&per_page={PAGE}&page={page}&created=%3E%3D{since}"
        );
        let Some(batch) = get::<Runs>(&path) else {
            eprintln!("ci-time: could not list the workflow runs of {repo}");
            return 1;
        };
        total = batch.total_count;
        let last = batch.workflow_runs.len() < PAGE;
        runs.extend(batch.workflow_runs);
        if last {
            break;
        }
    }

    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let raw = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                while let Some(run) = runs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let path = format!("repos/{repo}/actions/runs/{}/jobs?per_page=100", run.id);
                    match get::<Jobs>(&path) {
                        Some(found) => raw
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .extend(found.jobs.into_iter().map(|j| (run, j))),
                        None => {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
    let raw = raw.into_inner().unwrap_or_else(|e| e.into_inner());
    let found = raw.len();
    let jobs: Vec<Job> = raw.into_iter().filter_map(|(run, j)| job(run, j)).collect();

    println!("Last {days} days: {} completed runs, {} jobs that ran", runs.len(), jobs.len());
    println!("{} jobs never got a runner (skipped, or cancelled in the queue)", found - jobs.len());
    if total > runs.len() {
        println!("Incomplete: GitHub lists only the newest {} of {total} runs; use fewer --days", runs.len());
    }
    let failed = failed.into_inner();
    if failed > 0 {
        println!("Incomplete: the jobs of {failed} runs could not be read");
    }
    if !jobs.is_empty() {
        report(&jobs);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(workflow: &str, bot: bool, times: (i64, i64, i64)) -> Job {
        Job {
            workflow: workflow.into(),
            name: "verify".into(),
            bot,
            runner: "one".into(),
            created: times.0,
            started: times.1,
            ended: times.2,
            succeeded: true,
            steps: vec![],
        }
    }

    #[test]
    fn a_wait_is_charged_to_the_job_holding_the_runner_and_the_rest_to_nothing() {
        let jobs = [job("CI", true, (0, 0, 60)), job("CI", false, (10, 100, 110))];
        let behind = waited_behind(&jobs);
        assert_eq!(behind[&Some(("CI".into(), true))], 50.0);
        assert_eq!(behind[&None], 40.0);
    }
}

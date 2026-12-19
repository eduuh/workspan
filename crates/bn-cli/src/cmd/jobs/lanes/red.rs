use super::{stamp, valid_name, BTreeMap, Deserialize, Lane, Outcome};
use bn_core::util::{now_epoch_secs, parse_ts};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name: String,
    pushed_at: Option<String>,
    default_branch_ref: Option<Branch>,
}

#[derive(Deserialize)]
struct Branch {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    workflow_name: String,
    conclusion: Option<String>,
    status: String,
    created_at: String,
    head_sha: String,
    url: String,
}

fn failures(lane: &Lane, repo: &str, branch: &str) -> Result<Vec<Run>, String> {
    let runs: Vec<Run> = lane.gh(&[
        "run",
        "list",
        "-R",
        &format!("{}/{repo}", lane.owner),
        "--branch",
        branch,
        "--limit",
        "40",
        "--json",
        "workflowName,conclusion,status,createdAt,headSha,url",
    ])?;
    let ignore = lane.get("BN_RED_IGNORE", "Dependabot Updates");
    let mut latest = BTreeMap::<String, Run>::new();
    for run in runs {
        if run.status == "completed"
            && !ignore.split('|').any(|w| w == run.workflow_name)
            && latest
                .get(run.workflow_name.as_str())
                .is_none_or(|prev| prev.created_at <= run.created_at)
        {
            latest.insert(run.workflow_name.clone(), run);
        }
    }
    Ok(latest
        .into_values()
        .filter(|run| {
            matches!(
                run.conclusion.as_deref(),
                Some("failure" | "timed_out" | "startup_failure")
            )
        })
        .collect())
}

pub(crate) fn red_main(lane: &Lane) -> Outcome {
    let fleet = lane.fleet()?;
    let max = lane.number("BN_RED_MAX", "1")? as usize;
    let since =
        now_epoch_secs().saturating_sub(i64::from(lane.number("BN_RED_DAYS", "30")?) * 86_400);
    let seen = lane.seen()?;
    let repos: Vec<Repository> = lane.gh(&[
        "repo",
        "list",
        &lane.owner,
        "--limit",
        "200",
        "--no-archived",
        "--source",
        "--json",
        "name,pushedAt,defaultBranchRef",
    ])?;
    let mut running = fleet.running("redmain", None);
    let mut recent = false;
    for entry in repos {
        let Some(Branch { name: branch }) = entry.default_branch_ref else {
            continue;
        };
        let repo = entry.name;
        if !valid_name(&repo)
            || entry
                .pushed_at
                .as_deref()
                .and_then(parse_ts)
                .is_none_or(|t| t <= since)
        {
            continue;
        }
        recent = true;
        let runs = match failures(lane, &repo, &branch) {
            Ok(runs) if runs.is_empty() => continue,
            Ok(runs) => runs,
            Err(e) => {
                lane.log(&format!("{repo}: {e}"));
                continue;
            }
        };
        let mut keys = Vec::new();
        let mut workflows = Vec::new();
        let mut steps = Vec::new();
        for run in runs {
            let key = format!("{repo}\t{}\t{}", run.workflow_name, run.head_sha);
            if seen.contains(&key) {
                continue;
            }
            keys.push(key);
            let sha = run.head_sha.chars().take(8).collect::<String>();
            steps.push(format!(
                "{} red on {branch} at {sha} ({}): reproduce, fix, open a PR",
                run.workflow_name, run.url
            ));
            workflows.push(run.workflow_name);
        }
        if keys.is_empty() {
            lane.log(&format!("{repo} red, already dispatched for these commits"));
            continue;
        }
        if fleet.running("redmain", Some(&repo)) > 0 {
            lane.log(&format!("{repo} already has an agent"));
            continue;
        }
        match lane.heads(&repo) {
            Ok(heads) if heads.iter().any(|h| h.starts_with("redmain/")) => {
                lane.log(&format!("{repo} has a fix PR open"));
                continue;
            }
            Err(e) => {
                lane.log(&format!("{repo}: {e}"));
                continue;
            }
            _ => {}
        }
        if running >= max {
            lane.log(&format!(
                "{max} agent(s) live; {repo} waits for the next run"
            ));
            continue;
        }
        if lane.checkout(&repo)
            && lane.dispatch(
                &repo,
                &format!("redmain/{}", stamp()),
                &format!("Make {}/{repo}'s {branch} green again.", lane.owner),
                &steps,
            )
        {
            running += 1;
            lane.remember(&keys)?;
            lane.report(&format!(
                "red-main: {repo} {branch} is red ({}); an agent is on it",
                workflows.join(",")
            ));
        }
    }
    if !recent {
        lane.log(&format!("no recently pushed repos under {}", lane.owner));
    }
    Ok(())
}

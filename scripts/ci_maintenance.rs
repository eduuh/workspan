//! Standalone Actions maintenance. Only the final workflow step receives a token.
use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::process::Command;

#[cfg(test)]
#[path = "ci_maintenance_tests.rs"]
mod tests;

type Result<T> = std::result::Result<T, String>;
type Api<'a> = dyn FnMut(&[&str]) -> Result<String> + 'a;

#[cfg(not(test))]
fn main() -> Result<()> {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    if std::env::var_os("GH_TOKEN").is_none_or(|v| v.is_empty()) {
        return Err("missing workflow token".into());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    run(
        &std::env::args().nth(1).unwrap_or_default(),
        |key| std::env::var(key).unwrap_or_default(),
        now,
        |secs| std::thread::sleep(Duration::from_secs(secs)),
        &mut |args| {
            let output = Command::new("gh")
                .args(["api", "--hostname", "github.com"])
                .args(args)
                .output()
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
            }
            String::from_utf8(output.stdout).map_err(|e| e.to_string())
        },
    )
}

fn retry(mut request: impl FnMut() -> Result<String>, wait: impl Fn(u64)) -> Result<String> {
    for delay in [1, 2] {
        let error = match request() {
            Ok(body) => return Ok(body),
            Err(error) => error,
        };
        let message = error.to_ascii_lowercase();
        if ![
            "unexpected eof",
            "connection reset",
            "connection refused",
            "connection timed out",
            "i/o timeout",
            "tls handshake timeout",
            "502 bad gateway",
            "503 service unavailable",
            "504 gateway timeout",
            "http 500",
            "http 502",
            "http 503",
            "http 504",
        ]
        .iter()
        .any(|s| message.contains(s))
        {
            return Err(error);
        }
        wait(delay);
    }
    request()
}

fn run(
    mode: &str,
    get: impl Fn(&str) -> String,
    now: u64,
    wait: impl Fn(u64),
    request: &mut Api,
) -> Result<()> {
    let repo = get("GITHUB_REPOSITORY");
    let default = get("DEFAULT_BRANCH");
    let workflow = match mode {
        "cleanup" => "cleanup.yml",
        "cancel" => "cancel-on-merge.yml",
        _ => return Err("expected cleanup or cancel".into()),
    };
    let reference = format!("refs/heads/{default}");
    if get("GITHUB_ACTIONS") != "true"
        || default.is_empty()
        || get("GITHUB_REF") != reference
        || get("GITHUB_WORKFLOW_REF") != format!("{repo}/.github/workflows/{workflow}@{reference}")
        || repo.split('/').count() != 2
        || repo.split('/').any(|s| {
            s.is_empty()
                || matches!(s, "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err("expected a default-branch Actions run for owner/repository".into());
    }
    let actions = format!("repos/{repo}/actions");
    let api = &mut |args: &[&str]| {
        if args.starts_with(&["-X", "POST"]) {
            return request(args);
        }
        retry(|| request(args), &wait)
    };
    match (mode, get("GITHUB_EVENT_NAME").as_str()) {
        ("cleanup", "schedule" | "workflow_dispatch") => {
            let artifacts = cutoff(now, &get("ARTIFACT_AGE_DAYS"))?;
            let caches = cutoff(now, &get("CACHE_AGE_DAYS"))?;
            prune(&actions, artifacts, caches, api)
        }
        ("cancel", "pull_request")
            if get("PR_ACTION") == "closed"
                && get("MERGED") == "true"
                && get("HEAD_REPO") == repo
                && get("HEAD_BRANCH") != default =>
        {
            let pr = MergedPr {
                repo,
                branch: get("HEAD_BRANCH"),
                sha: get("HEAD_SHA"),
                number: positive(&get("PR_NUMBER"))?,
                current: positive(&get("GITHUB_RUN_ID"))?,
            };
            cancel(&actions, &pr, api)
        }
        _ => Err("refusing maintenance outside the expected workflow event".into()),
    }
}

fn positive(value: &str) -> Result<NonZeroU64> {
    value
        .parse()
        .ok()
        .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| "expected a positive whole number".to_owned())
}

fn cutoff(now: u64, input: &str) -> Result<u64> {
    let days = positive(if input.is_empty() { "7" } else { input })?;
    days.get()
        .checked_mul(86_400)
        .and_then(|age| now.checked_sub(age))
        .ok_or_else(|| "retention period is out of range".to_owned())
}

fn created_at(timestamp: &str) -> Result<u64> {
    let utc = timestamp
        .strip_suffix('Z')
        .ok_or("expected UTC creation timestamp")?;
    let (seconds, fraction) = utc.split_once('.').unwrap_or((utc, "0"));
    if seconds.len() != 19
        || seconds.as_bytes()[10] != b'T'
        || fraction.is_empty()
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("invalid creation timestamp".into());
    }
    let output = Command::new("date")
        .args(["-u", "-d", timestamp, "+%s"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("invalid creation timestamp".into());
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .map_err(|e| format!("invalid creation time: {e}"))
}

fn prune(actions: &str, artifacts: u64, caches: u64, api: &mut Api) -> Result<()> {
    // Validate both complete listings before the first deletion. Deleting while
    // paginating also shifts the remaining items between pages.
    let mut stale = BTreeSet::new();
    for (kind, cutoff, fields) in [
        (
            "artifacts",
            artifacts,
            ".artifacts[] | [.id, .created_at] | @tsv",
        ),
        (
            "caches",
            caches,
            ".actions_caches[] | [.id, .created_at] | @tsv",
        ),
    ] {
        let path = format!("{actions}/{kind}");
        let rows = api(&["--paginate", &path, "--jq", fields])?;
        for row in rows.lines() {
            let (id, created) = row
                .split_once('\t')
                .ok_or("malformed Actions storage listing")?;
            let id = positive(id)?;
            if created_at(created)? < cutoff {
                stale.insert(format!("{path}/{id}"));
            }
        }
    }
    for path in stale {
        match api(&["-X", "DELETE", &path]) {
            Ok(_) => println!("deleted {path}"),
            Err(e) if e.contains("HTTP 404") => continue,
            Err(e) => return Err(e),
        }
    }
    println!("Cleanup complete.");
    Ok(())
}

struct MergedPr {
    repo: String,
    branch: String,
    sha: String,
    number: NonZeroU64,
    current: NonZeroU64,
}

fn cancel(actions: &str, pr: &MergedPr, api: &mut Api) -> Result<()> {
    if pr.branch.is_empty() || pr.sha.len() != 40 || !pr.sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("missing PR head identity".into());
    }
    // Branch names can be reused. Never put one in a query string or cancel a
    // different workflow, a rerun on another commit, or a run shared by PRs.
    let fields = ".workflow_runs[] | [.id, .event, .status, .head_repository.full_name, .head_branch, .head_sha, .pull_requests[].number] | @tsv";
    let mut ids = BTreeSet::new();
    for state in ["in_progress", "queued"] {
        let path = format!(
            "{actions}/workflows/ci.yml/runs?event=pull_request&head_sha={}&status={state}",
            pr.sha
        );
        let rows = api(&["--paginate", &path, "--jq", fields])?;
        for row in rows.lines() {
            let columns = row.split('\t').collect::<Vec<_>>();
            let [id, "pull_request", status, repo, branch, sha, number] = columns.as_slice() else {
                continue;
            };
            let id = positive(id)?;
            if *status == state
                && *repo == pr.repo
                && *branch == pr.branch
                && *sha == pr.sha
                && positive(number)? == pr.number
                && id != pr.current
            {
                ids.insert(id);
            }
        }
    }
    let mut cancelled = 0;
    for id in ids {
        let path = format!("{actions}/runs/{id}/cancel");
        match api(&["-X", "POST", &path]) {
            Ok(_) => cancelled += 1,
            Err(e) if e.contains("HTTP 409") || e.contains("HTTP 404") => continue,
            Err(e) => return Err(e),
        }
    }
    println!(
        "::notice::cancelled {cancelled} in-flight CI run(s) for PR #{}",
        pr.number
    );
    Ok(())
}

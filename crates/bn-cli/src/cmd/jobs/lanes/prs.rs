use super::{stamp, valid_name, BTreeMap, Deserialize, Fleet, Lane, Outcome};
use bn_core::agent::normalized_branch;
use bn_core::util::{now_epoch_secs, parse_ts};

const BOTS: [&str; 2] = ["app/dependabot", "app/renovate"];

#[derive(Deserialize)]
struct SearchResult {
    repository: Repository,
}

#[derive(Deserialize)]
struct Repository {
    name: String,
}

fn repositories(lane: &Lane, authors: &[&str]) -> Result<BTreeMap<String, usize>, String> {
    let mut counts = BTreeMap::new();
    for author in authors {
        let hits: Vec<SearchResult> = lane.gh(&[
            "search",
            "prs",
            "--owner",
            &lane.owner,
            "--state",
            "open",
            "--author",
            author,
            "--limit",
            "200",
            "--json",
            "repository",
        ])?;
        for hit in hits {
            let repo = hit.repository.name;
            if valid_name(&repo) {
                *counts.entry(repo).or_default() += 1;
            }
        }
    }
    Ok(counts)
}

fn list<T: serde::de::DeserializeOwned>(
    lane: &Lane,
    repo: &str,
    author: &str,
    fields: &str,
) -> Result<Vec<T>, String> {
    lane.gh(&[
        "pr",
        "list",
        "-R",
        &format!("{}/{repo}", lane.owner),
        "--state",
        "open",
        "--author",
        author,
        "--limit",
        "100",
        "--json",
        fields,
    ])
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pr {
    number: u64,
    title: String,
    mergeable: String,
    status_check_rollup: Option<Vec<Check>>,
}

#[derive(Deserialize)]
struct Check {
    conclusion: Option<String>,
    state: Option<String>,
}

impl Pr {
    fn ci(&self) -> &'static str {
        let mut result = "green";
        for check in self.status_check_rollup.iter().flatten() {
            let state = check
                .conclusion
                .as_deref()
                .filter(|s| !s.is_empty())
                .or(check.state.as_deref())
                .unwrap_or("PENDING");
            match state.to_ascii_uppercase().as_str() {
                "FAILURE" | "ERROR" | "TIMED_OUT" | "STARTUP_FAILURE" => return "red",
                "PENDING" | "IN_PROGRESS" | "QUEUED" | "EXPECTED" => result = "pending",
                "CANCELLED" if result == "green" => result = "cancelled",
                _ => {}
            }
        }
        result
    }

    fn bump(&self) -> &'static str {
        let mut words = self.title.split_whitespace();
        while let Some(word) = words.next() {
            if word != "from" {
                continue;
            }
            if let (Some(a), Some("to"), Some(b)) = (words.next(), words.next(), words.next()) {
                fn major(s: &str) -> &str {
                    s.strip_prefix('v')
                        .unwrap_or(s)
                        .split('.')
                        .next()
                        .unwrap_or_default()
                }
                return if major(a) != major(b) {
                    "major"
                } else {
                    "minor"
                };
            }
        }
        if self.title.to_ascii_lowercase().contains("minor-and-patch") {
            "minor"
        } else {
            "check-body"
        }
    }

    fn step(&self) -> String {
        let kind = self.bump();
        let ci = self.ci();
        let action = match (self.mergeable.as_str(), kind, ci) {
            ("CONFLICTING", _, _) => "resolve the conflict: close it if main already has these versions, else @dependabot rebase or merge main into it yourself",
            (_, "major", "green") => "comment the breaking changes, leave for a human",
            (_, "major", _) => "make CI green, comment, leave for a human",
            (_, "check-body", _) => "read the versions table: major -> leave for a human; else as minor",
            (_, _, "green") => "merge --squash --delete-branch",
            (_, _, "pending") => "wait for CI, then merge",
            (_, _, "cancelled") => "re-run CI (gh run rerun), then merge when green",
            _ => "fix CI on the branch, then merge",
        };
        format!(
            "#{} [{kind}, ci={ci}, {}] {action} -- {}",
            self.number,
            self.mergeable.to_ascii_lowercase(),
            self.title
        )
    }
}

fn dependency_steps(lane: &Lane, repo: &str) -> Result<Vec<String>, String> {
    let mut prs = Vec::<Pr>::new();
    for bot in BOTS {
        prs.extend(list::<Pr>(
            lane,
            repo,
            bot,
            "number,title,mergeable,statusCheckRollup",
        )?);
    }
    prs.sort_by_key(|p| p.number);
    Ok(prs.iter().map(Pr::step).collect())
}

pub(crate) fn dep_prs(lane: &Lane) -> Outcome {
    let max = lane.number("BN_DEP_MAX", "1")? as usize;
    let only = lane.get("BN_DEP_REPOS", "");
    let mut repos: Vec<_> = repositories(lane, &BOTS)?
        .into_iter()
        .filter(|(r, _)| only.is_empty() || only.split_whitespace().any(|name| name == r))
        .map(|(repo, count)| (count, repo))
        .collect();
    repos.sort_unstable_by(|a, b| b.cmp(a));
    if repos.is_empty() {
        lane.log(&format!("no open dependency PRs under {}", lane.owner));
        return Ok(());
    }
    let fleet = lane.fleet()?;
    let mut running = fleet.running("deps", None);
    for (_, repo) in repos {
        if running >= max {
            lane.log(&format!(
                "{max} agent(s) already live; the rest wait for the next run"
            ));
            break;
        }
        if lane.home.join(format!(".bn/dep-prs.{repo}.off")).is_file() {
            lane.log(&format!("{repo} disabled"));
            continue;
        }
        if fleet.running("deps", Some(&repo)) > 0 {
            lane.log(&format!("{repo} already has an agent"));
            continue;
        }
        let steps = match dependency_steps(lane, &repo) {
            Ok(steps) if steps.is_empty() => continue,
            Ok(steps) => steps,
            Err(e) => {
                lane.log(&format!("{repo}: {e}"));
                continue;
            }
        };
        if lane.checkout(&repo)
            && lane.dispatch(
                &repo,
                &format!("deps/{}", stamp()),
                &format!("Work the open dependency PRs of {}/{repo}.", lane.owner),
                &steps,
            )
        {
            running += 1;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnPr {
    #[serde(flatten)]
    pr: Pr,
    is_draft: bool,
    updated_at: String,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    url: String,
}

impl OwnPr {
    fn class(&self, fleet: &Fleet, repo: &str, since: i64) -> &'static str {
        let alias = normalized_branch(&self.head_ref_name);
        if fleet.0.iter().any(|a| {
            a.repo.eq_ignore_ascii_case(repo)
                && a.has_window
                && normalized_branch(&a.branch) == alias
        }) {
            return "busy";
        }
        if self.is_draft {
            return "draft";
        }
        if parse_ts(&self.updated_at).is_none_or(|t| t > since) {
            return "quiet";
        }
        if self.pr.mergeable == "CONFLICTING" {
            return "conflict";
        }
        match self.pr.ci() {
            "red" => "red",
            "pending" => "pending",
            _ if self.pr.mergeable == "MERGEABLE" => "ready",
            _ => "unknown",
        }
    }

    fn key(&self, lane: &Lane, repo: &str) -> Result<String, String> {
        #[derive(Deserialize)]
        struct Commit {
            sha: String,
        }
        let path = format!("repos/{}/{repo}/commits/{}", lane.owner, self.base_ref_name);
        let base: Commit = lane.gh(&["api", &path])?;
        if self.head_ref_oid.is_empty() || base.sha.is_empty() {
            return Err("missing PR commit".into());
        }
        Ok(format!(
            "{repo}#{} {} {}",
            self.pr.number, self.head_ref_oid, base.sha
        ))
    }

    fn step(&self, class: &str) -> String {
        let head = &self.head_ref_name;
        let action = if class == "conflict" {
            format!("merge origin/main into {head}, resolve, push (no force)")
        } else {
            format!("reproduce the failing check and fix it on {head}, push (no force)")
        };
        format!(
            "#{} [{class}] {action} -- {} ({})",
            self.pr.number, self.pr.title, self.url
        )
    }
}

pub(crate) fn pr_babysit(lane: &Lane) -> Outcome {
    let fleet = lane.fleet()?;
    let max = lane.number("BN_BABYSIT_MAX", "1")? as usize;
    let quiet = lane.number("BN_BABYSIT_QUIET_H", "12")?;
    let since = now_epoch_secs().saturating_sub(i64::from(quiet) * 3600);
    let repos = repositories(lane, &[&lane.owner])?;
    if repos.is_empty() {
        lane.log(&format!("no open PRs by {}", lane.owner));
        return Ok(());
    }
    let seen = lane.seen()?;
    let running = fleet.running("babysit", None);
    let mut started = 0;
    let mut ready = Vec::new();
    let mut counts = BTreeMap::<&str, usize>::new();
    for repo in repos.into_keys() {
        let prs = match list::<OwnPr>(lane, &repo, &lane.owner,
            "number,title,isDraft,mergeable,headRefName,headRefOid,baseRefName,updatedAt,statusCheckRollup,url") {
            Ok(prs) => prs,
            Err(e) => {
                lane.log(&format!("{repo}: {e}"));
                continue;
            }
        };
        let mut keys = Vec::new();
        let mut steps = Vec::new();
        for pr in prs {
            let mut class = pr.class(&fleet, &repo, since);
            if class == "ready" {
                ready.push(format!("{repo}#{}", pr.pr.number));
            } else if matches!(class, "conflict" | "red") {
                match pr.key(lane, &repo) {
                    Ok(key) if seen.contains(&key) => class = "tried",
                    Ok(key) => {
                        keys.push(key);
                        steps.push(pr.step(class));
                    }
                    Err(e) => lane.log(&format!("{repo}#{}: {e}; skipping", pr.pr.number)),
                }
            }
            *counts.entry(class).or_default() += 1;
        }
        if steps.is_empty() {
            continue;
        }
        if fleet.running("babysit", Some(&repo)) > 0 {
            lane.log(&format!("{repo} already has an agent"));
            continue;
        }
        if running + started >= max {
            lane.log(&format!("{max} agent(s) live; {repo} waits"));
            continue;
        }
        if lane.checkout(&repo)
            && lane.dispatch(
                &repo,
                &format!("babysit/{}", stamp()),
                &format!(
                    "Make {}/{repo}'s open PRs mergeable again, without merging them.",
                    lane.owner
                ),
                &steps,
            )
        {
            started += 1;
            lane.remember(&keys)?;
        }
    }
    let count = |key: &str| counts.get(key).copied().unwrap_or_default();
    let ready = if ready.is_empty() {
        "none".into()
    } else {
        ready.join(" ")
    };
    let summary = format!("pr-babysit: ready to merge: {ready}. conflicting {}, red {}, pending {}, drafts {}, touched <{quiet}h {}, agent busy {}, already tried {}; dispatched {started}",
        count("conflict"), count("red"), count("pending"), count("draft"), count("quiet"), count("busy"), count("tried"));
    super::native_job_line(&summary, true);
    lane.report(&summary);
    Ok(())
}

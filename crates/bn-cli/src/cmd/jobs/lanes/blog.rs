use super::{stamp, valid_name, BTreeMap, Deserialize, Lane, Outcome};

#[derive(Deserialize)]
struct Drift {
    kind: String,
    repo: String,
    slug: Option<String>,
    sha: Option<String>,
    draft: bool,
    commits: Vec<String>,
}

impl Drift {
    fn step(&self) -> String {
        let draft = if self.draft { " (draft)" } else { "" };
        let commits = self
            .commits
            .iter()
            .take(15)
            .filter_map(|c| c.split_whitespace().next())
            .collect::<Vec<_>>()
            .join(" ");
        let more = if self.commits.len() > 15 { " ..." } else { "" };
        format!(
            "{}{draft}: {} commit(s) in {} since {}: {commits}{more}",
            self.slug.as_deref().unwrap_or_default(),
            self.commits.len(),
            self.repo,
            self.sha.as_deref().unwrap_or_default()
        )
    }
}

pub(crate) fn blog_refresh(lane: &Lane) -> Outcome {
    let max = lane.number("BN_BLOG_REFRESH_MAX", "1")? as usize;
    let blog = lane.get("BN_BLOG_REPO", "bits-and-atoms");
    if !valid_name(blog) {
        return Err("invalid BN_BLOG_REPO".into());
    }
    let fleet = lane.fleet()?;
    let stale: Vec<Drift> = lane
        .data(&["blog", "stale", "--json"], "stale")
        .ok_or("workspan blog stale failed")?;
    let mut posts = BTreeMap::<String, Vec<String>>::new();
    for post in stale {
        if post.kind == "post" && valid_name(&post.repo) {
            let step = post.step();
            posts.entry(post.repo).or_default().push(step);
        }
    }
    if posts.is_empty() {
        lane.log("no post behind its code");
        return Ok(());
    }
    let open = lane.heads(blog)?;
    let mut running = fleet.running("blogrefresh", Some(blog));
    let mut checked_out = false;
    for (repo, steps) in posts {
        let prefix = format!("blogrefresh/{repo}-");
        if open.iter().any(|head| head.starts_with(&prefix)) {
            lane.log(&format!("{repo} has a refresh PR open"));
            continue;
        }
        let source = format!("{}-", repo.to_ascii_lowercase());
        if fleet.0.iter().any(|a| {
            a.active_on("blogrefresh")
                .is_some_and(|suffix| suffix.to_ascii_lowercase().starts_with(&source))
        }) {
            lane.log(&format!("{repo} already has an agent"));
            continue;
        }
        if running >= max {
            lane.log(&format!(
                "{max} agent(s) live; {repo} waits for the next run"
            ));
            continue;
        }
        if !checked_out {
            if !lane.checkout(blog) {
                return Ok(());
            }
            checked_out = true;
        }
        if lane.dispatch(
            blog,
            &format!("{prefix}{}", stamp()),
            &format!("Refresh the {blog} posts that document {repo}; the commits are in {repo}."),
            &steps,
        ) {
            running += 1;
            lane.report(&format!(
                "blog-refresh: {} {repo} post(s) behind the code; an agent is on it",
                steps.len()
            ));
        }
    }
    Ok(())
}

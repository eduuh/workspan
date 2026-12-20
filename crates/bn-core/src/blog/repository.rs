use super::{self as blog, Post};
use crate::repos::RepoInfo;
use crate::resolver::Config;
use std::path::Path;
use std::process::Command;

#[cfg(test)]
mod tests;

pub fn git(dir: &Path, args: &[&str]) -> Option<String> {
    // Reads use the inventory's bare clone; tracking also targets a real checkout.
    let bare = dir.extension().is_some_and(|ext| ext == "git") && dir.join("HEAD").is_file();
    let out = Command::new("git")
        .arg(if bare { "--git-dir" } else { "-C" })
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn tip(git_dir: &Path, branch: &str) -> Option<String> {
    [format!("origin/{branch}"), branch.to_string()]
        .into_iter()
        .find(|r| {
            git(
                git_dir,
                &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")],
            )
            .is_some()
        })
}

pub fn find_repo(cfg: &Config, name: &str) -> Option<RepoInfo> {
    crate::repos::inventory(cfg)
        .into_iter()
        .find(|r| r.repo == name)
}

pub fn posts(cfg: &Config) -> Result<Vec<Post>, String> {
    let b = &cfg.blog;
    let repo =
        find_repo(cfg, &b.repo).ok_or_else(|| format!("blog repo `{}` is not cloned", b.repo))?;
    let tip = tip(&repo.git_dir, &b.branch)
        .ok_or_else(|| format!("blog repo `{}` has no branch `{}`", b.repo, b.branch))?;
    let dir = format!("{}/", b.posts_dir.trim_end_matches('/'));
    let names = git(
        &repo.git_dir,
        &["ls-tree", "-r", "--name-only", "-z", &tip, "--", &dir],
    )
    .ok_or_else(|| "cannot list blog posts".to_string())?;
    let mut posts = Vec::new();
    for path in names
        .split('\0')
        .filter(|p| p.ends_with(".md") || p.ends_with(".mdx"))
    {
        let text = git(&repo.git_dir, &["show", &format!("{tip}:{path}")])
            .ok_or_else(|| format!("cannot read blog post `{path}`"))?;
        if text.lines().next().map(str::trim_end) != Some("---") {
            continue;
        }
        let file = path.strip_prefix(&dir).unwrap_or(path);
        posts.push(
            blog::parse_post(file, &text)
                .ok_or_else(|| format!("invalid blog frontmatter: `{path}`"))?,
        );
    }
    Ok(posts)
}

pub fn documenting<'a>(posts: &'a [Post], repo: &str) -> Vec<&'a Post> {
    let mut mine: Vec<&Post> = posts
        .iter()
        .filter(|p| p.published && p.repos.contains_key(repo))
        .collect();
    mine.sort_by(|a, b| a.title.cmp(&b.title));
    mine
}

#[derive(Debug, serde::Serialize)]
pub struct Drift {
    pub repo: String,
    pub kind: &'static str,
    pub slug: Option<String>,
    pub sha: Option<String>,
    pub draft: bool,
    pub commits: Vec<String>,
}

fn post_drift(info: &RepoInfo, tip: &str, post: &Post) -> Result<Option<Drift>, String> {
    let sha = &post.repos[&info.repo];
    let known = !sha.is_empty()
        && git(
            &info.git_dir,
            &["cat-file", "-e", &format!("{sha}^{{commit}}")],
        )
        .is_some();
    let ancestor =
        known && git(&info.git_dir, &["merge-base", "--is-ancestor", sha, tip]).is_some();
    let paths = post.repo_paths.get(&info.repo).cloned().unwrap_or_default();
    blog::validate_paths(&paths)?;
    let mut commits = Vec::new();
    if ancestor {
        let range = format!("{sha}..{tip}");
        let history = if paths.is_empty() {
            "--no-merges"
        } else {
            "--full-history"
        };
        let mut args = vec!["log", history, "--format=%h %s", &range, "--"];
        let specs: Vec<String> = paths.iter().map(|p| format!(":(literal){p}")).collect();
        args.extend(specs.iter().map(String::as_str));
        commits = git(&info.git_dir, &args)
            .ok_or_else(|| format!("cannot inspect changes to `{}`", info.repo))?
            .lines()
            .filter(|l| {
                !paths.is_empty() || blog::is_user_facing(l.split_once(' ').map_or("", |(_, s)| s))
            })
            .map(str::to_string)
            .collect();
    }
    if ancestor && commits.is_empty() {
        return Ok(None);
    }
    Ok(Some(Drift {
        repo: info.repo.clone(),
        kind: if ancestor {
            "post"
        } else if known {
            "diverged"
        } else {
            "unknown-sha"
        },
        slug: Some(post.slug.clone()),
        sha: Some(sha.clone()),
        draft: !post.published,
        commits,
    }))
}

pub fn drift(cfg: &Config, only: Option<&str>) -> Result<Vec<Drift>, String> {
    let posts = posts(cfg)?;
    drift_for_posts(cfg, only, &posts)
}

fn drift_for_posts(cfg: &Config, only: Option<&str>, posts: &[Post]) -> Result<Vec<Drift>, String> {
    let names: std::collections::BTreeSet<&str> = posts
        .iter()
        .flat_map(|p| p.repos.keys().map(String::as_str))
        .filter(|r| only.is_none_or(|o| o == *r))
        .collect();
    let mut out = Vec::new();
    for name in names {
        let info = find_repo(cfg, name).ok_or_else(|| format!("repo `{name}` is not cloned"))?;
        let tip = tip(&info.git_dir, &info.default_branch)
            .ok_or_else(|| format!("repo `{name}` has no default-branch tip"))?;
        for post in posts.iter().filter(|p| p.repos.contains_key(name)) {
            if let Some(row) = post_drift(&info, &tip, post)? {
                out.push(row);
            }
        }
        let readme = git(&info.git_dir, &["show", &format!("{tip}:README.md")]).unwrap_or_default();
        if blog::current_block(&readme).is_some_and(|current| {
            current != blog::render_block(&cfg.blog, &documenting(posts, name))
        }) {
            out.push(Drift {
                repo: name.to_string(),
                kind: "readme",
                slug: None,
                sha: None,
                draft: false,
                commits: Vec::new(),
            });
        }
    }
    Ok(out)
}

#[derive(Debug, serde::Serialize)]
pub struct Suggestion {
    pub title: String,
    pub commit: String,
    pub subject: String,
    pub paths: Vec<String>,
    pub reason: &'static str,
}

#[derive(serde::Serialize)]
pub struct Review {
    pub repo: String,
    pub tip: String,
    pub posts: Vec<Post>,
    pub stale: Vec<Drift>,
    pub suggestions: Vec<Suggestion>,
    pub history_limit: usize,
}

pub fn review(cfg: &Config, repo: &str, limit: usize) -> Result<Review, String> {
    let all = posts(cfg)?;
    let info = find_repo(cfg, repo).ok_or_else(|| format!("repo `{repo}` is not cloned"))?;
    let tip = tip(&info.git_dir, &info.default_branch)
        .and_then(|r| git(&info.git_dir, &["rev-parse", &r]))
        .ok_or_else(|| format!("repo `{repo}` has no default-branch tip"))?
        .trim()
        .to_string();
    let stale = drift_for_posts(cfg, Some(repo), &all)?;
    let posts: Vec<Post> = all
        .into_iter()
        .filter(|p| p.repos.contains_key(repo))
        .collect();
    let history_limit = 100;
    let log = git(
        &info.git_dir,
        &["log", "-100", "--no-merges", "--format=%H %s", &tip],
    )
    .ok_or_else(|| format!("cannot inspect history of `{repo}`"))?;
    let tree = git(&info.git_dir, &["ls-tree", "-r", "--name-only", "-z", &tip])
        .ok_or_else(|| format!("cannot inspect files of `{repo}`"))?;
    let existing: std::collections::BTreeSet<&str> = tree.split('\0').collect();
    let mut suggestions = Vec::new();
    for line in log.lines() {
        if suggestions.len() >= limit.min(20) {
            break;
        }
        let Some((commit, subject)) = line.split_once(' ') else {
            continue;
        };
        if !blog::is_user_facing(subject) {
            continue;
        }
        let files = git(
            &info.git_dir,
            &[
                "diff-tree",
                "--root",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-z",
                commit,
            ],
        )
        .ok_or_else(|| format!("cannot inspect commit `{commit}`"))?;
        let paths: Vec<String> = files
            .split('\0')
            .filter(|p| !p.is_empty())
            .filter(|p| existing.contains(p))
            .filter(|path| !posts.iter().any(|p| blog::covers(p, repo, path)))
            .map(str::to_string)
            .collect();
        if paths.is_empty() {
            continue;
        }
        suggestions.push(Suggestion {
            title: subject.split_once(": ").map_or(subject, |(_, title)| title).to_string(),
            commit: commit.into(),
            subject: subject.into(),
            paths,
            reason: "User-facing change in files not covered by a tracked post or draft; review this candidate before writing.",
        });
    }
    Ok(Review {
        repo: repo.into(),
        tip,
        posts,
        stale,
        suggestions,
        history_limit,
    })
}

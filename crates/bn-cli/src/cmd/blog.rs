//! `workspan blog` — see [`crate::cli::BlogCmd`] and [`bn_core::blog`].
//!
//! Posts are read from the blog repo's configured branch with git plumbing, so listing and
//! staleness need no checkout of it; `mark` and `readme` write, and act on the worktree you are in.
use crate::*;
use bn_core::blog::{self, Post};
use bn_core::repos::RepoInfo;
use std::path::{Path, PathBuf};
use std::process::Command;

const YELLOW: &str = style::Tone::Warn.sgr();
const NC: &str = style::RESET;

pub(crate) fn emit_blog(cfg: &Config, action: Option<BlogCmd>, json: bool) -> i32 {
    match action.unwrap_or(BlogCmd::List { repo: None }) {
        BlogCmd::List { repo } => list(cfg, repo.as_deref(), json),
        BlogCmd::Stale { repo } => stale(cfg, repo.as_deref(), json),
        BlogCmd::Mark { slug, repo, as_of } => mark(cfg, &slug, &repo, as_of.as_deref(), json),
        BlogCmd::Readme { check } => readme(cfg, check, json),
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// `origin/<branch>` when the clone tracks one, else the local branch.
fn tip(git_dir: &Path, branch: &str) -> Option<String> {
    [format!("origin/{branch}"), branch.to_string()]
        .into_iter()
        .find(|r| git(git_dir, &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")]).is_some())
}

fn find_repo(cfg: &Config, name: &str) -> Option<RepoInfo> {
    bn_core::repos::inventory(cfg)
        .into_iter()
        .find(|r| r.repo == name)
}

/// Every post on the blog branch, in file order.
fn posts(cfg: &Config) -> Result<Vec<Post>, String> {
    let b = &cfg.blog;
    let repo = find_repo(cfg, &b.repo).ok_or_else(|| format!("blog repo `{}` is not cloned", b.repo))?;
    let tip = tip(&repo.git_dir, &b.branch)
        .ok_or_else(|| format!("blog repo `{}` has no branch `{}`", b.repo, b.branch))?;
    let dir = format!("{}/", b.posts_dir.trim_end_matches('/'));
    let names = git(&repo.git_dir, &["ls-tree", "--name-only", &tip, &dir]).unwrap_or_default();
    Ok(names
        .lines()
        .filter(|p| p.ends_with(".md") || p.ends_with(".mdx"))
        .filter_map(|path| {
            let text = git(&repo.git_dir, &["show", &format!("{tip}:{path}")])?;
            let file = path.rsplit('/').next().unwrap_or(path);
            blog::parse_post(file, &text)
        })
        .collect())
}

/// The published posts documenting `repo`, in the order the README lists them.
fn documenting<'a>(posts: &'a [Post], repo: &str) -> Vec<&'a Post> {
    let mut mine: Vec<&Post> = posts
        .iter()
        .filter(|p| p.published && p.repos.contains_key(repo))
        .collect();
    mine.sort_by(|a, b| a.title.cmp(&b.title));
    mine
}

/// Write `path`, refusing a symlink: a cloned repo's README or post could point anywhere.
fn write_regular(path: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(std::io::Error::other("refusing to write through a symlink"));
    }
    std::fs::write(path, text)
}

fn fail_with(json: bool, msg: &str) -> i32 {
    fail_json(json, "blog", "blog_error", msg)
}

fn list(cfg: &Config, repo: Option<&str>, json: bool) -> i32 {
    let posts = match posts(cfg) {
        Ok(p) => p,
        Err(e) => return fail_with(json, &e),
    };
    let rows: Vec<&Post> = posts
        .iter()
        .filter(|p| !p.repos.is_empty())
        .filter(|p| repo.is_none_or(|r| p.repos.contains_key(r)))
        .collect();
    if json {
        json_ok("blog", serde_json::json!({ "posts": rows }));
        return 0;
    }
    if rows.is_empty() {
        println!("No posts document {}.", repo.unwrap_or("any repo"));
        return 0;
    }
    for p in rows {
        let repos: Vec<String> = p.repos.iter().map(|(r, s)| format!("{r}@{s}")).collect();
        let draft = if p.published { "" } else { " (draft)" };
        println!("{:<44} {}{draft}", p.slug, repos.join(" "));
    }
    0
}

#[derive(serde::Serialize)]
pub(crate) struct Drift {
    pub(crate) repo: String,
    /// `post` (commits since the recorded one), `unknown-sha`, or `readme`.
    pub(crate) kind: &'static str,
    pub(crate) slug: Option<String>,
    pub(crate) sha: Option<String>,
    /// The post is not published yet.
    pub(crate) draft: bool,
    pub(crate) commits: Vec<String>,
}

/// Everything that has drifted, for `stale` and `workspan next`.
pub(crate) fn drift(cfg: &Config, only: Option<&str>) -> Result<Vec<Drift>, String> {
    let posts = posts(cfg)?;
    let mut repos: Vec<&str> = posts
        .iter()
        .flat_map(|p| p.repos.keys().map(String::as_str))
        .filter(|r| only.is_none_or(|o| o == *r))
        .collect();
    repos.sort_unstable();
    repos.dedup();
    let mut out = Vec::new();
    for name in repos {
        let Some(info) = find_repo(cfg, name) else {
            continue;
        };
        let Some(tip) = tip(&info.git_dir, &info.default_branch) else {
            continue;
        };
        for p in posts.iter().filter(|p| p.repos.contains_key(name)) {
            let sha = &p.repos[name];
            let known = !sha.is_empty()
                && git(&info.git_dir, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_some();
            let commits: Vec<String> = if known {
                git(&info.git_dir, &["log", "--no-merges", "--format=%h %s", &format!("{sha}..{tip}")])
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| blog::is_user_facing(l.split_once(' ').map_or("", |(_, s)| s)))
                    .map(str::to_string)
                    .collect()
            } else {
                Vec::new()
            };
            if known && commits.is_empty() {
                continue;
            }
            out.push(Drift {
                repo: name.to_string(),
                kind: if known { "post" } else { "unknown-sha" },
                slug: Some(p.slug.clone()),
                sha: Some(sha.clone()),
                draft: !p.published,
                commits,
            });
        }
        let readme = git(&info.git_dir, &["show", &format!("{tip}:README.md")]).unwrap_or_default();
        if let Some(current) = blog::current_block(&readme) {
            if current != blog::render_block(&cfg.blog, &documenting(&posts, name)) {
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
    }
    Ok(out)
}

fn stale(cfg: &Config, repo: Option<&str>, json: bool) -> i32 {
    let rows = match drift(cfg, repo) {
        Ok(r) => r,
        Err(e) => return fail_with(json, &e),
    };
    if json {
        json_ok("blog", serde_json::json!({ "stale": rows }));
        return 0;
    }
    if rows.is_empty() {
        println!("Every post is current with its repos.");
        return 0;
    }
    for d in &rows {
        match d.kind {
            "readme" => println!(
                "{YELLOW}{}{NC}: README block is out of date — run `workspan blog readme` there",
                d.repo
            ),
            "unknown-sha" => println!(
                "{YELLOW}{}{NC} {}: recorded commit `{}` is not in the repo — `workspan blog mark` it",
                d.repo,
                d.slug.as_deref().unwrap_or(""),
                d.sha.as_deref().unwrap_or("")
            ),
            _ => {
                println!(
                    "{YELLOW}{}{NC} {}{}: {} user-facing commit(s) since {}",
                    d.repo,
                    d.slug.as_deref().unwrap_or(""),
                    if d.draft { " (draft)" } else { "" },
                    d.commits.len(),
                    d.sha.as_deref().unwrap_or("")
                );
                for c in d.commits.iter().take(5) {
                    println!("    {c}");
                }
            }
        }
    }
    0
}

/// The toplevel of the worktree you are in and the inventory name of its repo.
fn here(cfg: &Config) -> Option<(PathBuf, String)> {
    let cwd = std::env::current_dir().ok()?;
    let top = PathBuf::from(git(&cwd, &["rev-parse", "--show-toplevel"])?.trim());
    let common = git(&cwd, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let common = std::fs::canonicalize(common.trim()).ok()?;
    let name = bn_core::repos::inventory(cfg)
        .into_iter()
        .find(|r| std::fs::canonicalize(&r.git_dir).ok().as_ref() == Some(&common))?
        .repo;
    Some((top, name))
}

/// The last commit on `tip` by the end of `date`, else the first one; `tip` itself with no date.
fn commit_as_of(git_dir: &Path, tip: &str, date: Option<&str>) -> Option<String> {
    let Some(date) = date else {
        return Some(tip.to_string());
    };
    let before = format!("--before={date} 23:59:59");
    git(git_dir, &["rev-list", "-1", &before, tip])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            git(git_dir, &["rev-list", "--max-parents=0", tip])
                .and_then(|s| s.lines().last().map(str::to_string))
        })
}

fn mark(cfg: &Config, slug: &str, repos: &[String], as_of: Option<&str>, json: bool) -> i32 {
    let Some((top, _)) = here(cfg).filter(|(_, n)| *n == cfg.blog.repo) else {
        return fail_with(json, &format!("run inside a worktree of `{}`", cfg.blog.repo));
    };
    let dir = top.join(&cfg.blog.posts_dir);
    let found = std::fs::read_dir(&dir).ok().and_then(|it| {
        it.flatten().find_map(|e| {
            let file = e.file_name().to_string_lossy().to_string();
            let text = std::fs::read_to_string(e.path()).ok()?;
            let post = blog::parse_post(&file, &text)?;
            (post.slug == slug).then_some((e.path(), text, post))
        })
    });
    let Some((path, mut text, post)) = found else {
        return fail_with(json, &format!("no post with slug `{slug}` in {}", dir.display()));
    };
    let targets: Vec<String> = if repos.is_empty() {
        post.repos.keys().cloned().collect()
    } else {
        repos.to_vec()
    };
    if targets.is_empty() {
        return fail_with(json, &format!("`{slug}` lists no repos; name one with --repo"));
    }
    let mut stamped = serde_json::Map::new();
    for r in &targets {
        let Some(info) = find_repo(cfg, r) else {
            return fail_with(json, &format!("repo `{r}` is not cloned"));
        };
        let Some(sha) = tip(&info.git_dir, &info.default_branch)
            .and_then(|t| commit_as_of(&info.git_dir, &t, as_of))
            .and_then(|c| git(&info.git_dir, &["rev-parse", "--short=7", &c]))
        else {
            return fail_with(json, &format!("repo `{r}` has no `{}`", info.default_branch));
        };
        let sha = sha.trim().to_string();
        text = blog::set_repo_sha(&text, r, &sha).unwrap_or(text);
        stamped.insert(r.clone(), sha.into());
    }
    if let Err(e) = write_regular(&path, &text) {
        return fail_with(json, &format!("write {}: {e}", path.display()));
    }
    if json {
        json_ok("blog", serde_json::json!({ "slug": slug, "file": path, "repos": stamped }));
    } else {
        let list: Vec<String> = stamped.iter().map(|(r, s)| format!("{r}@{}", s.as_str().unwrap_or(""))).collect();
        println!("{slug}: {}", list.join(" "));
    }
    0
}

fn readme(cfg: &Config, check: bool, json: bool) -> i32 {
    let Some((top, name)) = here(cfg) else {
        return fail_with(json, "run inside a worktree of a cloned repo");
    };
    let posts = match posts(cfg) {
        Ok(p) => p,
        Err(e) => return fail_with(json, &e),
    };
    let mine = documenting(&posts, &name);
    let path = top.join("README.md");
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let block = blog::render_block(&cfg.blog, &mine);
    let new = blog::splice_block(&old, &block);
    let current = new == old;
    if !check && !current {
        if let Err(e) = write_regular(&path, &new) {
            return fail_with(json, &format!("write {}: {e}", path.display()));
        }
    }
    if json {
        json_ok(
            "blog",
            serde_json::json!({ "repo": name, "readme": path, "posts": mine.len(), "current": current }),
        );
    } else if current {
        println!("{name}: README links {} post(s), up to date.", mine.len());
    } else if check {
        println!("{name}: README block is out of date ({} post(s)).", mine.len());
    } else {
        println!("{name}: wrote {} post link(s) to {}.", mine.len(), path.display());
    }
    i32::from(check && !current)
}

/// Fetch the blog and every repo a post links, so a merge minutes ago counts. Best effort: an
/// offline machine still checks against what it last fetched.
fn fetch_linked(cfg: &Config) {
    let mut names: Vec<String> = posts(cfg)
        .unwrap_or_default()
        .into_iter()
        .flat_map(|p| p.repos.into_keys())
        .collect();
    names.push(cfg.blog.repo.clone());
    names.sort_unstable();
    names.dedup();
    for name in names {
        if let Some(info) = find_repo(cfg, &name) {
            let _ = git(&info.git_dir, &["fetch", "-q", "origin"]);
        }
    }
}

/// The `blog-stale` job: one attention item per repo whose posts or README have drifted, keyed by
/// repo so a rerun updates rather than duplicates, and acked once the repo is current again.
pub(crate) fn job_blog_stale(cfg: &Config, _ctx: Option<&Resolved>) -> i32 {
    use bn_core::clock::Clock;
    fetch_linked(cfg);
    let rows = match drift(cfg, None) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("blog-stale: {e}");
            return 1;
        }
    };
    let mut by_repo: std::collections::BTreeMap<&str, Vec<&Drift>> = Default::default();
    for d in &rows {
        by_repo.entry(d.repo.as_str()).or_default().push(d);
    }
    let items: Vec<bn_core::attention::IngestItem> = by_repo
        .iter()
        .filter_map(|(repo, ds)| {
            let posts = ds.iter().filter(|d| d.kind != "readme").count();
            let readme = ds.iter().any(|d| d.kind == "readme");
            let title = match (posts, readme) {
                (0, _) => format!("{repo}: README blog links out of date"),
                (n, false) => format!("{repo}: {n} blog post(s) behind the code"),
                (n, true) => format!("{repo}: {n} blog post(s) and README links behind the code"),
            };
            let detail = ds
                .iter()
                .map(|d| match d.kind {
                    "readme" => format!("README: run `workspan blog readme` in {repo}"),
                    _ => format!(
                        "{}: {} commit(s) since {}",
                        d.slug.as_deref().unwrap_or(""),
                        d.commits.len(),
                        d.sha.as_deref().unwrap_or("")
                    ),
                })
                .chain(std::iter::once(format!(
                    "Refresh with the blog-refresh skill: `workspan blog stale --repo {repo}`"
                )))
                .collect::<Vec<_>>()
                .join("\n");
            serde_json::from_value(serde_json::json!({
                "title": title,
                "key": repo,
                "repo": if posts > 0 { cfg.blog.repo.as_str() } else { repo },
                "detail": detail,
            }))
            .ok()
        })
        .collect();
    let today = bn_core::clock::RealClock.today();
    match bn_core::attention::ingest(&items, "blog-stale", "info", true, &today) {
        Ok(out) => {
            println!(
                "blog-stale: {} raised, {} unchanged, {} resolved",
                out.raised, out.skipped, out.resolved
            );
            0
        }
        Err(e) => {
            eprintln!("blog-stale: {e}");
            1
        }
    }
}

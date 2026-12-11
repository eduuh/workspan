use super::{find_repo, git, parse_post, set_repo_paths, set_repo_sha, tip, validate_paths};
use crate::resolver::Config;
use std::path::Path;

#[derive(Debug, serde::Serialize)]
pub struct Tracked {
    pub slug: String,
    pub repo: String,
    pub commit: String,
    pub file: std::path::PathBuf,
}

/// Update only tracking metadata in a local blog worktree, never the post body or publication.
pub fn track(
    cfg: &Config,
    worktree: &Path,
    slug: &str,
    repo: &str,
    reviewed_commit: &str,
    paths: Option<&[String]>,
) -> Result<Tracked, String> {
    if let Some(paths) = paths {
        validate_paths(paths)?;
    }
    if repo.is_empty()
        || !repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return Err("invalid repo name".into());
    }
    if reviewed_commit.len() < 7 || !reviewed_commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(
            "reviewed_commit must be the commit SHA actually checked (at least 7 hex digits)"
                .into(),
        );
    }
    let info = find_repo(cfg, repo).ok_or_else(|| format!("repo `{repo}` is not cloned"))?;
    let commit = git(
        &info.git_dir,
        &[
            "rev-parse",
            "--verify",
            &format!("{reviewed_commit}^{{commit}}"),
        ],
    )
    .ok_or_else(|| format!("unknown reviewed commit `{reviewed_commit}`"))?
    .trim()
    .to_string();
    let branch = tip(&info.git_dir, &info.default_branch)
        .ok_or_else(|| format!("repo `{repo}` has no default-branch tip"))?;
    if git(
        &info.git_dir,
        &["merge-base", "--is-ancestor", &commit, &branch],
    )
    .is_none()
    {
        return Err("reviewed commit is not on the repo's default branch".into());
    }
    let (file, text, _) = local_post(cfg, worktree, slug)?;
    let mut updated = set_repo_sha(&text, repo, &commit)
        .ok_or_else(|| "cannot update post tracking".to_string())?;
    if let Some(paths) = paths {
        updated = set_repo_paths(&updated, repo, paths)
            .ok_or_else(|| "cannot update post coverage".to_string())?;
    }
    std::fs::write(&file, updated).map_err(|e| e.to_string())?;
    Ok(Tracked {
        slug: slug.into(),
        repo: repo.into(),
        commit,
        file,
    })
}

pub fn local_post(
    cfg: &Config,
    worktree: &Path,
    slug: &str,
) -> Result<(std::path::PathBuf, String, super::Post), String> {
    let top = git(worktree, &["rev-parse", "--show-toplevel"])
        .ok_or_else(|| "not a git worktree".to_string())?;
    let root = Path::new(top.trim())
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let dir = root
        .join(&cfg.blog.posts_dir)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !dir.starts_with(&root) || dir == root {
        return Err("blog posts directory must be inside the blog worktree".into());
    }
    let files = git(
        &root,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            &cfg.blog.posts_dir,
        ],
    )
    .ok_or_else(|| "cannot list local blog posts".to_string())?;
    let mut found = None;
    for file in files
        .split('\0')
        .filter(|f| f.ends_with(".md") || f.ends_with(".mdx"))
    {
        let path = root.join(file);
        let resolved = path.canonicalize().map_err(|e| e.to_string())?;
        if !resolved.starts_with(&dir)
            || resolved != path
            || !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
        {
            return Err(format!(
                "refusing blog path outside the posts directory or through a symlink: {file}"
            ));
        }
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let relative = path.strip_prefix(&dir).map_err(|e| e.to_string())?;
        if let Some(post) =
            parse_post(&relative.to_string_lossy(), &text).filter(|p| p.slug == slug)
        {
            if found.is_some() {
                return Err(format!("more than one local post has slug `{slug}`"));
            }
            found = Some((path, text, post));
        }
    }
    found.ok_or_else(|| format!("no local post with slug `{slug}`"))
}

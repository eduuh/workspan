//! `workspan forge projects`: one Forge project goal per cloned repo whose owner is listed in
//! `[tasks] forge_project_owners`, under the top-level `Projects` goal when there is one.

use std::io;

use serde::Serialize;

use super::client::GoalRow;
use super::mapping;
use crate::resolver::Config;

/// A repo that has no project goal yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Missing {
    pub repo: String,
    pub repo_url: String,
}

/// What `ensure` found and did.
#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub missing: Vec<Missing>,
    pub created: Vec<String>,
}

/// The `(name, remote)` repos owned by one of `owners` that no goal claims as home.
fn missing(repos: &[(String, String)], goals: &[GoalRow], owners: &[String]) -> Vec<Missing> {
    repos
        .iter()
        .filter_map(|(name, remote)| {
            let slug = mapping::repo_slug(remote)?;
            let owner = slug.split('/').next()?;
            owners
                .iter()
                .any(|o| o.eq_ignore_ascii_case(owner))
                .then_some(())?;
            mapping::repo_goal(goals, &slug).is_none().then(|| Missing {
                repo: name.clone(),
                repo_url: format!("https://github.com/{slug}"),
            })
        })
        .collect()
}

/// List the missing project goals and, unless `dry_run`, create them.
pub fn ensure(cfg: &Config, dry_run: bool) -> io::Result<Report> {
    if cfg.tasks_forge_project_owners.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "set [tasks] forge_project_owners (e.g. [\"eduuh\"]) to choose whose repos get a project goal",
        ));
    }
    let (token, _) = super::resolve_token()?;
    let api = super::session::api_for(&cfg.tasks_forge_url, &token);
    let goals = api.get_goals()?;
    let repos: Vec<(String, String)> = crate::repos::inventory(cfg)
        .into_iter()
        .filter_map(|r| Some((r.repo, r.remote?)))
        .collect();
    let mut report = Report {
        missing: missing(&repos, &goals, &cfg.tasks_forge_project_owners),
        created: Vec::new(),
    };
    if dry_run {
        return Ok(report);
    }
    let parent = goals
        .iter()
        .find(|g| g.parent_goal_id.is_none() && g.name.trim().eq_ignore_ascii_case("projects"))
        .map(|g| g.id.as_str());
    for m in &report.missing {
        report
            .created
            .push(api.create_project_goal(&m.repo, parent, &m.repo_url)?);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_owned_repos_without_a_home_goal_are_missing() {
        let goal = |id: &str, name: &str, url: &str| GoalRow {
            id: id.into(),
            name: name.into(),
            repo_url: Some(url.into()),
            ..GoalRow::default()
        };
        let goals = vec![
            goal("g1", "nvim", "https://github.com/eduuh/nvim"),
            goal("g2", "Sokoni POS", "https://github.com/eduuh/wira360"),
            goal("g3", "Forge", "https://github.com/eduuh/wira360"),
        ];
        let repos = [
            ("nvim", "https://github.com/eduuh/nvim.git"),
            ("wira360", "git@github.com:eduuh/wira360.git"),
            ("keyflow", "https://github.com/eduuh/keyflow.git"),
            ("1JS", "https://github.com/microsoft/1JS.git"),
        ]
        .map(|(n, r)| (n.to_string(), r.to_string()));
        let names: Vec<_> = missing(&repos, &goals, &["eduuh".into()])
            .into_iter()
            .map(|m| m.repo)
            .collect();
        assert_eq!(names, ["wira360", "keyflow"]);
    }
}

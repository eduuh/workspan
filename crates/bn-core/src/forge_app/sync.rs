use std::collections::{HashMap, HashSet};
use std::io;

use serde::Serialize;

use super::client::{BnTaskRow, ForgeApi, SyncTask};
use super::mapping;
use crate::resolver::Config;
use crate::task_store::{FileTaskStore, TaskProviderKind, TaskStore};
use crate::todo::{Task, TodoFile, Token};

#[derive(Debug, Default, Serialize)]
pub struct SyncReport {
    pub uploaded: usize,
    pub downloaded: usize,
    pub conflicts: usize,
    pub failures: Vec<String>,
}

pub fn run(cfg: &Config, goal: Option<&str>) -> io::Result<SyncReport> {
    if cfg.tasks_provider == TaskProviderKind::ForgeApp {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "local todo sync requires [tasks] provider = \"forge-sync\" (or \"file\"), not \"forge\"",
        ));
    }
    let (token, _) = super::resolve_token()?;
    let api = super::session::api_for(&cfg.tasks_forge_url, &token);
    let store = FileTaskStore::new(cfg.tasks_file());
    let _lock = store.lock();
    let mut file = store.load()?;
    for task in file.tasks_mut() {
        task.ensure_uid();
    }
    // Persist identities before a request can create an activity and lose its response.
    store.save(&file)?;
    let report = reconcile(
        api.as_ref(),
        &mut file,
        goal.or(cfg.tasks_forge_goal.as_deref()),
        &cfg.tasks_forge_url,
        &cfg.tasks_forge_routing,
    )?;
    store.save(&file)?;
    Ok(report)
}

fn list_all(api: &dyn ForgeApi) -> io::Result<Vec<BnTaskRow>> {
    let mut rows = Vec::new();
    let mut cursor = None;
    let mut seen = HashSet::new();
    loop {
        let page = api.list_sync_tasks(cursor.as_deref())?;
        rows.extend(page.items);
        match page.next_cursor {
            Some(next) if !next.is_empty() && seen.insert(next.clone()) => cursor = Some(next),
            Some(_) => {
                return Err(io::Error::other(
                    "Forge sync returned a repeated or empty cursor",
                ))
            }
            None => return Ok(rows),
        }
    }
}

fn row_uid(row: &BnTaskRow) -> &str {
    row.agent_meta
        .get("uid")
        .filter(|uid| !uid.trim().is_empty())
        .map(String::as_str)
        .unwrap_or(&row.id)
}

fn reconcile(
    api: &dyn ForgeApi,
    file: &mut TodoFile,
    goal: Option<&str>,
    endpoint: &str,
    routing: &mapping::Routing,
) -> io::Result<SyncReport> {
    let rows = list_all(api)?;
    let mut by_uid = HashMap::new();
    let mut by_id = HashMap::new();
    for row in &rows {
        if by_uid.insert(row_uid(row), row).is_some()
            || by_id.insert(row.id.as_str(), row).is_some()
        {
            return Err(io::Error::other(
                "Forge sync returned duplicate task identities",
            ));
        }
    }
    let endpoint = digest(endpoint.trim());
    let mut matched = HashSet::new();
    let mut report = SyncReport::default();
    let mut goals = None;
    let mut dropped = HashSet::new();
    for task in file.tasks() {
        if task
            .meta("forge-endpoint")
            .is_some_and(|saved| saved != endpoint)
        {
            return Err(io::Error::other(format!(
                "{} belongs to another Forge endpoint; it was left unchanged",
                task.id().unwrap_or("(no id)")
            )));
        }
    }
    for task in file.tasks_mut() {
        let remote = task
            .uid()
            .and_then(|uid| by_uid.get(uid).copied())
            .or_else(|| activity_id(task).and_then(|id| by_id.get(id).copied()));
        if let Some(row) = remote {
            matched.insert(row.id.clone());
            if !has_repo(row) && from_forge(task) {
                dropped.insert(row.id.clone());
                continue;
            }
            let version = task
                .meta("forge-version")
                .and_then(|v| v.parse::<i64>().ok());
            if version != Some(row.version) {
                if task
                    .meta("forge-hash")
                    .is_some_and(|hash| hash != fingerprint(task))
                {
                    report.conflicts += 1;
                }
                adopt(task, row, &endpoint, routing);
                report.downloaded += 1;
                continue;
            }
            if task.meta("forge-hash") == Some(fingerprint(task).as_str()) {
                continue;
            }
        }
        let result = push(api, task, remote, goal, &mut goals, routing);
        match result {
            Ok(result) => {
                matched.insert(result.activity.id.clone());
                if result.applied {
                    report.uploaded += 1;
                } else {
                    report.conflicts += 1;
                    report.downloaded += 1;
                }
                adopt(task, &result.activity, &endpoint, routing);
            }
            Err(error) => report
                .failures
                .push(format!("{}: {error}", task.id().unwrap_or("(no id)"))),
        }
    }
    file.retain_tasks(|task| !activity_id(task).is_some_and(|id| dropped.contains(id)));
    for row in rows {
        if matched.contains(&row.id) || !has_repo(&row) {
            continue;
        }
        let mut task = Task::default();
        task.set_meta_raw("id", &file.next_id());
        adopt(&mut task, &row, &endpoint, routing);
        file.push_task(task);
        report.downloaded += 1;
    }
    Ok(report)
}

fn push(
    api: &dyn ForgeApi,
    task: &Task,
    remote: Option<&BnTaskRow>,
    default_goal: Option<&str>,
    goals: &mut Option<Vec<super::client::GoalRow>>,
    routing: &mapping::Routing,
) -> io::Result<super::client::SyncTaskResult> {
    let uid = task
        .uid()
        .ok_or_else(|| io::Error::other("task has no durable uid"))?;
    let bound = task
        .meta("goal")
        .or_else(|| remote.map(|row| row.goal_id.as_str()))
        .or_else(|| routing.area_goal(task));
    let goal = match bound {
        Some(goal) => goal.to_string(),
        None => {
            if goals.is_none() {
                *goals = Some(api.get_goals()?);
            }
            let goals = goals.as_deref().unwrap_or_default();
            task.meta("repo")
                .and_then(|repo| mapping::repo_goal(goals, &routing.repo(repo)))
                .map(|g| g.id.as_str())
                .or(default_goal)
                .or_else(|| mapping::inbox_goal(goals).map(|g| g.id.as_str()))
                .map(str::to_string)
                .ok_or_else(|| {
                    io::Error::other(
                        "no matching Forge goal; set goal:<id>, --goal <id>, or [tasks] forge_goal",
                    )
                })?
        }
    };
    let mut state = sync_state(task);
    if let Some(row) = remote {
        let normalized = mapping::state_of(&mapped_task(row, ""));
        if state.title == normalized.title {
            state.title = row.title.clone();
        }
        for (key, value) in &mut state.meta {
            if normalized.meta.get(key) == Some(value) {
                if let Some(raw) = row.agent_meta.get(key) {
                    *value = raw.clone();
                }
            }
        }
    }
    let remove = task
        .meta("forge-keys")
        .into_iter()
        .flat_map(|keys| keys.split(','))
        .filter(|key| !key.is_empty() && !state.meta.contains_key(*key))
        .map(str::to_string)
        .collect();
    api.sync_bn_task(&SyncTask {
        uid: uid.to_string(),
        goal_id: goal,
        title: state.title,
        priority: state.priority.to_string(),
        due_date: state.due,
        status: state.lifecycle.status(),
        meta: state.meta,
        remove,
        id: remote
            .map(|row| row.id.clone())
            .or_else(|| activity_id(task).map(str::to_string)),
        expected_version: task.meta("forge-version").and_then(|v| v.parse().ok()),
        created_at: remote
            .is_none()
            .then(|| {
                task.created
                    .as_deref()
                    .map(|date| format!("{date}T00:00:00Z"))
            })
            .flatten(),
        completed_at: remote
            .is_none_or(|row| !row.is_completed)
            .then(|| {
                task.completion
                    .as_deref()
                    .filter(|_| task.done)
                    .map(|date| format!("{date}T00:00:00Z"))
            })
            .flatten(),
    })
}

/// Only work under a goal with a repository comes down; family and personal goals stay in Forge.
fn has_repo(row: &BnTaskRow) -> bool {
    row.goal_repo_url
        .as_deref()
        .is_some_and(|url| !url.trim().is_empty())
}

/// A task that Forge made and sync pulled down, as opposed to one made locally.
fn from_forge(task: &Task) -> bool {
    task.meta("src")
        .is_some_and(|src| src.starts_with(mapping::SRC_PREFIX))
}

fn activity_id(task: &Task) -> Option<&str> {
    task.meta("forge-id").or_else(|| mapping::forge_id(task))
}

fn mapped_task(row: &BnTaskRow, id: &str) -> Task {
    let mut row = row.clone();
    row.goal_repo_url = None;
    mapping::task_from_row(&row, id, &crate::util::today())
}

fn adopt(task: &mut Task, row: &BnTaskRow, endpoint: &str, routing: &mapping::Routing) {
    let id = task.id().unwrap_or_default().to_string();
    let uid = task.uid().map(str::to_string);
    let source = row
        .agent_meta
        .get("origin")
        .and_then(|source| mapping::meta_value(source));
    let title_tokens = (mapping::state_of(task).title == row.title).then(|| {
        task.desc
            .iter()
            .filter(|token| {
                !matches!(token, Token::Meta(..))
                    && !matches!(token, Token::Context(context) if context == "wip")
            })
            .cloned()
            .collect::<Vec<_>>()
    });
    *task = mapped_task(row, &id);
    if let Some(mut tokens) = title_tokens {
        tokens.extend(
            task.desc
                .drain(..)
                .filter(|token| !matches!(token, Token::Word(_))),
        );
        task.desc = tokens;
    }
    if let Some(uid) = uid {
        task.set_meta_raw("uid", &uid);
    }
    if let Some(source) = source {
        task.set_meta_raw("src", &source);
    }
    task.desc
        .retain(|token| !matches!(token, Token::Meta(key, _) if key == "origin"));
    task.set_meta_raw("forge-id", &row.id);
    if row.priority.eq_ignore_ascii_case("low") {
        task.priority = Some('D');
    }
    task.set_meta_raw("goal", &row.goal_id);
    if let Some(area) = routing.area_of(&row.goal_id) {
        task.set_meta_raw("area", area);
    }
    task.set_meta_raw("forge-version", &row.version.to_string());
    task.set_meta_raw("forge-endpoint", endpoint);
    let state = sync_state(task);
    task.set_meta_raw(
        "forge-keys",
        &state.meta.keys().cloned().collect::<Vec<_>>().join(","),
    );
    task.set_meta_raw("forge-hash", &fingerprint(task));
    task.touch();
}

fn fingerprint(task: &Task) -> String {
    let state = sync_state(task);
    digest(
        &serde_json::json!({
            "title": state.title,
            "priority": state.priority,
            "due": state.due,
            "status": state.lifecycle.status().word(),
            "meta": state.meta,
            "goal": task.meta("goal"),
        })
        .to_string(),
    )
}

fn sync_state(task: &Task) -> mapping::TaskState {
    let mut state = mapping::state_of(task);
    state.meta.remove("id");
    state.meta.remove("goal");
    state.meta.remove("origin");
    if let Some(source) = task
        .meta("src")
        .filter(|source| !source.starts_with(mapping::SRC_PREFIX))
    {
        state.meta.insert("origin".into(), source.into());
    }
    state
}

fn digest(text: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, text.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests;

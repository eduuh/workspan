//! The MCP server: commands, references, blog reviews and durable links, plus prompts from every skill
//! tier. Deliberately narrower than the CLI: cross-branch, whole-person, and explicit repo/branch
//! targeting stay in `workspan` so an MCP-connected agent cannot discover or act on unrelated sessions.
//! `workspan_repos` is the one cross-repo view: it reads which repos are cloned, and acts on none.
//!
//! The *tool* surface is what enforces that narrowness. Prompts are inert text — serving one only
//! puts a workflow's instructions in front of the agent, and every action it then takes still goes
//! through the same scoped tools. So the prompt list is not a security boundary and is no longer
//! filtered: an allowlist here only hid skills from discovery while `workspan skills` listed them all.

use std::path::PathBuf;

use bn_core::links;
use bn_core::resolver::{self, Config, Resolved};
use bn_core::util::today;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, GetPromptRequestParams, GetPromptResult, Implementation, ListPromptsResult,
    PaginatedRequestParams, PromptMessage, PromptMessageRole, ServerCapabilities, ServerInfo,
};
use rmcp::service::RequestContext;
use rmcp::{tool, tool_handler, tool_router, ErrorData, RoleServer, ServerHandler};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use bn_core::skills::{load_skill_set, Skill};

#[cfg(test)]
mod tests;

pub struct BnServer {
    cfg: Config,
    /// Fixed launch directory. Resolve its current branch per call, never from request data.
    worktree: PathBuf,
    /// Ordered skill source directories (low->high precedence) the MCP prompts are
    /// loaded from. Re-scanned on each prompt list/get so newly added skill files appear without
    /// restarting the server.
    skill_dirs: Vec<PathBuf>,
    /// Serializes reference and link read-modify-write operations within this server.
    write_lock: std::sync::Mutex<()>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LinksSearchArgs {
    /// Words to find in a link's name, tags or URL (case-insensitive). Omit to list by rank.
    #[serde(default)]
    query: Option<String>,
    /// Only links carrying this tag.
    #[serde(default)]
    tag: Option<String>,
    /// Most links to return (default 20).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LinksAddArgs {
    /// The http(s) URL to store. Anything else is rejected — a stored link is handed straight
    /// to a browser.
    url: String,
    /// Broad category this working link fills. Must be in the configured link vocabulary.
    category: String,
    /// What to call it in the picker. Omit and it becomes the host plus the last path segment.
    #[serde(default)]
    name: Option<String>,
    /// Optional topic tags beyond the required category. Unlisted tags are kept, not rejected.
    #[serde(default)]
    tags: Vec<String>,
    /// Repository this link belongs to. Omit to use this worktree's repo; pass "" for none.
    #[serde(default)]
    repo: Option<String>,
    /// Hide the link from listings after this long: "7d", "2w", or a day count. For incident
    /// bridges and one-off meeting links. Omit for a link that stays.
    #[serde(default)]
    ttl: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RefArgs {
    /// Reference to read in full (fuzzy/prefix match, e.g. `build-and-run` or
    /// `architecture/runtime-concepts`). Omit to get the index instead: every reference's name
    /// and one-line summary, which is the cheap call — read a body only once you know you need it.
    #[serde(default)]
    name: Option<String>,
    /// Which store: `repo` (this repo's reference notes), `global` (my coding standards), or
    /// `all` (both). Defaults to `all`.
    #[serde(default)]
    scope: Option<String>,
    /// Read only this `## ` section of the named reference (e.g. `gotchas`), not the whole body.
    /// `name#section` works too.
    #[serde(default)]
    section: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RefAppendArgs {
    /// Reference note to write to, in this repo's store. Created from a template if it doesn't
    /// exist yet.
    name: String,
    /// The fact, as one line. Include where it came from and when you checked it, e.g.
    /// `(src: web/.nvmrc, 2026-09-03)` or `(observed, 2026-09-03)`.
    text: String,
    /// Section heading to append under: `facts` (default), `gotchas`, or any other.
    #[serde(default)]
    section: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CmdArgs {
    /// The command to run. Omit to list every command in scope with its description and usage.
    #[serde(default)]
    name: Option<String>,
    /// Arguments passed to the script as `$1`, `$2`, ...
    #[serde(default)]
    args: Vec<String>,
    /// Kill the command after this many seconds (default 120, max 600).
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BlogArgs {
    /// Maximum topic candidates, 1..20 (default 10).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BlogTrackArgs {
    slug: String,
    /// Repo documented by the post.
    repo: String,
    /// Commit SHA actually checked by the author, not an unchecked current tip.
    reviewed_commit: String,
    /// Literal repo-relative files/directories. Omit to keep existing coverage;
    /// an empty list restores repo-wide coverage.
    #[serde(default)]
    paths: Option<Vec<String>>,
}

#[tool_router]
impl BnServer {
    pub fn new(cfg: Config, worktree: PathBuf, skill_dirs: Vec<PathBuf>) -> Self {
        Self {
            cfg,
            worktree,
            skill_dirs,
            write_lock: std::sync::Mutex::new(()),
        }
    }

    /// The repo-scoped tool surface and read-only repo inventory.
    fn all_tools() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        Self::tool_router()
    }

    /// Every effective skill, freshly merged from `skill_dirs` (higher tiers override lower ones
    /// by name, so each prompt appears once). Re-read per call, so a newly authored skill shows up
    /// without restarting the server.
    fn skills(&self) -> Result<Vec<Skill>, ErrorData> {
        load_skill_set(&self.skill_dirs)
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))
    }

    /// Resolve the launch worktree's current branch, failing closed outside a git worktree.
    fn resolve(&self) -> Result<Resolved, ErrorData> {
        resolver::resolve(&self.cfg, &self.worktree).map_err(|_| {
            ErrorData::invalid_params(
                "no branch scope -- run `workspan mcp serve` from inside a git worktree",
                None,
            )
        })
    }

    #[tool(
        name = "workspan_repos",
        description = "List every repo cloned on this machine (the bare clones workspan manages): name, git dir, default branch, origin URL, and the default-branch worktree when one exists. Read-only; use it to find a repo's exact name or path before working across repos. Creating a worktree or cloning is not done here: use the workspan CLI (`workspan wt pool get <branch> --repo <repo> --json`, `workspan wt clone <url> --json`) or the orchestrator server's create_worktree and clone_repo."
    )]
    async fn workspan_repos(&self) -> Result<CallToolResult, ErrorData> {
        Ok(CallToolResult::structured(json!({
            "dir": bn_core::repos::bare_dir(&self.cfg),
            "repos": bn_core::repos::inventory(&self.cfg),
        })))
    }

    #[tool(
        name = "workspan_blog",
        description = "Review blogs documenting this launch worktree's repo: linked posts/drafts, posts needing review with relevant commits, and evidence-backed new-topic candidates from uncovered files. Read-only; uses locally available default-branch history (latest 100 non-merge commits for suggestions), never fetches, rewrites, stamps, or publishes. Scoped posts track all commits touching their literal files/directories; legacy repo-wide posts retain feature/breaking-commit filtering. A candidate is not proof that a new article is needed."
    )]
    async fn workspan_blog(
        &self,
        Parameters(a): Parameters<BlogArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let repo = self.resolve()?.repo;
        let limit = a.limit.unwrap_or(10);
        if !(1..=20).contains(&limit) {
            return Err(ErrorData::invalid_params("limit must be 1..20", None));
        }
        let report = bn_core::blog::review(&self.cfg, &repo, limit)
            .map_err(|e| ErrorData::invalid_params(e, None))?;
        Ok(CallToolResult::structured(json!(report)))
    }

    #[tool(
        name = "workspan_blog_track",
        description = "Explicitly link or re-stamp an existing local blog post after user-approved review, with the repo commit actually checked and optional literal file/directory coverage. Only available when launched inside the configured blog repo. Writes frontmatter in this launch worktree only; never writes article bodies, commits, pushes, or publishes. Omitted paths preserve coverage; [] restores repo-wide coverage. Tracking becomes visible to review tools once merged into the configured blog branch."
    )]
    async fn workspan_blog_track(
        &self,
        Parameters(a): Parameters<BlogTrackArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if self.resolve()?.repo != self.cfg.blog.repo {
            return Err(ErrorData::invalid_params(
                "launch from a worktree of the configured blog repo to update tracking",
                None,
            ));
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let tracked = bn_core::blog::track(
            &self.cfg,
            &self.worktree,
            &a.slug,
            &a.repo,
            &a.reviewed_commit,
            a.paths.as_deref(),
        )
        .map_err(|e| ErrorData::invalid_params(e, None))?;
        Ok(CallToolResult::structured(json!(tracked)))
    }

    #[tool(
        name = "workspan_links_search",
        description = "Search the person-scoped link store before asking the user for a URL they have likely saved. Matches words against each link's name, tags and URL; this repo's links rank first. Read-only, and like workspan_links_add it works even when no branch resolves."
    )]
    async fn workspan_links_search(
        &self,
        Parameters(a): Parameters<LinksSearchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let today = today();
        let items = links::read(&self.cfg);
        let here = self.resolve().ok().map(|c| c.repo);
        let tag = a.tag.map(|t| t.to_lowercase());
        let found: Vec<&links::Link> = links::ranked(&items, here.as_deref(), &today)
            .into_iter()
            .filter(|l| tag.as_ref().is_none_or(|t| l.tags.contains(t)))
            .filter(|l| a.query.as_ref().is_none_or(|q| links::matches_query(l, q)))
            .take(a.limit.unwrap_or(20))
            .collect();
        Ok(CallToolResult::structured(json!({ "items": found })))
    }

    #[tool(
        name = "workspan_links_add",
        description = "Ensure a relevant working URL is saved whenever you encounter or create it: PRs, issues, work items, useful review comments, documentation and dashboards. Call this tool rather than leaving those links only in conversation. A configured category is required; optional tags refine it. Search with workspan_links_search to reuse an existing name and category when useful, but a prior search is not required: saving the same page updates one entry without duplicates. Do not save credentials, secret-bearing URLs, or unrelated browsing links."
    )]
    async fn workspan_links_add(
        &self,
        Parameters(a): Parameters<LinksAddArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // Unlike every other tool here, the store is person-scoped, so a call that cannot
        // resolve a branch still succeeds — it just stores the link without a repo. Refusing to
        // keep a link because of where the client happens to be standing would be the wrong
        // trade for a tool whose whole point is that capture is free.
        // An explicit repo says nothing about a branch; an inherited one brings this
        // worktree's branch with it, so the link heads that branch's note.
        let (repo, branch) = match a.repo.as_deref() {
            Some("") => (None, None),
            Some(r) => (Some(r.to_string()), None),
            None => match self.resolve() {
                Ok(c) => (Some(c.repo), Some(c.branch)),
                Err(_) => (None, None),
            },
        };
        // Checked before anything is stored, so a bad ttl never leaves a link without one.
        let ttl_days = match a.ttl.as_deref() {
            Some(raw) => Some(links::parse_ttl(raw).ok_or_else(|| {
                ErrorData::invalid_params(
                    format!("ttl wants 7d, 2w or a day count, got '{raw}'"),
                    None,
                )
            })?),
            None => None,
        };
        let out = {
            let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
            let vocab = bn_core::resolver::link_tags();
            let category = links::validate_category(&a.category, &vocab)
                .map_err(|e| ErrorData::invalid_params(e.message(), None))?;
            let mut tags = a.tags.clone();
            tags.retain(|tag| !tag.eq_ignore_ascii_case(&category));
            tags.insert(0, category);
            let link = links::add(
                &self.cfg,
                &a.url,
                a.name.as_deref(),
                &tags,
                repo.as_deref(),
                branch.as_deref(),
                &today(),
            )
            .map_err(|e| ErrorData::invalid_params(e.message(), None))?;
            match ttl_days {
                Some(days) => links::set_expiry(&self.cfg, &link.id, &today(), days)
                    .map_err(|e| ErrorData::invalid_params(e.message(), None))?,
                None => link,
            }
        };
        Ok(CallToolResult::structured(serde_json::json!({
            "id": out.id,
            "url": out.url,
            "name": out.name,
            "tags": out.tags,
            "repo": out.repo,
            "expires": out.expires,
        })))
    }

    #[tool(
        name = "workspan_ref",
        description = "Reference docs: this repo's reference notes (what past sessions discovered about it -- how it builds, where the seams are, which failures mislead) and my global coding standards. Call with no name FIRST to get the index -- every note's name and one-line summary, a cheap call -- then call again with a name to read the one document that bears on your task. Prefer this over re-deriving repo knowledge from the code."
    )]
    async fn workspan_ref(
        &self,
        Parameters(a): Parameters<RefArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        use bn_core::references::{self, Scope as RefScope};
        let ctx = self.resolve()?;
        let want = a.scope.as_deref().unwrap_or("all");
        let scopes: Vec<RefScope> = match want {
            "repo" => vec![RefScope::repo(&ctx.repo)],
            "global" => vec![RefScope::Global],
            "all" => vec![RefScope::repo(&ctx.repo), RefScope::Global],
            other => {
                return Err(ErrorData::invalid_params(
                    format!("unknown scope '{other}' -- use repo, global, or all"),
                    None,
                ));
            }
        };

        // With a name: the first scope that has a match wins, so a repo note shadows a global
        // standard of the same name -- the more specific knowledge is the one you asked for.
        if let Some(query) = a.name.as_deref() {
            let (name, inline) = references::split_ref(query);
            let section = a.section.as_deref().or(inline);
            for scope in &scopes {
                if let Some((r, body)) = references::read_in(scope, name) {
                    let sections: Vec<_> = references::sections(&body)
                        .into_iter()
                        .map(
                            |(h, t)| json!({"heading": h, "tokens": bn_core::tokens::estimate(&t)}),
                        )
                        .collect();
                    let body = match section {
                        None => body,
                        Some(sec) => references::section_of(&body, sec).ok_or_else(|| {
                            ErrorData::invalid_params(
                                format!("{} has no section '{sec}' -- see `sections`", r.name),
                                None,
                            )
                        })?,
                    };
                    return Ok(CallToolResult::structured(json!({
                        "scope": scope.label(),
                        "name": r.name,
                        "section": section,
                        "summary": r.summary,
                        "path": r.path.display().to_string(),
                        "tokens": bn_core::tokens::estimate(&body),
                        "sections": sections,
                        "body": body,
                    })));
                }
            }
            return Err(ErrorData::invalid_params(
                format!(
                    "no reference matches '{name}' -- call workspan_ref with no name to see what exists"
                ),
                None,
            ));
        }

        // No name: the index. Names + summaries only, so knowing what exists stays cheap.
        let mut references_out = Vec::new();
        for scope in &scopes {
            for r in references::list_in(scope) {
                // What reading it would cost, so a caller can budget before it asks.
                let tokens = std::fs::read_to_string(&r.path)
                    .map(|b| bn_core::tokens::estimate(&b))
                    .unwrap_or(0);
                references_out.push(json!({
                    "scope": scope.label(),
                    "name": r.name,
                    "summary": r.summary,
                    "tokens": tokens,
                }));
            }
        }
        Ok(CallToolResult::structured(json!({
            "repo": ctx.repo,
            "count": references_out.len(),
            "references": references_out,
        })))
    }

    #[tool(
        name = "workspan_cmd",
        description = "Foreground command runner (run), retained history (runs), project build job setup (setup-workspan), tmux windows (window) and the user's own commands (`cmds/<name>.sh`). Call with no name to list them (name, scope, description, usage). Call with a name and args to run one in this worktree; returns exit_code, stdout and stderr. Prefer a listed command over re-deriving the same steps by hand. Resolved branch -> project -> repo -> global -> built-in; global commands work even when no branch resolves."
    )]
    async fn workspan_cmd(
        &self,
        Parameters(a): Parameters<CmdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        use bn_core::cmds;
        let ctx = resolver::resolve(&self.cfg, &self.worktree).ok();
        let Some(name) = a.name.filter(|n| !n.trim().is_empty()) else {
            return Ok(CallToolResult::structured(json!({
                "commands": cmds::list(&self.cfg, ctx.as_ref()),
            })));
        };
        let Some(cmd) = cmds::find(&self.cfg, ctx.as_ref(), &name) else {
            return Err(ErrorData::invalid_params(
                format!("no command '{name}' -- call workspan_cmd with no name to list them"),
                None,
            ));
        };
        if cfg!(windows) {
            return Err(ErrorData::invalid_params(
                "commands require a POSIX platform; use WSL on Windows",
                None,
            ));
        }
        let timeout = std::time::Duration::from_secs(a.timeout_secs.unwrap_or(120).clamp(1, 600));
        let scope = cmd.scope.label();
        let cwd = self.worktree.clone();
        let out = tokio::task::spawn_blocking(move || {
            cmds::run_for_agent(&cmd, &a.args, &cwd, ctx.as_ref(), timeout)
        })
        .await
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?
        .map_err(|e| ErrorData::internal_error(format!("failed to run {name}: {e}"), None))?;
        Ok(CallToolResult::structured(json!({
            "name": name,
            "scope": scope,
            "exit_code": out.code,
            "timed_out": out.timed_out,
            "stdout": out.stdout,
            "stderr": out.stderr,
        })))
    }

    #[tool(
        name = "workspan_ref_append",
        description = "Record ONE durable fact in this repo's reference notes, as a bullet under a section (facts by default, or gotchas). Use it the moment you learn something that will still be true next month and would save the next session time -- a root cause, a build gotcha, where a subsystem actually lives. Creates the note if it doesn't exist. End the text with its provenance, `(src: <path>, YYYY-MM-DD)` or `(observed, YYYY-MM-DD)`: a fact without it is refused. Returns appended:false when that exact fact is already recorded. Task-specific context belongs in workspan task doc, not here."
    )]
    async fn workspan_ref_append(
        &self,
        Parameters(a): Parameters<RefAppendArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        use bn_core::references::{self, Scope as RefScope};
        let ctx = self.resolve()?;
        if a.text.trim().is_empty() {
            return Err(ErrorData::invalid_params("nothing to record", None));
        }
        let text = references::with_provenance(&a.text, None, false)
            .map_err(|e| ErrorData::invalid_params(e, None))?;
        let scope = RefScope::repo(&ctx.repo);
        let out = {
            let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
            references::append(&scope, &a.name, a.section.as_deref(), &text)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?
        };
        Ok(CallToolResult::structured(json!({
            "scope": scope.label(),
            "name": a.name,
            "heading": out.heading,
            "path": out.path.display().to_string(),
            "appended": out.appended,
        })))
    }
}

#[tool_handler(router = Self::all_tools())]
impl ServerHandler for BnServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("workspan-mcp", env!("CARGO_PKG_VERSION")))
        .with_instructions(
            "Workspan serves repo references, working links, user commands and workflow prompts. \
             Use workspan task doc/task do for task context and execution, workspan plan status/path \
             for plan artifacts, and workspan pipeline for execution state. Entire owns session history. \
             Read workspan_ref without a name for the reference index; append only durable repo facts. \
             Always use workspan_links_add to save relevant URLs encountered or created during work, \
             including PRs and work items; repeated saves update one entry without duplicates. \
             Never store credentials or secret-bearing URLs. Search workspan_links_search to retrieve saved links. \
             workspan_cmd lists and runs configured commands. \
             workspan_repos lists the repos cloned on this machine. \
             workspan_blog reviews this repo's linked posts and proposes new topics; \
             workspan_blog_track updates approved tracking metadata only from a blog worktree. \
             Never treat a stale signal as permission to rewrite or publish."
                .to_string(),
        )
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let prompts = self
            .skills()?
            .iter()
            .map(crate::prompts::to_prompt)
            .collect();
        Ok(ListPromptsResult::with_all_items(prompts))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResult, ErrorData> {
        let skills = self.skills()?;
        let skill = skills
            .iter()
            .find(|s| s.name == request.name)
            .ok_or_else(|| {
                ErrorData::invalid_params(format!("unknown prompt: {}", request.name), None)
            })?;
        let lessons = bn_core::learnings::recent_lessons(&self.cfg, &today());
        let body = skill.render(request.arguments.as_ref())
            + &bn_core::learnings::lessons_section(&lessons, &skill.name);
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(PromptMessageRole::User, body)])
                .with_description(skill.description.clone()),
        )
    }
}

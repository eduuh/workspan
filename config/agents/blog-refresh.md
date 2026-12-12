---
name: blog-refresh
requires_repo: workspan
kind: command
opt_in: true
on_calendar: "*-*-* 07:00:00"
network: true
retry_after: 2h
description: "blog refresh — every morning, each repo whose blog posts drifted from its code gets one agent that refreshes them in a PR to the blog (autonomous; kill switch ~/.bn/blog-refresh.off)"
---
Acts on what the `blog-stale` cron finds. Each repo with posts behind its code gets one agent in
the blog repo, seeded with the `blog-refresh` skill and a checklist of the posts and commits. The
agent opens a PR and never merges it. No `run:` line: the agent resolves to
`jobs/blog-refresh.sh`, which holds the settings and guards.

Opt-in. On the machine that should run it, in its config.toml:

```toml
[agents]
enabled = ["blog-refresh"]
```

Settings go in `~/.config/bn/blog-refresh.env`; see the script header.

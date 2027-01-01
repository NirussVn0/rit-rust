use anyhow::{Context, Result};
#[path = "../first_run.rs"]
mod first_run;
use clap::{Parser, Subcommand};
use rit_core::{DiffChangeId, DiffLineKind, DiffSnapshot, HunkSet, Repository};
use rit_host::transport::{clone_local, fetch_local, push_local};
use rit_ui::{
    ActionKind, ActionOutcome, ActionRequest, DiffHunk, DiffKind, DiffLine, HunkRequest,
    HunkSnapshot, LineRequest, Row, View,
};
use std::{
    cell::{Cell, RefCell},
    env,
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    name = "rit",
    version,
    about = "Native Git-compatible local repository tools (experimental)"
)]
struct Args {
    /// Repository directory, without changing process working directory.
    #[arg(short = 'C', default_value = ".")]
    directory: PathBuf,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Configure the optional Git command mode (interactive first-run setup).
    Setup {
        /// Show the saved setting without changing anything.
        #[arg(long)]
        status: bool,
    },
    Init {
        #[arg(long)]
        bare: bool,
        #[arg(short = 'b', long, default_value = "main")]
        initial_branch: String,
        path: Option<PathBuf>,
    },
    Add {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Restore selected index entries from HEAD without modifying the worktree.
    Unstage {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    Commit {
        #[arg(short, long)]
        message: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        email: Option<String>,
    },
    Status,
    Log,
    /// List local branches or create one at an exact verified commit without checkout.
    Branch {
        name: Option<String>,
        #[arg(long)]
        start: Option<String>,
    },
    /// Inspect switching to an exact local branch, without checkout.
    SwitchPreview {
        target: String,
    },
    /// Preview relation and changed tree paths; never merges or checks out.
    MergePreview {
        selector: String,
        #[arg(long, default_value_t = 1000)]
        limit: usize,
        #[arg(long)]
        tui: bool,
    },
    /// Effective bounded direct refs (read-only).
    Refs {
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Bounded verified history with parent IDs (read-only).
    History {
        selector: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Historical tree metadata only; never checks out files.
    Tree {
        selector: String,
        #[arg(long, default_value_t = 1000)]
        limit: usize,
    },
    /// Inspect a verified regular file in an exact commit (safe text preview by default).
    ShowFile {
        /// Write exact historical bytes to non-terminal stdout only.
        #[arg(long)]
        raw: bool,
        /// Atomically publish verified bytes to a new absolute destination (Linux only).
        #[arg(long, conflicts_with = "raw")]
        export_new: Option<PathBuf>,
        commit: String,
        path: String,
    },
    /// List registered linked-worktree slots without reading external checkout paths.
    Worktrees,
    /// List recorded HEAD old/new object IDs, newest first (no reset).
    Reflog {
        #[arg(long)]
        tui: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Read-only stash inventory and exact snapshot inspection.
    Stash {
        #[command(subcommand)]
        action: StashCommand,
    },
    /// Read-only linked history / historical tree browser.
    HistoryTui {
        selector: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    Clone {
        source: String,
        destination: PathBuf,
        /// Select an existing full refs/heads/NAME (local sources only).
        #[arg(long)]
        branch: Option<String>,
        /// Explicit trust CA required for registered HTTPS loopback clone.
        #[arg(long)]
        ca_cert: Option<PathBuf>,
    },
    /// Read-only MCP stdio scoped to this repository.
    Mcp,
    Push {
        destination: PathBuf,
        #[arg(long, requires_all = ["to", "expect_tip"])]
        branch: Option<String>,
        #[arg(long, requires = "branch")]
        to: Option<String>,
        #[arg(long, requires = "branch")]
        expect_tip: Option<String>,
    },
    /// Inspect a fetched local branch. Never runs a pull or changes files.
    PullPlan {
        source: PathBuf,
        #[arg(long)]
        local: String,
        #[arg(long)]
        branch: String,
        #[arg(long)]
        tracking: String,
    },
    /// Fetch a local HEAD or registered loopback HTTPS snapshot into a tracking ref.
    Fetch {
        source: PathBuf,
        #[arg(long, requires = "tracking_ref", conflicts_with = "alias")]
        branch: Option<String>,
        #[arg(long, requires = "branch")]
        tracking_ref: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long, default_value = "origin")]
        alias: String,
    },
    /// Bounded staged and unstaged file preview.
    Diff {
        path: String,
    },
    /// Browse actual working tree state; s stages the selected file.
    Tui {
        #[arg(long)]
        read_only: bool,
    },
}

fn identity(explicit: Option<String>, key: &str) -> Result<String> {
    explicit
        .or_else(|| env::var(key).ok())
        .filter(|v| !v.trim().is_empty())
        .with_context(|| format!("Set {key} or pass the author identity explicitly"))
}

// Git authors, messages and paths may contain terminal controls. Retain
// structural line breaks only where expressly requested.
fn safe_display(s: &str, multiline: bool) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c == '\n' && multiline {
            out.push(c);
        } else if c.is_control()
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

fn view_from_repo(repo: &Repository) -> Result<View> {
    let rows = repo
        .tree_status()?
        .into_iter()
        .map(|entry| Row {
            path: entry.path.clone(),
            badge: format!("{}{}", entry.staged, entry.unstaged),
            detail: format!(
                "{}\nStaged: {}  Worktree: {}",
                entry.path, entry.staged, entry.unstaged
            ),
        })
        .collect();
    Ok(View {
        title: format!("rit · {}", repo.head_ref()?),
        rows,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    branch: String,
    tip: Option<String>,
    index: Option<String>,
}
fn stamp(repo: &Repository) -> Result<Stamp> {
    let branch = repo.head_ref()?;
    let tip = repo.read_ref(&branch)?;
    Ok(Stamp {
        branch,
        tip,
        index: repo.index_fingerprint()?,
    })
}
fn verified_view(repo: &Repository) -> Result<(View, Stamp)> {
    let before = stamp(repo)?;
    let view = view_from_repo(repo)?;
    let after = stamp(repo)?;
    anyhow::ensure!(
        before == after,
        "Repository changed during view refresh; reopen the TUI"
    );
    Ok((view, after))
}
fn execute_action(
    repo: &Repository,
    expected: &mut Stamp,
    request: ActionRequest,
) -> ActionOutcome {
    let paths: Vec<PathBuf> = request.paths.into_iter().map(PathBuf::from).collect();
    let before = match stamp(repo) {
        Ok(state) if &state == expected => state,
        Ok(_) => {
            return ActionOutcome::StaleView(
                "Repository changed since view refresh; reopen the TUI. No action applied.".into(),
            );
        }
        Err(err) => {
            return ActionOutcome::StaleView(format!(
                "Repository state unavailable; no action applied: {err}"
            ));
        }
    };
    let result = match request.kind {
        ActionKind::Stage => repo.add_many_if_state(
            &paths,
            before.index.as_deref(),
            &before.branch,
            before.tip.as_deref(),
        ),
        ActionKind::Unstage => repo.unstage_many_if_state(
            &paths,
            before.index.as_deref(),
            &before.branch,
            before.tip.as_deref(),
        ),
    };
    match result {
        Ok(()) => match verified_view(repo) {
            Ok((view, next)) => {
                *expected = next;
                ActionOutcome::Applied(view)
            }
            Err(err) => ActionOutcome::AppliedRefreshFailed(format!(
                "Index update completed but refresh failed: {err}"
            )),
        },
        Err(err) => match stamp(repo) {
            Ok(after) if after == before => {
                ActionOutcome::Rejected(format!("Index unchanged: {err}"))
            }
            _ => ActionOutcome::Indeterminate(format!("Index state may have changed: {err}")),
        },
    }
}

fn typed_view(snapshot: &DiffSnapshot, token: String) -> Result<HunkSnapshot> {
    let (hunks, incomplete) = match &snapshot.unstaged {
        HunkSet::Unsupported(reason) => (Vec::new(), Some(reason.to_string())),
        HunkSet::Complete(list) => {
            let mut result = Vec::new();
            for h in list {
                let (mut old, mut new) = (h.old_start + 1, h.new_start + 1);
                let mut lines = Vec::new();
                for line in &h.lines {
                    let (kind, old_line, new_line) = match line.kind {
                        DiffLineKind::Context => {
                            let pair = (DiffKind::Equal, Some(old), Some(new));
                            old += 1;
                            new += 1;
                            pair
                        }
                        DiffLineKind::Removed => {
                            let pair = (DiffKind::Remove, Some(old), None);
                            old += 1;
                            pair
                        }
                        DiffLineKind::Added => {
                            let pair = (DiffKind::Add, None, Some(new));
                            new += 1;
                            pair
                        }
                    };
                    let has_newline = line.bytes.ends_with(b"\n");
                    let bytes = if has_newline {
                        &line.bytes[..line.bytes.len() - 1]
                    } else {
                        &line.bytes[..]
                    };
                    lines.push(DiffLine {
                        kind,
                        old_line,
                        new_line,
                        text: String::from_utf8(bytes.to_vec())?,
                        has_newline,
                    });
                }
                result.push(DiffHunk {
                    id: h.id.to_string(),
                    old_start: h.old_start,
                    new_start: h.new_start,
                    old_len: h.old_len,
                    new_len: h.new_len,
                    lines,
                });
            }
            (result, None)
        }
    };
    Ok(HunkSnapshot {
        path: snapshot.path.clone(),
        token,
        incomplete,
        hunks,
    })
}

fn stage_diff_action(
    repo: &Repository,
    expected: &mut Stamp,
    cache: &mut Option<(String, DiffSnapshot)>,
    path: &str,
    requested_token: &str,
    apply: impl FnOnce(&DiffSnapshot) -> std::io::Result<()>,
) -> ActionOutcome {
    let Some((token, snapshot)) = cache.take() else {
        return ActionOutcome::StaleView(
            "Diff snapshot is no longer available; no action applied.".into(),
        );
    };
    if token != requested_token || snapshot.path != path {
        return ActionOutcome::StaleView(
            "Diff snapshot identity changed; no action applied.".into(),
        );
    }
    let before = match stamp(repo) {
        Ok(state) if &state == expected => state,
        _ => return ActionOutcome::StaleView("Repository changed; no action applied.".into()),
    };
    match apply(&snapshot) {
        Ok(()) => match verified_view(repo) {
            Ok((view, next)) => {
                *expected = next;
                ActionOutcome::Applied(view)
            }
            Err(err) => ActionOutcome::AppliedRefreshFailed(format!(
                "Diff index update completed, refresh failed: {err}"
            )),
        },
        Err(err) => match stamp(repo) {
            Ok(after) if after == before => ActionOutcome::StaleView(format!(
                "Selection not applied; reopen to refresh diff: {err}"
            )),
            _ => ActionOutcome::Indeterminate(format!("Diff result uncertain; reopen TUI: {err}")),
        },
    }
}
fn stage_hunk_action(
    repo: &Repository,
    expected: &mut Stamp,
    cache: &mut Option<(String, DiffSnapshot)>,
    request: HunkRequest,
) -> ActionOutcome {
    let id = match request.id.parse::<usize>() {
        Ok(id) => id,
        Err(_) => return ActionOutcome::Rejected("Invalid hunk identifier".into()),
    };
    stage_diff_action(
        repo,
        expected,
        cache,
        &request.path,
        &request.token,
        |snapshot| repo.stage_hunks(snapshot, &[id]),
    )
}
fn stage_line_action(
    repo: &Repository,
    expected: &mut Stamp,
    cache: &mut Option<(String, DiffSnapshot)>,
    request: LineRequest,
) -> ActionOutcome {
    let mut changes = Vec::new();
    for change in request.changes {
        let id = match change.hunk_id.parse::<usize>() {
            Ok(id) => id,
            Err(_) => return ActionOutcome::Rejected("Invalid change hunk identifier".into()),
        };
        changes.push(DiffChangeId {
            hunk_id: id,
            line_index: change.line_index,
        });
    }
    stage_diff_action(
        repo,
        expected,
        cache,
        &request.path,
        &request.token,
        |snapshot| repo.stage_lines(snapshot, &changes),
    )
}
fn history_rows(
    repo: &Repository,
    selector: &str,
    limit: usize,
) -> Result<Vec<rit_ui::HistoryCommit>> {
    Ok(repo
        .browse_history(selector, limit)?
        .into_iter()
        .map(|c| rit_ui::HistoryCommit {
            oid: c.oid,
            parents: c.parents,
            subject: c.message.lines().next().unwrap_or("").to_owned(),
        })
        .collect())
}
fn blob_header(blob: &rit_core::HistoricalBlob) -> String {
    let normalized = if blob.normalized_crlf {
        " · CRLF displayed as LF"
    } else {
        ""
    };
    format!("blob {} · {} bytes{normalized}", blob.oid, blob.size)
}
#[derive(clap::Subcommand)]
enum StashCommand {
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Inspect {
        commit: String,
        #[arg(long)]
        tui: bool,
    },
}
fn historical_file_rows(repo: &Repository, n: &str) -> Result<Vec<(String, String)>> {
    Ok(repo
        .historical_tree(n, 1000)?
        .into_iter()
        .map(|e| {
            (
                format!(
                    "{:06o} {} {} {}",
                    e.mode,
                    e.kind,
                    e.oid,
                    safe_display(&e.path, false)
                ),
                e.path,
            )
        })
        .collect())
}
fn preview_lines(repo: &Repository, commit: &str, path: &str) -> Result<Vec<String>> {
    let b = repo.historical_blob(commit, path)?;
    let mut lines = vec![blob_header(&b)];
    if let Some(text) = b.text {
        lines.extend(text.lines().map(|line| line.replace('\t', "    ")));
        if b.truncated {
            lines.push("[preview truncated]".into());
        }
    } else {
        lines.push("[binary or terminal-unsafe content omitted]".into());
    }
    Ok(lines)
}
fn historical_view(repo: &Repository, selector: &str) -> Result<View> {
    let rows = repo
        .historical_tree(selector, 1000)?
        .into_iter()
        .filter(|entry| entry.kind != "tree")
        .map(|entry| Row {
            path: entry.path,
            badge: entry.kind.clone(),
            detail: format!(
                "{} {:06o}\nObject: {}\nRead-only metadata",
                entry.kind, entry.mode, entry.oid
            ),
        })
        .collect();
    Ok(View {
        title: format!("Historical tree · {}", selector),
        rows,
    })
}
fn main() -> Result<()> {
    if first_run::maybe_first_launch()? {
        return Ok(());
    }
    let args = Args::parse();
    let dir = args.directory;
    match args.command {
        Command::Setup { status } => first_run::run(status)?,
        Command::Init {
            bare,
            initial_branch,
            path,
        } => {
            let path = path.map(|p| dir.join(p)).unwrap_or(dir);
            let repo =
                Repository::init_with_branch(&path, bare, &format!("refs/heads/{initial_branch}"))?;
            println!("Initialized {}", repo.git_dir.display());
        }
        Command::Clone {
            source,
            destination,
            ca_cert,
            branch,
        } => {
            anyhow::ensure!(
                branch.is_none() || !source.contains("://"),
                "--branch is local-only"
            );
            if source.starts_with("https://") {
                anyhow::ensure!(
                    rit_host::http_client::is_registered_loopback_url(&source)?,
                    "HTTPS requires a registered loopback repository"
                );
                let ca = ca_cert.context("HTTPS clone requires --ca-cert")?;
                let token = env::var("RIT_POLICY_TOKEN")
                    .context("Set RIT_POLICY_TOKEN for registered HTTPS clone")?;
                rit_host::http_client::clone_https_loopback(
                    &source,
                    &dir.join(destination),
                    &token,
                    &dir.join(ca),
                )?;
            } else if source.starts_with("http://") {
                anyhow::ensure!(ca_cert.is_none(), "--ca-cert is only valid with HTTPS");
                let key = if rit_host::http_client::is_registered_loopback_url(&source)? {
                    "RIT_POLICY_TOKEN"
                } else {
                    "RITHOST_TOKEN"
                };
                let token = env::var(key)
                    .with_context(|| format!("Set {key} for loopback HTTP cloning"))?;
                rit_host::http_client::clone_http_loopback(
                    &source,
                    &dir.join(destination),
                    &token,
                )?;
            } else if source.contains("://") || (source.contains('@') && source.contains(':')) {
                anyhow::bail!(
                    "Remote transport is not supported; use a local path or explicit RITHOST loopback HTTP URL"
                );
            } else {
                anyhow::ensure!(ca_cert.is_none(), "--ca-cert is only valid with HTTPS");
                if let Some(branch) = branch {
                    rit_host::transport::clone_selected_local(
                        &dir.join(source),
                        &dir.join(destination),
                        &branch,
                    )?;
                } else {
                    clone_local(&dir.join(source), &dir.join(destination))?;
                }
            }
        }
        Command::Mcp => rit_suite::mcp::run_client(&dir)?,
        Command::PullPlan {
            source,
            local,
            branch,
            tracking,
        } => {
            let plan = rit_host::transport::pull_plan(
                &dir.join(source),
                &dir,
                &local,
                &branch,
                &tracking,
            )?;
            println!(
                "local {} {}\nsource {} {}\ntracking {} {}\nworktree {}\nrelation {}\ndecision {}",
                safe_display(&local, false),
                plan.local,
                safe_display(&branch, false),
                plan.source,
                safe_display(&tracking, false),
                plan.tracking,
                if plan.dirty { "dirty" } else { "clean" },
                plan.relation,
                plan.decision
            );
            println!("advisory read-only observation; ignored files excluded; no lock or checkout safety guarantee");
        }
        Command::Push {
            destination,
            branch,
            to,
            expect_tip,
        } => match (branch, to, expect_tip) {
            (None, None, None) => push_local(&dir, &dir.join(destination))?,
            (Some(branch), Some(to), Some(expected)) => rit_host::transport::push_selected_local(
                &dir,
                &dir.join(destination),
                &branch,
                &to,
                &expected,
            )?,
            _ => anyhow::bail!("incomplete selected push arguments"),
        },
        Command::Fetch {
            source,
            branch,
            tracking_ref,
            alias,
            ca_cert,
        } => {
            let result = if let Some(url) = source.to_str().filter(|s| s.starts_with("https://")) {
                anyhow::ensure!(branch.is_none(), "selected branch fetch is local only");
                let ca = ca_cert.context("HTTPS fetch requires --ca-cert")?;
                let token = env::var("RIT_POLICY_TOKEN")
                    .context("Set RIT_POLICY_TOKEN for registered HTTPS fetch")?;
                rit_host::http_client::fetch_https_loopback(
                    url,
                    &dir,
                    &alias,
                    &token,
                    &dir.join(ca),
                )?
            } else {
                anyhow::ensure!(ca_cert.is_none(), "--ca-cert requires HTTPS");
                anyhow::ensure!(
                    !source.to_string_lossy().contains("://"),
                    "unsupported fetch URL"
                );
                match (branch, tracking_ref) {
                    (Some(branch), Some(tracking)) => rit_host::transport::fetch_local_branch(
                        &dir.join(source),
                        &dir,
                        &branch,
                        &tracking,
                    )?,
                    (None, None) => fetch_local(&dir.join(source), &dir, &alias)?,
                    _ => anyhow::bail!("branch and tracking-ref must be specified together"),
                }
            };
            println!(
                "{}: {} -> {}",
                safe_display(&result.tracking_ref, false),
                result.old.as_deref().unwrap_or("(new)"),
                result.new
            );
        }
        command => {
            let repo = Repository::open(&dir)?;
            match command {
                Command::Add { paths } => repo.add_many(&paths)?,
                Command::Unstage { paths } => repo.unstage_many(&paths)?,
                Command::Commit {
                    message,
                    name,
                    email,
                } => {
                    let name = identity(name, "GIT_AUTHOR_NAME")?;
                    let email = identity(email, "GIT_AUTHOR_EMAIL")?;
                    println!("{}", repo.commit(&message, &name, &email)?);
                }
                Command::Status => {
                    for entry in repo.status()? {
                        let staged = if entry.unstaged == '?' {
                            '?'
                        } else {
                            entry.staged
                        };
                        println!(
                            "{staged}{} {}",
                            entry.unstaged,
                            safe_display(&entry.path, false)
                        );
                    }
                }
                Command::Log => {
                    for entry in repo.log()? {
                        println!(
                            "commit {}\nAuthor: {}\n\n{}\n",
                            entry.oid,
                            safe_display(&entry.author, false),
                            safe_display(&entry.message, true)
                        );
                    }
                }
                Command::Branch { name, start } => {
                    if let Some(name) = name {
                        let selector = match start {
                            Some(s) => s,
                            None => repo.head_ref()?,
                        };
                        let oid = repo.create_branch(&format!("refs/heads/{name}"), &selector)?;
                        println!("{} {}", safe_display(&name, false), oid);
                    } else {
                        anyhow::ensure!(start.is_none(), "--start requires a new branch name");
                        let head = repo.head_ref()?;
                        for r in repo
                            .browse_refs(4096)?
                            .into_iter()
                            .filter(|r| r.name.starts_with("refs/heads/"))
                        {
                            println!(
                                "{} {}",
                                if r.name == head { "*" } else { " " },
                                safe_display(r.name.trim_start_matches("refs/heads/"), false)
                            );
                        }
                    }
                }
                Command::SwitchPreview { target } => {
                    let p = repo.switch_preview(&target)?;
                    println!(
                        "READ ONLY: {} {} -> {} {}",
                        safe_display(&p.source_ref, false),
                        p.source_oid,
                        safe_display(&p.target_ref, false),
                        p.target_oid
                    );
                    for x in p.changed_paths {
                        println!("change {}", safe_display(&x, false));
                    }
                    for x in &p.blockers {
                        println!("hold {}", safe_display(x, false));
                    }
                    println!("{} observed blockers; no files changed", p.blockers.len());
                }
                Command::MergePreview {
                    selector,
                    limit,
                    tui,
                } => {
                    let p = repo.merge_preview(&selector, limit)?;
                    let dirty = match p.dirty {
                        Some(true) => "yes",
                        Some(false) => "no",
                        None => "unknown",
                    };
                    if tui {
                        let rows = p
                            .changes
                            .into_iter()
                            .map(|e| {
                                let badge = match (&e.before, &e.after) {
                                    (None, Some(_)) => "A",
                                    (Some(_), None) => "D",
                                    _ => "M",
                                };
                                let object = |r: &Option<rit_core::BrowseTreeEntry>| {
                                    r.as_ref()
                                        .map(|v| format!("{:06o} {} {}", v.mode, v.kind, v.oid))
                                        .unwrap_or_else(|| "(missing)".into())
                                };
                                Row {
                                    path: e.path,
                                    badge: badge.into(),
                                    detail: format!(
                                        "HEAD: {}\nTarget: {}\nPreview only",
                                        object(&e.before),
                                        object(&e.after)
                                    ),
                                }
                            })
                            .collect();
                        rit_ui::run(View {
                            title: format!(
                                "Merge preview · {:?} · dirty: {dirty} · READ ONLY",
                                p.relation
                            ),
                            rows,
                        })?;
                    } else {
                        println!(
                            "Relation: {:?}\nHEAD: {}\nTarget: {}\nDirty: {}",
                            p.relation, p.head, p.target, dirty
                        );
                        for e in p.changes {
                            let badge = match (&e.before, &e.after) {
                                (None, Some(_)) => "A",
                                (Some(_), None) => "D",
                                _ => "M",
                            };
                            println!("{} {}", badge, safe_display(&e.path, false));
                        }
                        println!("Preview only; no merge or checkout performed.");
                    }
                }
                Command::Refs { limit } => {
                    for r in repo.browse_refs(limit)? {
                        println!("{}\t{}\t{}", r.oid, r.kind, safe_display(&r.name, false));
                    }
                }
                Command::History { selector, limit } => {
                    let selector = match selector {
                        Some(s) => s,
                        None => repo.head_ref()?,
                    };
                    let (commits, more) = repo.browse_history_page(&selector, limit)?;
                    for c in commits {
                        println!(
                            "{} parents=[{}] {}",
                            c.oid,
                            c.parents.join(","),
                            safe_display(c.message.lines().next().unwrap_or(""), false)
                        );
                    }
                    if more {
                        eprintln!("History prefix truncated at {limit} commits");
                    }
                }
                Command::ShowFile {
                    commit,
                    path,
                    raw,
                    export_new,
                } => {
                    if let Some(destination) = export_new {
                        let (_, bytes) = repo.historical_blob_bytes(&commit, &path)?;
                        rit_core::export_new(&destination, &bytes)?;
                        return Ok(());
                    }
                    if raw {
                        use std::io::{IsTerminal, Write};
                        let mut out = std::io::stdout().lock();
                        anyhow::ensure!(
                            !out.is_terminal(),
                            "raw output requires redirected stdout"
                        );
                        let (_, bytes) = repo.historical_blob_bytes(&commit, &path)?;
                        out.write_all(&bytes)?;
                        out.flush()?;
                        return Ok(());
                    }
                    let b = repo.historical_blob(&commit, &path)?;
                    println!("{}", blob_header(&b));
                    if let Some(text) = b.text {
                        print!("{text}");
                        if b.truncated {
                            println!("\n[preview truncated]");
                        }
                    } else {
                        println!("[binary or terminal-unsafe content omitted]");
                    }
                }
                Command::Tree { selector, limit } => {
                    for e in repo.browse_tree(&selector, limit)? {
                        println!(
                            "{:06o} {} {}\t{}",
                            e.mode,
                            e.kind,
                            e.oid,
                            safe_display(&e.path, false)
                        );
                    }
                }
                Command::Worktrees => {
                    for (id, head, locked) in repo.linked_worktrees()? {
                        println!(
                            "{}\t{}\t{}",
                            safe_display(&id, false),
                            safe_display(&head, false),
                            if locked { "locked" } else { "unlocked" }
                        );
                    }
                }
                Command::Reflog { limit, tui } => {
                    let log = repo.head_reflog(limit)?;
                    if tui {
                        let rows = log
                            .into_iter()
                            .map(|(o, n)| (n, format!("old {o}")))
                            .collect::<Vec<_>>();
                        rit_ui::run_reflog(
                            "rit · HEAD reflog",
                            &rows,
                            |n| historical_file_rows(&repo, n),
                            |commit, path| preview_lines(&repo, commit, path),
                        )?;
                        return Ok(());
                    }
                    for (old, new) in log {
                        println!("{old} {new}");
                    }
                }
                Command::Stash { action } => match action {
                    StashCommand::List { limit } => match repo.stash_reflog(limit)? {
                        None => println!("no stash log"),
                        Some(rows) if rows.is_empty() => println!("empty stash log"),
                        Some(rows) => {
                            for (i, (_, id)) in rows.iter().enumerate() {
                                println!("stash@{{{i}}} {id}");
                            }
                        }
                    },
                    StashCommand::Inspect { commit, tui } => {
                        let roles = repo.inspect_stash(&commit)?;
                        if tui {
                            rit_ui::run_stash_roles(
                                &commit,
                                &roles,
                                |n| historical_file_rows(&repo, n),
                                |id, path| preview_lines(&repo, id, path),
                            )?;
                            return Ok(());
                        }
                        for (role, id, tree) in roles {
                            println!("{role} {id} {tree}");
                        }
                    }
                },
                Command::HistoryTui { selector, limit } => {
                    let selector = match selector {
                        Some(s) => s,
                        None => repo.head_ref()?,
                    };
                    let refs = repo
                        .browse_refs(1000)?
                        .into_iter()
                        .map(|r| rit_ui::HistoryRef {
                            name: r.name,
                            oid: r.oid,
                            kind: r.kind,
                        })
                        .collect();
                    let commits = history_rows(&repo, &selector, limit)?;
                    rit_ui::run_history_with_blob(
                        "rit · read-only history (bounded prefix)",
                        refs,
                        commits,
                        |sel| history_rows(&repo, sel, limit),
                        |sel| historical_view(&repo, sel),
                        |name, shown| {
                            let p = repo.switch_preview(name)?;
                            anyhow::ensure!(
                                p.target_oid == shown,
                                "ref moved since inventory; reopen history"
                            );
                            Ok(format!(
                                "Switch preview (read-only): {} paths | {} | {} -> {}",
                                p.changed_paths.len(),
                                if p.blockers.is_empty() {
                                    "no blockers reported".into()
                                } else {
                                    p.blockers
                                        .iter()
                                        .take(8)
                                        .map(|s| safe_display(s, false))
                                        .collect::<Vec<_>>()
                                        .join("; ")
                                },
                                safe_display(&p.source_ref, false),
                                safe_display(&p.target_ref, false)
                            ))
                        },
                        |commit, path| preview_lines(&repo, commit, path),
                    )?;
                }
                Command::Diff { path } => print!("{}", repo.preview(&path)?),
                Command::Tui { read_only } => {
                    if read_only {
                        rit_ui::run(view_from_repo(&repo)?)?;
                    } else {
                        let (initial, expected) = verified_view(&repo)?;
                        let expected = RefCell::new(expected);
                        let cache = RefCell::new(None::<(String, DiffSnapshot)>);
                        let counter = Cell::new(0u64);
                        rit_ui::run_with_line_actions(
                            initial,
                            |path| Ok(repo.preview(path)?),
                            |request| {
                                cache.borrow_mut().take();
                                execute_action(&repo, &mut expected.borrow_mut(), request)
                            },
                            |path| {
                                anyhow::ensure!(
                                    stamp(&repo)? == *expected.borrow(),
                                    "Repository changed; reopen TUI"
                                );
                                let snapshot = repo.diff_snapshot(path)?;
                                let state = Stamp {
                                    branch: snapshot.branch.clone(),
                                    tip: snapshot.tip.clone(),
                                    index: snapshot.index_fingerprint.clone(),
                                };
                                anyhow::ensure!(
                                    state == *expected.borrow(),
                                    "Diff snapshot is stale; reopen TUI"
                                );
                                let n = counter
                                    .get()
                                    .checked_add(1)
                                    .context("Hunk snapshot counter exhausted")?;
                                counter.set(n);
                                let token = n.to_string();
                                let view = typed_view(&snapshot, token.clone())?;
                                *cache.borrow_mut() = Some((token, snapshot));
                                Ok(view)
                            },
                            |request| {
                                stage_hunk_action(
                                    &repo,
                                    &mut expected.borrow_mut(),
                                    &mut cache.borrow_mut(),
                                    request,
                                )
                            },
                            |request| {
                                stage_line_action(
                                    &repo,
                                    &mut expected.borrow_mut(),
                                    &mut cache.borrow_mut(),
                                    request,
                                )
                            },
                        )?;
                    }
                }
                _ => unreachable!(),
            }
        }
    }
    Ok(())
}

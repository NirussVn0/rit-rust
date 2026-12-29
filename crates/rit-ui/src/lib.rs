//! Keyboard-first tree browser. Read-only by default; callers may explicitly supply a staging callback.
use anyhow::Result;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
        KeyModifiers,
    },
    execute, queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io::{self, IsTerminal, Write},
    rc::Rc,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

mod history;
pub use history::{
    run_history, run_history_with_blob, run_history_with_switch, HistoryCommit, HistoryRef,
};
mod hunks;
use hunks::HunkPane;
pub use hunks::{
    DiffHunk, DiffKind, DiffLine, HunkRequest, HunkSnapshot, LineChangeId, LineRequest,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub path: String,
    pub badge: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub title: String,
    pub rows: Vec<Row>,
}

/// Typed index operations; callers own repository validation and atomicity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Stage,
    Unstage,
}

impl ActionKind {
    fn label(self) -> &'static str {
        match self {
            Self::Stage => "Stage",
            Self::Unstage => "Unstage",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRequest {
    pub kind: ActionKind,
    pub paths: Vec<String>,
}

/// Distinguish a known rejection from a changed or unknown index.
/// StaleView, AppliedRefreshFailed and Indeterminate disable further mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    Applied(View),
    /// Caller guarantees that no index change was committed.
    Rejected(String),
    /// No index mutation occurred, but the prior view is no longer current.
    StaleView(String),
    /// The index was committed, but the refreshed view could not be read.
    AppliedRefreshFailed(String),
    /// The caller cannot prove whether a requested change was committed.
    Indeterminate(String),
}

struct Batch {
    paths: Vec<String>,
    hidden: usize,
    scroll: usize,
    horizontal: usize,
}

// Keep all untrusted names, metadata, and previews inert in the terminal.
// C0/C1, bidi format and escape characters may not be emitted literally.
fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control()
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{2028}' | '\u{2029}')
        {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

fn crop(s: &str, width: usize) -> String {
    let mut used = 0;
    s.chars()
        .take_while(|c| {
            used += c.width().unwrap_or(0);
            used <= width
        })
        .collect()
}

fn fuzzy(query: &[char], path: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut wanted = query.iter().copied();
    let mut current = wanted.next();
    for c in path.to_lowercase().chars() {
        if current == Some(c) {
            current = wanted.next();
            if current.is_none() {
                return true;
            }
        }
    }
    false
}

#[derive(Default)]
struct Node {
    leaves: Vec<usize>,
    children: BTreeMap<String, Node>,
    count: usize,
}

impl Node {
    fn insert(&mut self, path: &[&str], i: usize) {
        self.count += 1;
        if let Some((first, remaining)) = path.split_first() {
            self.children
                .entry((*first).into())
                .or_default()
                .insert(remaining, i);
        } else {
            self.leaves.push(i);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Id {
    Folder(String),
    Leaf(usize),
}

#[derive(Clone)]
struct Entry {
    id: Id,
    label: String,
    depth: usize,
    parent: Option<Id>,
}

struct Projection {
    query: String,
    folded: BTreeSet<String>,
    // Marks affect membership only in marked-only mode, never normal labels.
    marked: Option<BTreeSet<usize>>,
    entries: Rc<Vec<Entry>>,
}

struct State {
    view: View,
    projection: RefCell<Option<Projection>>,
    color: bool,
    folded: BTreeSet<String>,
    marked: BTreeSet<usize>,
    marked_only: bool,
    query: String,
    search: bool,
    selected: Option<Id>,
    start: usize,
    help: bool,
    help_scroll: usize,
    detail_only: bool,
    preview_scroll: usize,
    feedback: Option<String>,
    preview_cache: Option<(String, String)>,
    repo_actions: bool,
    mutation_disabled: bool,
    batch: Option<Batch>,
    hunk_actions: bool,
    line_actions: bool,
    hunks: Option<HunkPane>,
}

impl State {
    fn new(view: View) -> Self {
        let mut state = Self {
            view,
            projection: RefCell::new(None),
            color: color_enabled(),
            folded: BTreeSet::new(),
            marked: BTreeSet::new(),
            marked_only: false,
            query: String::new(),
            search: false,
            selected: None,
            start: 0,
            help: false,
            help_scroll: 0,
            detail_only: false,
            preview_scroll: 0,
            feedback: None,
            preview_cache: None,
            repo_actions: false,
            mutation_disabled: false,
            batch: None,
            hunk_actions: false,
            line_actions: false,
            hunks: None,
        };
        state.reconcile();
        state
    }

    fn entries(&self) -> Rc<Vec<Entry>> {
        if let Some(cache) = self.projection.borrow().as_ref() {
            if cache.query == self.query
                && cache.folded == self.folded
                && cache.marked.as_ref() == self.marked_only.then_some(&self.marked)
            {
                return Rc::clone(&cache.entries);
            }
        }
        let query = self.query.to_lowercase().chars().collect::<Vec<_>>();
        let mut root = Node::default();
        for (i, row) in self.view.rows.iter().enumerate() {
            if (!self.marked_only || self.marked.contains(&i)) && fuzzy(&query, &row.path) {
                root.insert(&row.path.split('/').collect::<Vec<_>>(), i);
            }
        }
        let mut out = Vec::new();
        self.walk(&root, "", 0, None, &mut out);
        let entries = Rc::new(out);
        *self.projection.borrow_mut() = Some(Projection {
            query: self.query.clone(),
            folded: self.folded.clone(),
            marked: self.marked_only.then(|| self.marked.clone()),
            entries: Rc::clone(&entries),
        });
        entries
    }

    fn walk(
        &self,
        node: &Node,
        prefix: &str,
        depth: usize,
        parent: Option<Id>,
        out: &mut Vec<Entry>,
    ) {
        for &i in &node.leaves {
            let row = &self.view.rows[i];
            out.push(Entry {
                id: Id::Leaf(i),
                label: format!(
                    "{} {}",
                    clean(&row.badge),
                    clean(row.path.rsplit('/').next().unwrap_or(&row.path))
                ),
                depth: depth.saturating_sub(1),
                parent: parent.clone(),
            });
        }
        for (name, child) in &node.children {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if !child.children.is_empty() {
                let id = Id::Folder(path.clone());
                let folded = self.folds_active() && self.folded.contains(&path);
                out.push(Entry {
                    id: id.clone(),
                    label: format!(
                        "{} {}/ ({})",
                        if folded { "+" } else { "-" },
                        clean(name),
                        child.count
                    ),
                    depth,
                    parent: parent.clone(),
                });
                if !folded {
                    self.walk(child, &path, depth + 1, Some(id), out);
                }
            } else {
                self.walk(child, &path, depth + 1, parent.clone(), out);
            }
        }
    }

    fn folds_active(&self) -> bool {
        self.query.is_empty() && !self.marked_only
    }

    fn next_mark(&mut self, backwards: bool) {
        let entries = self.entries();
        let current = entries
            .iter()
            .position(|entry| Some(&entry.id) == self.selected.as_ref());
        let marked = |entry: &Entry| matches!(entry.id, Id::Leaf(i) if self.marked.contains(&i));
        let next = if backwards {
            entries[..current.unwrap_or(entries.len())]
                .iter()
                .rposition(marked)
                .or_else(|| entries.iter().rposition(marked))
        } else {
            let next_index = current.map_or(0, |i| i + 1);
            entries[next_index..]
                .iter()
                .position(marked)
                .map(|i| i + next_index)
                .or_else(|| entries.iter().position(marked))
        };
        if let Some(next) = next {
            self.move_to(next, &entries);
        } else if self.feedback.is_none() {
            self.feedback = Some("No visible marks. Try m or clear the filter.".into());
        }
    }

    fn reconcile(&mut self) {
        let entries = self.entries();
        if !entries
            .iter()
            .any(|e| Some(&e.id) == self.selected.as_ref())
        {
            self.selected = entries.first().map(|e| e.id.clone());
            self.preview_scroll = 0;
        }
    }

    fn move_to(&mut self, index: usize, entries: &[Entry]) {
        if let Some(e) = entries.get(index) {
            if self.selected.as_ref() != Some(&e.id) {
                self.selected = Some(e.id.clone());
                self.preview_scroll = 0;
            }
        }
    }

    fn nav(&mut self, key: KeyCode, height: usize) {
        let entries = self.entries();
        let pos = entries
            .iter()
            .position(|e| Some(&e.id) == self.selected.as_ref())
            .unwrap_or(0);
        match key {
            KeyCode::Char('j') | KeyCode::Down => {
                self.move_to((pos + 1).min(entries.len().saturating_sub(1)), &entries)
            }
            KeyCode::Char('k') | KeyCode::Up => self.move_to(pos.saturating_sub(1), &entries),
            KeyCode::PageDown => self.move_to(
                (pos + height).min(entries.len().saturating_sub(1)),
                &entries,
            ),
            KeyCode::PageUp => self.move_to(pos.saturating_sub(height), &entries),
            KeyCode::Home => self.move_to(0, &entries),
            KeyCode::End => self.move_to(entries.len().saturating_sub(1), &entries),
            KeyCode::Char('h') | KeyCode::Left => {
                if let Some(Id::Folder(p)) = self.selected.as_ref() {
                    if self.folds_active() && self.folded.insert(p.clone()) {
                        return;
                    }
                }
                if let Some(e) = entries.get(pos) {
                    if let Some(parent) = e.parent.as_ref() {
                        self.selected = Some(parent.clone());
                        self.preview_scroll = 0;
                    }
                }
            }
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter => {
                if let Some(Id::Folder(p)) = self.selected.as_ref() {
                    if !self.folds_active() || !self.folded.remove(p) {
                        self.move_to(pos + 1, &entries);
                    }
                }
            }
            KeyCode::Char(' ') => {
                if let Some(Id::Leaf(i)) = self.selected.as_ref() {
                    if !self.marked.remove(i) {
                        self.marked.insert(*i);
                    }
                }
            }
            KeyCode::Char('J') => self.preview_scroll = self.preview_scroll.saturating_add(1),
            KeyCode::Char('K') => self.preview_scroll = self.preview_scroll.saturating_sub(1),
            _ => {}
        }
        self.reconcile();
    }

    fn refresh(&mut self, view: View) {
        let selected_path = match self.selected.as_ref() {
            Some(Id::Leaf(i)) => self.view.rows.get(*i).map(|row| row.path.clone()),
            _ => None,
        };
        let marks = self
            .marked
            .iter()
            .filter_map(|&i| self.view.rows.get(i))
            .map(|row| row.path.clone())
            .collect::<BTreeSet<_>>();
        self.view = view;
        self.preview_cache = None;
        self.projection.get_mut().take();
        if let Some(path) = selected_path {
            self.selected = self
                .view
                .rows
                .iter()
                .position(|row| row.path == path)
                .map(Id::Leaf);
        }
        self.marked = self
            .view
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| marks.contains(&row.path).then_some(i))
            .collect();
        self.reconcile();
        self.preview_scroll = 0;
    }

    fn stage_selected(&mut self, action: &mut StageAction<'_>) {
        if let Some(Id::Leaf(i)) = self.selected.as_ref() {
            let path = self.view.rows[*i].path.clone();
            self.preview_cache = None;
            match action(&path) {
                Ok(view) => {
                    self.refresh(view);
                    self.feedback = Some(format!("Stage action completed: {}", clean(&path)));
                }
                Err(error) => {
                    self.feedback = Some(format!(
                        "Stage action error: {}",
                        clean(&format!("{error:#}"))
                    ));
                }
            }
        } else {
            self.feedback = Some("Select a file to stage; folders are not staged.".to_owned());
        }
    }

    fn open_batch(&mut self) {
        if self.mutation_disabled || self.search || self.help || self.batch.is_some() {
            return;
        }
        let visible: BTreeSet<usize> = self
            .entries()
            .iter()
            .filter_map(|entry| match entry.id {
                Id::Leaf(i) => Some(i),
                _ => None,
            })
            .collect();
        let paths: Vec<String> = self
            .marked
            .iter()
            .filter_map(|&i| self.view.rows.get(i))
            .map(|row| row.path.clone())
            .collect();
        let hidden = self.marked.difference(&visible).count();
        if paths.is_empty() {
            self.feedback = Some("No marked files; Space marks a file.".into());
            return;
        }
        self.batch = Some(Batch {
            paths,
            hidden,
            scroll: 0,
            horizontal: 0,
        });
    }

    fn batch_nav(&mut self, key: KeyCode, height: usize) {
        let Some(batch) = self.batch.as_mut() else {
            return;
        };
        let last = batch.paths.len().saturating_sub(1);
        match key {
            KeyCode::Up | KeyCode::Char('k') => batch.scroll = batch.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                batch.scroll = batch.scroll.saturating_add(1).min(last)
            }
            KeyCode::PageUp => batch.scroll = batch.scroll.saturating_sub(height),
            KeyCode::PageDown => batch.scroll = batch.scroll.saturating_add(height).min(last),
            KeyCode::Home => {
                batch.scroll = 0;
                batch.horizontal = 0;
            }
            KeyCode::End => batch.scroll = last,
            KeyCode::Left | KeyCode::Char('h') => {
                batch.horizontal = batch.horizontal.saturating_sub(1)
            }
            KeyCode::Right | KeyCode::Char('l') => {
                let max = batch
                    .paths
                    .iter()
                    .map(|p| clean(p).chars().count())
                    .max()
                    .unwrap_or(0);
                batch.horizontal = batch
                    .horizontal
                    .saturating_add(1)
                    .min(max.saturating_sub(1));
            }
            _ => {}
        }
    }

    fn cancel_batch(&mut self) {
        self.batch = None;
        self.feedback = Some("Marked stage canceled; nothing changed.".into());
    }

    fn confirm_batch(&mut self, action: &mut RepoAction<'_>) {
        if self.mutation_disabled {
            return;
        }
        if let Some(batch) = self.batch.take() {
            self.apply_action(
                ActionRequest {
                    kind: ActionKind::Stage,
                    paths: batch.paths,
                },
                true,
                action,
            );
        }
    }

    fn selected_action(&mut self, kind: ActionKind, action: &mut RepoAction<'_>) {
        if self.mutation_disabled || self.search || self.help || self.batch.is_some() {
            return;
        }
        if let Some(Id::Leaf(i)) = self.selected.as_ref() {
            let path = self.view.rows[*i].path.clone();
            self.apply_action(
                ActionRequest {
                    kind,
                    paths: vec![path],
                },
                false,
                action,
            );
        } else {
            self.feedback = Some(format!(
                "Select a file to {}; folders are not targets.",
                kind.label().to_lowercase()
            ));
        }
    }

    fn clear_confirmed_marks(&mut self, paths: &[String]) {
        let confirmed: BTreeSet<_> = paths.iter().collect();
        self.marked.retain(|i| {
            self.view
                .rows
                .get(*i)
                .is_some_and(|r| !confirmed.contains(&r.path))
        });
        self.reconcile();
    }

    fn apply_action(&mut self, request: ActionRequest, batch: bool, action: &mut RepoAction<'_>) {
        let label = request.kind.label();
        let paths = request.paths.clone();
        self.preview_cache = None;
        let target = if batch {
            format!("{} marked files", paths.len())
        } else {
            clean(&paths[0])
        };
        match action(request) {
            ActionOutcome::Applied(view) => {
                self.refresh(view);
                if batch {
                    self.clear_confirmed_marks(&paths);
                }
                self.feedback = Some(format!("{label} completed: {target}"));
            }
            ActionOutcome::Rejected(error) => {
                self.feedback = Some(format!(
                    "{label} rejected (index unchanged): {}",
                    clean(&error)
                ));
            }
            ActionOutcome::StaleView(error) => {
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "{label} rejected (stale view, index unchanged by this action); reopen TUI: {}",
                    clean(&error)
                ));
            }
            ActionOutcome::AppliedRefreshFailed(error) => {
                if batch {
                    self.clear_confirmed_marks(&paths);
                }
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "{label} applied; refresh failed. Reopen TUI: {}",
                    clean(&error)
                ));
            }
            ActionOutcome::Indeterminate(error) => {
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "{label} outcome unknown; reopen TUI: {}",
                    clean(&error)
                ));
            }
        }
    }

    fn open_hunks(&mut self, load: &mut HunkLoadAction<'_>) {
        if self.mutation_disabled
            || self.search
            || self.help
            || self.batch.is_some()
            || self.hunks.is_some()
        {
            return;
        }
        let Some(Id::Leaf(i)) = self.selected.as_ref() else {
            self.feedback = Some("Select a file for typed diff; folders are not targets.".into());
            return;
        };
        let path = self.view.rows[*i].path.clone();
        match load(&path) {
            Ok(snapshot) if snapshot.path == path => {
                let mut pane = HunkPane::new(snapshot);
                pane.line_enabled = self.line_actions;
                self.hunks = Some(pane);
            }
            Ok(_) => {
                self.feedback =
                    Some("Typed diff rejected: selected path does not match snapshot.".into())
            }
            Err(error) => {
                self.feedback = Some(format!(
                    "Typed diff unavailable: {}",
                    clean(&format!("{error:#}"))
                ))
            }
        }
    }

    fn confirm_hunk(&mut self, action: &mut HunkStageAction<'_>) {
        if self.mutation_disabled {
            return;
        }
        let Some(pane) = self.hunks.as_mut() else {
            return;
        };
        let Some(request) = pane.confirmed_request() else {
            return;
        };
        let path = clean(&request.path);
        let id = clean(&request.id);
        self.preview_cache = None;
        match action(request) {
            ActionOutcome::Applied(view) => {
                self.hunks = None;
                self.refresh(view);
                self.feedback = Some(format!("Stage hunk completed: {path} [ID {id}]"));
            }
            ActionOutcome::Rejected(error) => {
                pane.feedback = Some(format!(
                    "Stage hunk rejected (index unchanged): {}",
                    clean(&error)
                ));
            }
            ActionOutcome::StaleView(error) => {
                self.hunks = None;
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "Stage hunk rejected (stale view, index unchanged by this action); reopen TUI: {}",
                    clean(&error)
                ));
            }
            ActionOutcome::AppliedRefreshFailed(error) => {
                self.hunks = None;
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "Stage hunk applied; refresh failed. Reopen TUI: {}",
                    clean(&error)
                ));
            }
            ActionOutcome::Indeterminate(error) => {
                self.hunks = None;
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "Stage hunk outcome unknown; reopen TUI: {}",
                    clean(&error)
                ));
            }
        }
    }

    fn confirm_lines(&mut self, action: &mut LineStageAction<'_>) {
        if self.mutation_disabled {
            return;
        }
        let Some(pane) = self.hunks.as_mut() else {
            return;
        };
        let Some(request) = pane.confirmed_lines() else {
            return;
        };
        let path = clean(&request.path);
        let count = request.changes.len();
        self.preview_cache = None;
        match action(request) {
            ActionOutcome::Applied(view) => {
                self.hunks = None;
                self.refresh(view);
                self.feedback = Some(format!("Line stage completed: {count} changes ({path})"));
            }
            ActionOutcome::Rejected(error) => {
                pane.feedback = Some(format!(
                    "Line stage rejected (index unchanged): {}",
                    clean(&error)
                ));
            }
            ActionOutcome::StaleView(error) => {
                self.hunks = None;
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "Line stage rejected (stale view, index unchanged by this action); reopen TUI: {}",
                    clean(&error)
                ));
            }
            ActionOutcome::AppliedRefreshFailed(error) => {
                self.hunks = None;
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "Line stage applied; refresh failed. Reopen TUI: {}",
                    clean(&error)
                ));
            }
            ActionOutcome::Indeterminate(error) => {
                self.hunks = None;
                self.mutation_disabled = true;
                self.feedback = Some(format!(
                    "Line stage outcome unknown; reopen TUI: {}",
                    clean(&error)
                ));
            }
        }
    }

    fn prepare_preview(&mut self, w: u16, h: u16, preview: Option<&mut PreviewAction<'_>>) {
        if tree_fits(w, h)
            && (w >= WIDE_COLUMNS || self.detail_only)
            && !self.help
            && !self.mutation_disabled
            && self.batch.is_none()
            && self.hunks.is_none()
        {
            if let Some(handler) = preview {
                self.load_preview(handler);
                return;
            }
        }
        // Hidden panes may have moved or the underlying file may have changed.
        // Loading it again only on the first visible frame keeps it fresh.
        self.preview_cache = None;
    }

    fn load_preview(&mut self, preview: &mut PreviewAction<'_>) {
        let Some(Id::Leaf(i)) = self.selected.as_ref() else {
            self.preview_cache = None;
            return;
        };
        let path = self.view.rows[*i].path.clone();
        if self
            .preview_cache
            .as_ref()
            .is_some_and(|(cached, _)| *cached == path)
        {
            return;
        }
        let content =
            preview(&path).unwrap_or_else(|error| format!("Preview unavailable: {error:#}"));
        self.preview_cache = Some((path, content));
    }

    fn details(&self) -> Vec<String> {
        match &self.selected {
            Some(Id::Leaf(i)) => {
                let row = &self.view.rows[*i];
                let mut out = vec![
                    clean(&row.path),
                    format!("Status: {}", clean(&row.badge)),
                    String::new(),
                ];
                out.extend(row.detail.lines().map(clean));
                if let Some((path, preview)) = &self.preview_cache {
                    if *path == row.path {
                        out.push(String::new());
                        out.extend(preview.lines().map(clean));
                    }
                }
                out
            }
            Some(Id::Folder(p)) => {
                let prefix = format!("{p}/");
                let mut counts = BTreeMap::<&str, usize>::new();
                for row in &self.view.rows {
                    if row.path.starts_with(&prefix) {
                        *counts.entry(&row.badge).or_default() += 1;
                    }
                }
                let mut out = vec![
                    format!("{}/", clean(p)),
                    String::from("Subtree rows by status"),
                ];
                out.extend(
                    counts
                        .into_iter()
                        .map(|(badge, n)| format!("{}: {n}", clean(badge))),
                );
                out
            }
            None => vec![String::from("No matching rows")],
        }
    }
}

pub fn snapshot(view: &View) -> String {
    let mut out = format!("{}\n", clean(&view.title));
    for row in &view.rows {
        out.push_str(&format!("{} {}\n", clean(&row.badge), clean(&row.path)));
        for line in row.detail.lines() {
            out.push_str(&format!("  {}\n", clean(line)));
        }
    }
    out
}

struct Screen;
impl Screen {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            Hide,
            EnableBracketedPaste
        )?;
        Ok(guard)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        // Attempt each restore step independently, including when setup was partial.
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        let _ = execute!(io::stdout(), Show);
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        let _ = execute!(io::stdout(), SetAttribute(Attribute::Reset));
    }
}

fn color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
        && std::env::var_os("TERM").is_none_or(|v| v != "dumb")
}

fn badge_color(badge: &str) -> Option<Color> {
    if badge == "error" || badge.contains('U') || badge.contains('D') {
        Some(Color::Red)
    } else if badge.contains('?') || badge.contains('M') {
        Some(Color::Yellow)
    } else if badge.contains('A') {
        Some(Color::Green)
    } else {
        None
    }
}

fn diff_color(line: &str) -> Option<Color> {
    if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
        Some(Color::Cyan)
    } else if line.starts_with('+') {
        Some(Color::Green)
    } else if line.starts_with('-') {
        Some(Color::Red)
    } else {
        None
    }
}

fn print_colored(stdout: &mut impl Write, line: &str, color: Option<Color>) -> Result<()> {
    if let Some(color) = color {
        queue!(stdout, SetForegroundColor(color))?;
    }
    queue!(stdout, Print(line))?;
    if color.is_some() {
        queue!(stdout, ResetColor)?;
    }
    Ok(())
}

fn draw_batch(
    batch: &mut Batch,
    stdout: &mut impl Write,
    width: usize,
    height: usize,
) -> Result<()> {
    let available = height.saturating_sub(4);
    let last = batch.paths.len().saturating_sub(1);
    batch.scroll = batch.scroll.min(last);
    let title = format!("Confirm stage {} marked files", batch.paths.len());
    let hidden = format!(
        "{} hidden by filter/tree • path offset {}",
        batch.hidden, batch.horizontal
    );
    queue!(
        stdout,
        MoveTo(0, 0),
        SetAttribute(Attribute::Bold),
        Print(crop(&title, width)),
        SetAttribute(Attribute::Reset)
    )?;
    queue!(stdout, MoveTo(0, 1), Print(crop(&hidden, width)))?;
    for (i, path) in batch
        .paths
        .iter()
        .enumerate()
        .skip(batch.scroll)
        .take(available)
    {
        let prefix = format!("{}. ", i + 1);
        let rest: String = clean(path).chars().skip(batch.horizontal).collect();
        let line = format!("{prefix}{rest}");
        queue!(
            stdout,
            MoveTo(0, (i - batch.scroll + 2) as u16),
            Print(crop(&line, width))
        )?;
    }
    let range = format!(
        "{}–{} of {} • j/k scroll h/l pan",
        batch.scroll + 1,
        (batch.scroll + available).min(batch.paths.len()),
        batch.paths.len()
    );
    queue!(
        stdout,
        MoveTo(0, (height - 2) as u16),
        Print(crop(&range, width))
    )?;
    queue!(
        stdout,
        MoveTo(0, (height - 1) as u16),
        Print(crop("Enter stage all • Esc cancel", width))
    )?;
    stdout.flush()?;
    Ok(())
}

const WIDE_COLUMNS: u16 = 72;

fn tree_fits(w: u16, h: u16) -> bool {
    w >= 16 && h >= 5
}

fn draw(state: &mut State, stdout: &mut impl Write, w: u16, h: u16, actions: bool) -> Result<()> {
    let (width, height) = (w as usize, h as usize);
    queue!(stdout, Clear(ClearType::All))?;
    if let Some(pane) = state.hunks.as_mut() {
        return hunks::draw_hunks(pane, stdout, width, height, state.color);
    }
    if !tree_fits(w, h) || (state.batch.is_some() && width < 28) {
        let instruction = if state.batch.is_some() {
            "Resize / Esc cancel"
        } else {
            "Resize / q quit"
        };
        queue!(stdout, MoveTo(0, 0), Print(crop(instruction, width)))?;
        stdout.flush()?;
        return Ok(());
    }
    if let Some(batch) = state.batch.as_mut() {
        return draw_batch(batch, stdout, width, height);
    }
    let entries = state.entries();
    let visible = height - if state.feedback.is_some() { 4 } else { 3 };
    let selected = entries
        .iter()
        .position(|e| Some(&e.id) == state.selected.as_ref())
        .unwrap_or(0);
    state.start = state.start.min(selected);
    if selected >= state.start + visible {
        state.start = selected + 1 - visible;
    }
    let wide = w >= WIDE_COLUMNS;
    let tree_width = if wide { width * 47 / 100 } else { width };
    queue!(
        stdout,
        MoveTo(0, 0),
        SetAttribute(Attribute::Bold),
        Print(crop(&clean(&state.view.title), width)),
        SetAttribute(Attribute::Reset)
    )?;
    let section = match (
        !wide && state.help,
        !wide && state.detail_only,
        state.marked_only,
    ) {
        (true, _, true) => "HELP MARKED",
        (true, _, false) => "HELP",
        (_, true, true) => "DETAIL MARKED",
        (_, true, false) => "DETAIL",
        (_, _, true) => "MARKED",
        _ => "TREE",
    };
    let summary = format!(
        "{section} {} rows • {} marked • /{}",
        state.view.rows.len(),
        state.marked.len(),
        clean(&state.query)
    );
    queue!(stdout, MoveTo(0, 1), Print(crop(&summary, tree_width)))?;
    if wide {
        queue!(
            stdout,
            MoveTo((tree_width + 2) as u16, 1),
            SetAttribute(Attribute::Bold),
            Print(if state.help { "HELP" } else { "DETAIL" }),
            SetAttribute(Attribute::Reset)
        )?;
        for line in 2..2 + visible {
            queue!(stdout, MoveTo(tree_width as u16, line as u16), Print("│"))?;
        }
    }
    for (line, entry) in entries.iter().skip(state.start).take(visible).enumerate() {
        let active = Some(&entry.id) == state.selected.as_ref();
        let prefix = if active { ">" } else { " " };
        let mark = match entry.id {
            Id::Leaf(i) if state.marked.contains(&i) => "[x] ",
            Id::Leaf(_) => "[ ] ",
            Id::Folder(_) => "",
        };
        let text = format!(
            "{prefix}{}{mark}{}",
            " ".repeat(entry.depth.saturating_mul(2).min(tree_width)),
            entry.label
        );
        queue!(stdout, MoveTo(0, (line + 2) as u16))?;
        if active {
            queue!(stdout, SetAttribute(Attribute::Reverse))?;
        }
        if state.color && !active {
            let badge = match &entry.id {
                Id::Leaf(i) => Some(&state.view.rows[*i].badge),
                _ => None,
            };
            if let Some(badge) = badge.filter(|b| badge_color(b).is_some()) {
                // Indentation + selection prefix + four ASCII mark columns.
                let start = 1 + entry.depth.saturating_mul(2).min(tree_width) + 4;
                let end = start + clean(badge).len();
                let (leading, tail) = text.split_at(start);
                let (status, filename) = tail.split_at(end - start);
                let leading = crop(leading, tree_width);
                let remaining = tree_width.saturating_sub(leading.width());
                let status = crop(status, remaining);
                let remaining = remaining.saturating_sub(status.width());
                queue!(stdout, Print(leading))?;
                print_colored(stdout, &status, badge_color(badge))?;
                queue!(stdout, Print(crop(filename, remaining)))?;
            } else {
                queue!(stdout, Print(crop(&text, tree_width)))?;
            }
        } else {
            queue!(stdout, Print(crop(&text, tree_width)))?;
        }
        queue!(stdout, SetAttribute(Attribute::Reset))?;
    }
    if entries.is_empty() {
        queue!(
            stdout,
            MoveTo(0, 2),
            Print(crop(
                if state.marked_only {
                    "No marked files match"
                } else {
                    "No matching rows"
                },
                tree_width
            ))
        )?;
    }
    if wide || state.help || state.detail_only {
        let left = if wide { tree_width + 2 } else { 0 };
        if !wide {
            for i in 0..visible {
                queue!(stdout, MoveTo(0, (i + 2) as u16), Print(" ".repeat(width)))?;
            }
        }
        let lines = if state.help {
            let mut commands = vec![
                "Keyboard commands".into(),
                "j/k or arrows: move".into(),
                "h/l: collapse/expand".into(),
                "/: fuzzy search; Enter: keep; Esc: clear".into(),
                "Space: mark file (selection only)".into(),
                "m: marked only; n/N: next/prev mark".into(),
                "J/K: scroll detail".into(),
                "d toggle detail on narrow screen; ? help; q quit".into(),
            ];
            if actions {
                commands.push("s: stage selected file only".into());
                if state.repo_actions {
                    commands.push("u: unstage selected file only; S: confirm marked stage".into());
                    if state.hunk_actions {
                        commands.push("v: typed unstaged diff and selected hunk staging".into());
                    }
                }
            }
            commands
        } else {
            state.details()
        };
        let offset = if state.help {
            state.help_scroll = state.help_scroll.min(lines.len().saturating_sub(visible));
            state.help_scroll
        } else {
            state.preview_scroll = state.preview_scroll.min(lines.len().saturating_sub(1));
            state.preview_scroll
        };
        for (i, line) in lines.iter().skip(offset).take(visible).enumerate() {
            let right_width = width.saturating_sub(left);
            queue!(
                stdout,
                MoveTo(left as u16, (i + 2) as u16),
                Print(" ".repeat(right_width)),
                MoveTo(left as u16, (i + 2) as u16),
            )?;
            print_colored(
                stdout,
                &crop(line, right_width),
                if state.color && !state.help {
                    diff_color(line)
                } else {
                    None
                },
            )?;
        }
    }
    let footer = if state.help {
        "j/k scroll  Esc/? back  q quit"
    } else if state.mutation_disabled {
        "STALE VIEW • reopen TUI (actions disabled) • q quit"
    } else if state.search {
        "SEARCH: type • Enter apply • Esc clear"
    } else if actions && state.hunk_actions && width < 46 {
        "q ? m:marks v:diff s u S:batch"
    } else if actions && state.hunk_actions {
        "v diff • s stage • u unstage • S batch • m marks • / find • ? help • q quit"
    } else if actions && state.repo_actions && width < 46 {
        "q ? m:marks d / s u S:batch"
    } else if actions && state.repo_actions {
        "s stage • u unstage • S batch • m marks • / find • space mark • ? help • q quit"
    } else if actions && width < 46 {
        "q quit ? help m:marks d / s:stage"
    } else if width < 46 {
        "q quit ? help m:marks d /:find"
    } else if actions && !wide {
        "s:stage m:marks d:detail /:find ?:help q:quit"
    } else if !wide {
        "READ ONLY m:marks d:detail /:find ?:help q:quit"
    } else if actions {
        "s stage selected • j/k move • h/l tree • / search • m marks • ? help • q quit"
    } else {
        "READ ONLY • j/k move • h/l tree • / search • m marks • ? help • q quit"
    };
    if let Some(feedback) = &state.feedback {
        queue!(stdout, MoveTo(0, h - 2), Print(crop(feedback, width)))?;
    }
    queue!(stdout, MoveTo(0, h - 1), Print(crop(footer, width)))?;
    stdout.flush()?;
    Ok(())
}

type StageAction<'a> = dyn FnMut(&str) -> Result<View> + 'a;
type RepoAction<'a> = dyn FnMut(ActionRequest) -> ActionOutcome + 'a;
type HunkLoadAction<'a> = dyn FnMut(&str) -> Result<HunkSnapshot> + 'a;
type HunkStageAction<'a> = dyn FnMut(HunkRequest) -> ActionOutcome + 'a;
type LineStageAction<'a> = dyn FnMut(LineRequest) -> ActionOutcome + 'a;
type PreviewAction<'a> = dyn FnMut(&str) -> Result<String> + 'a;

pub fn run(view: View) -> Result<()> {
    run_inner(view, None, None, None, None, None, None)
}

/// Enable a caller-owned action for the selected file only.
/// The callback is invoked only on an explicit interactive keypress; marked
/// files, folders, and non-interactive snapshots never trigger it. Return the
/// freshly queried View after a successful stage. Errors must accurately
/// describe whether any staging mutation committed before refresh failed.
pub fn run_with_actions(view: View, mut action: impl FnMut(&str) -> Result<View>) -> Result<()> {
    run_inner(view, None, Some(&mut action), None, None, None, None)
}

/// Link a lazy read-only preview and an explicit selected-file stage action.
/// The preview is requested on selected path changes and after stage attempts;
/// neither callback runs in non-interactive snapshot mode.
pub fn run_interactive(
    view: View,
    mut preview: impl FnMut(&str) -> Result<String>,
    mut stage: impl FnMut(&str) -> Result<View>,
) -> Result<()> {
    run_inner(
        view,
        Some(&mut preview),
        Some(&mut stage),
        None,
        None,
        None,
        None,
    )
}

/// Enable explicit selected-file stage/unstage and confirmed marked-file stage.
/// Only a pressed key (not paste) can request an action. The backend must
/// atomically apply all paths or report a known rejection/indeterminate result.
pub fn run_with_repo_actions(
    view: View,
    mut preview: impl FnMut(&str) -> Result<String>,
    mut action: impl FnMut(ActionRequest) -> ActionOutcome,
) -> Result<()> {
    run_inner(
        view,
        Some(&mut preview),
        None,
        Some(&mut action),
        None,
        None,
        None,
    )
}

/// Add a typed unstaged diff and explicit confirmation of one selected hunk.
/// The stage callback must compare the exact snapshot token and hunk identity
/// against current repository state under its write guard. This is not line
/// staging; incomplete and unsupported snapshots are never actionable.
pub fn run_with_hunk_actions(
    view: View,
    mut preview: impl FnMut(&str) -> Result<String>,
    mut action: impl FnMut(ActionRequest) -> ActionOutcome,
    mut hunk_snapshot: impl FnMut(&str) -> Result<HunkSnapshot>,
    mut stage_hunk: impl FnMut(HunkRequest) -> ActionOutcome,
) -> Result<()> {
    run_inner(
        view,
        Some(&mut preview),
        None,
        Some(&mut action),
        Some(&mut hunk_snapshot),
        Some(&mut stage_hunk),
        None,
    )
}

/// Add explicit raw changed-line selection to the typed diff. The line callback
/// must apply the exact IDs atomically to the same complete backend snapshot.
/// Hunk-stage and full-file actions retain their distinct callbacks.
pub fn run_with_line_actions(
    view: View,
    mut preview: impl FnMut(&str) -> Result<String>,
    mut action: impl FnMut(ActionRequest) -> ActionOutcome,
    mut hunk_snapshot: impl FnMut(&str) -> Result<HunkSnapshot>,
    mut stage_hunk: impl FnMut(HunkRequest) -> ActionOutcome,
    mut stage_lines: impl FnMut(LineRequest) -> ActionOutcome,
) -> Result<()> {
    run_inner(
        view,
        Some(&mut preview),
        None,
        Some(&mut action),
        Some(&mut hunk_snapshot),
        Some(&mut stage_hunk),
        Some(&mut stage_lines),
    )
}

fn run_inner(
    view: View,
    mut preview: Option<&mut PreviewAction<'_>>,
    mut action: Option<&mut StageAction<'_>>,
    mut repo_action: Option<&mut RepoAction<'_>>,
    mut hunk_snapshot: Option<&mut HunkLoadAction<'_>>,
    mut stage_hunk: Option<&mut HunkStageAction<'_>>,
    mut stage_lines: Option<&mut LineStageAction<'_>>,
) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        io::stdout().write_all(snapshot(&view).as_bytes())?;
        return Ok(());
    }
    let _guard = Screen::enter()?;
    let mut stdout = io::stdout();
    let mut state = State::new(view);
    state.repo_actions = repo_action.is_some();
    state.hunk_actions = hunk_snapshot.is_some() && stage_hunk.is_some();
    state.line_actions = state.hunk_actions && stage_lines.is_some();
    loop {
        let (w, h) = terminal::size()?;
        state.prepare_preview(w, h, preview.as_deref_mut());
        let enabled = !state.mutation_disabled && (action.is_some() || repo_action.is_some());
        draw(&mut state, &mut stdout, w, h, enabled)?;
        let key = match event::read()? {
            Event::Key(key) => key,
            Event::Paste(mut text) => {
                // Paste cannot execute shortcuts. Only search accepts text.
                if state.search {
                    let remaining = 4096usize.saturating_sub(state.query.chars().count());
                    state
                        .query
                        .extend(text.drain(..).filter(|c| !c.is_control()).take(remaining));
                    state.reconcile();
                }
                continue;
            }
            _ => continue,
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            break;
        }
        // The queue can deliver a key ahead of a resize event. A selection
        // action needs both the last rendered frame and the current terminal
        // to be large enough; a newly enlarged window needs one fresh redraw.
        let (w, h) = if matches!(
            key.code,
            KeyCode::Char('s' | 'u' | 'S' | ' ' | 'v') | KeyCode::Enter
        ) {
            let (current_w, current_h) = terminal::size()?;
            (w.min(current_w), h.min(current_h))
        } else {
            (w, h)
        };
        if state.hunks.is_none() && !tree_fits(w, h) {
            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Esc => {}
                _ => continue,
            }
        }
        if let Some(pane) = state.hunks.as_mut() {
            if pane.in_line_mode() {
                if key.kind == KeyEventKind::Press
                    && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
                {
                    match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Esc => pane.cancel_lines(),
                        KeyCode::Char('L') if !pane.lines_confirming() => pane.toggle_lines(),
                        KeyCode::Char(' ') if key.modifiers.is_empty() => pane.mark_line(),
                        KeyCode::Char('s') if key.modifiers.is_empty() && w >= 32 && h >= 7 => {
                            pane.request_lines_confirmation()
                        }
                        KeyCode::Enter
                            if key.modifiers.is_empty()
                                && pane.lines_confirming()
                                && w >= 32
                                && h >= 7 =>
                        {
                            if let Some(handler) = stage_lines.as_deref_mut() {
                                state.confirm_lines(handler);
                            }
                        }
                        code => pane.line_nav(code),
                    }
                }
                continue;
            }
            if key.kind == KeyEventKind::Press
                && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
            {
                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc => {
                        if !pane.cancel() {
                            state.hunks = None;
                        }
                    }
                    KeyCode::Char('v') if !pane.confirming => state.hunks = None,
                    KeyCode::Char('L') if !pane.confirming => pane.toggle_lines(),
                    KeyCode::Char('s')
                        if key.modifiers.is_empty() && !pane.confirming && w >= 32 && h >= 7 =>
                    {
                        pane.request_confirmation()
                    }
                    KeyCode::Enter
                        if key.modifiers.is_empty() && pane.confirming && w >= 32 && h >= 7 =>
                    {
                        if let Some(handler) = stage_hunk.as_deref_mut() {
                            state.confirm_hunk(handler);
                        }
                    }
                    code => pane.nav(code),
                }
            }
            continue;
        }
        if state.batch.is_some() {
            if key.kind == KeyEventKind::Press && key.modifiers.is_empty() {
                match key.code {
                    KeyCode::Esc => state.cancel_batch(),
                    KeyCode::Enter if h >= 5 && w >= 28 => {
                        if let Some(handler) = repo_action.as_deref_mut() {
                            state.confirm_batch(handler);
                        }
                    }
                    code => state.batch_nav(code, h.saturating_sub(4) as usize),
                }
            }
            continue;
        }
        if state.help {
            // Keep the tree, search, marks, preview offset and write actions
            // untouched until Help closes. A release is ignored by the outer loop.
            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Esc | KeyCode::Char('?') if key.kind == KeyEventKind::Press => {
                    state.help = false
                }
                KeyCode::Down | KeyCode::Char('j' | 'J') => {
                    state.help_scroll = state.help_scroll.saturating_add(1)
                }
                KeyCode::Up | KeyCode::Char('k' | 'K') => {
                    state.help_scroll = state.help_scroll.saturating_sub(1)
                }
                KeyCode::PageDown => {
                    state.help_scroll = state
                        .help_scroll
                        .saturating_add(h.saturating_sub(3) as usize)
                }
                KeyCode::PageUp => {
                    state.help_scroll = state
                        .help_scroll
                        .saturating_sub(h.saturating_sub(3) as usize)
                }
                KeyCode::Home => state.help_scroll = 0,
                KeyCode::End => state.help_scroll = usize::MAX,
                _ => {}
            }
            continue;
        }
        if state.search {
            match key.code {
                KeyCode::Esc => {
                    state.query.clear();
                    state.search = false;
                }
                KeyCode::Enter => state.search = false,
                KeyCode::Backspace => {
                    state.query.pop();
                }
                KeyCode::Char(c)
                    if !c.is_control() && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    state.query.push(c)
                }
                _ => {}
            }
            state.reconcile();
        } else {
            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Char('s')
                    if key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
                {
                    if !state.mutation_disabled {
                        if let Some(handler) = repo_action.as_deref_mut() {
                            state.selected_action(ActionKind::Stage, handler);
                        } else if let Some(handler) = action.as_deref_mut() {
                            state.stage_selected(handler);
                        }
                    }
                }
                KeyCode::Char('u')
                    if key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
                {
                    if let Some(handler) = repo_action.as_deref_mut() {
                        state.selected_action(ActionKind::Unstage, handler);
                    }
                }
                KeyCode::Char('S')
                    if key.kind == KeyEventKind::Press
                        && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
                        && state.repo_actions =>
                {
                    state.open_batch();
                }
                KeyCode::Char('v')
                    if key.kind == KeyEventKind::Press
                        && key.modifiers.is_empty()
                        && state.hunk_actions =>
                {
                    if let Some(load) = hunk_snapshot.as_deref_mut() {
                        state.open_hunks(load);
                    }
                }
                KeyCode::Char('/') => state.search = true,
                KeyCode::Char('?') if key.kind == KeyEventKind::Press => {
                    state.help_scroll = 0;
                    state.help = true;
                }
                KeyCode::Char('d') => state.detail_only = !state.detail_only,
                KeyCode::Char('m')
                    if key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
                {
                    state.marked_only = !state.marked_only;
                    state.reconcile();
                }
                KeyCode::Char('n' | 'N')
                    if (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) =>
                {
                    state.next_mark(key.code == KeyCode::Char('N'));
                }
                KeyCode::Char(' ')
                    if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() => {}
                KeyCode::Esc => {
                    state.query.clear();
                    state.marked_only = false;
                    if !state.mutation_disabled {
                        state.feedback = None;
                    }
                    state.detail_only = false;
                    state.reconcile();
                }
                code => state.nav(code, h.saturating_sub(3) as usize),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn view() -> View {
        View {
            title: "Test".into(),
            rows: vec![
                Row {
                    path: "src/a.rs".into(),
                    badge: "M".into(),
                    detail: "changed".into(),
                },
                Row {
                    path: "src/b.rs".into(),
                    badge: "A".into(),
                    detail: "new".into(),
                },
                Row {
                    path: "README.md".into(),
                    badge: "?".into(),
                    detail: "untracked".into(),
                },
            ],
        }
    }

    #[test]
    fn collapse_expand_and_filter() {
        let mut state = State::new(view());
        assert_eq!(state.entries().len(), 4);
        state.selected = Some(Id::Folder("src".into()));
        state.nav(KeyCode::Left, 10);
        assert_eq!(state.entries().len(), 2);
        state.nav(KeyCode::Right, 10);
        assert_eq!(state.entries().len(), 4);
        state.query = "sbr".into();
        state.reconcile();
        assert_eq!(state.entries().len(), 2);
        state.selected = Some(Id::Leaf(1));
        state.nav(KeyCode::Char(' '), 10);
        assert!(state.marked.contains(&1));
        assert_eq!(state.details()[0], "src/b.rs");
    }

    #[test]
    fn snapshot_escapes_controls_and_handles_unicode_width() {
        let mut v = view();
        v.title = "\x1b[31m\u{202e}".into();
        assert!(!snapshot(&v).contains('\x1b'));
        assert!(!snapshot(&v).contains('\u{202e}'));
        assert_eq!(crop("a界b", 3), "a界");
        for c in ['\u{061c}', '\u{2028}', '\u{2029}'] {
            v.title = c.to_string();
            assert!(!snapshot(&v).contains(c));
        }
    }

    #[test]
    fn render_resizes_and_handles_empty() {
        let mut out = Vec::new();
        let mut state = State::new(View {
            title: "Empty".into(),
            rows: Vec::new(),
        });
        draw(&mut state, &mut out, 5, 2, false).unwrap();
        draw(&mut state, &mut out, 80, 15, false).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("No matching rows"));
    }

    #[test]
    fn action_is_single_file_and_refresh_remaps_identity() {
        let mut state = State::new(view());
        state.selected = Some(Id::Folder("src".into()));
        state.stage_selected(&mut |_| panic!("folder must not invoke callback"));
        state.selected = Some(Id::Leaf(1));
        state.marked.insert(0);
        state.marked.insert(1);
        state.query = "src".into();
        let mut seen = Vec::new();
        state.stage_selected(&mut |path| {
            seen.push(path.to_owned());
            let mut updated = view();
            updated.rows.reverse();
            updated.rows[1].badge = "staged".into();
            Ok(updated)
        });
        assert_eq!(seen, ["src/b.rs"]);
        assert_eq!(state.query, "src");
        assert_eq!(state.selected, Some(Id::Leaf(1)));
        assert_eq!(state.marked, [1, 2].into_iter().collect());
        assert_eq!(state.view.rows[1].badge, "staged");
        assert!(state.feedback.as_ref().unwrap().contains("completed"));
    }

    #[test]
    fn action_failure_preserves_state_and_escapes_error() {
        let mut state = State::new(view());
        state.selected = Some(Id::Leaf(0));
        let before = state.view.clone();
        state.stage_selected(&mut |_| anyhow::bail!("lock held \x1b"));
        assert_eq!(before, state.view);
        assert_eq!(state.selected, Some(Id::Leaf(0)));
        let message = state.feedback.unwrap();
        assert!(message.contains("lock held"));
        assert!(!message.contains('\x1b'));
    }

    #[test]
    fn preview_is_lazy_and_reloads_after_stage() {
        let mut state = State::new(view());
        let mut calls = Vec::new();
        let mut handler = |path: &str| {
            calls.push(path.to_owned());
            Ok("actual preview fixture".into())
        };
        state.selected = Some(Id::Folder("src".into()));
        state.load_preview(&mut handler);
        state.selected = Some(Id::Leaf(0));
        state.load_preview(&mut handler);
        state.load_preview(&mut handler);
        assert!(state.details().contains(&"actual preview fixture".into()));
        state.stage_selected(&mut |_| Ok(view()));
        state.load_preview(&mut handler);
        state.selected = Some(Id::Leaf(1));
        state.load_preview(&mut handler);
        assert_eq!(calls, ["src/a.rs", "src/a.rs", "src/b.rs"]);
    }
    #[test]
    fn projection_cache_tracks_membership_not_normal_marks() {
        let mut state = State::new(view());
        let first = state.entries();
        assert!(Rc::ptr_eq(&first, &state.entries()));
        state.query = "src".into();
        let filtered = state.entries();
        assert!(!Rc::ptr_eq(&first, &filtered));
        assert_eq!(filtered.len(), 3);
        state.query.clear();
        state.folded.insert("src".into());
        assert_eq!(state.entries().len(), 2);
        state.folded.clear();
        state.selected = Some(Id::Leaf(0));
        let before = state.entries();
        state.nav(KeyCode::Char(' '), 10);
        assert!(Rc::ptr_eq(&before, &state.entries()));
        let mut frame = Vec::new();
        state.color = false;
        draw(&mut state, &mut frame, 80, 24, true).unwrap();
        assert!(String::from_utf8(frame).unwrap().contains("[x] M a.rs"));
        state.marked_only = true;
        let filtered_marks = state.entries();
        assert!(!Rc::ptr_eq(&before, &filtered_marks));
        assert!(filtered_marks.iter().any(|e| e.id == Id::Leaf(0)));
        assert!(!filtered_marks.iter().any(|e| e.id == Id::Leaf(1)));
        state.nav(KeyCode::Char(' '), 10);
        assert!(state.entries().is_empty());
        assert!(state.selected.is_none());
        state.marked_only = false;
        let mut changed = view();
        changed.rows[0].badge = "new".into();
        state.refresh(changed);
        assert!(state
            .entries()
            .iter()
            .any(|e| e.id == Id::Leaf(0) && e.label.contains("new")));
    }

    #[test]
    fn marked_view_ignores_folds_but_respects_search_and_keeps_marks_by_path() {
        let mut state = State::new(view());
        state.marked.extend([0, 1, 2]);
        state.selected = Some(Id::Folder("src".into()));
        state.nav(KeyCode::Left, 10);
        assert!(state.folded.contains("src"));
        state.next_mark(false);
        assert_eq!(state.selected, Some(Id::Leaf(2)));
        state.marked_only = true;
        state.next_mark(false);
        assert_eq!(state.selected, Some(Id::Leaf(0)));
        state.next_mark(true);
        assert_eq!(state.selected, Some(Id::Leaf(2)));
        state.query = "b.rs".into();
        state.reconcile();
        state.next_mark(false);
        assert_eq!(state.selected, Some(Id::Leaf(1)));
        state.open_batch();
        assert_eq!(state.batch.as_ref().unwrap().hidden, 2);
        state.cancel_batch();
        let mut refreshed = view();
        refreshed.rows.remove(0);
        refreshed.rows.reverse();
        state.refresh(refreshed);
        assert_eq!(state.selected, Some(Id::Leaf(1)));
        assert_eq!(state.view.rows[1].path, "src/b.rs");
        assert_eq!(state.marked, [0, 1].into_iter().collect());
        state.marked_only = false;
        state.query.clear();
        state.reconcile();
        assert!(state.folded.contains("src"));
        assert!(!state.entries().iter().any(|e| e.id == Id::Leaf(1)));
    }

    #[test]
    fn preview_skips_hidden_frames_and_reloads_when_revealed() {
        let mut state = State::new(view());
        let mut calls = Vec::new();
        let mut preview = |path: &str| {
            calls.push(path.to_owned());
            Ok(format!("version {}", calls.len()))
        };
        state.selected = Some(Id::Leaf(0));
        state.prepare_preview(40, 12, Some(&mut preview));
        state.selected = Some(Id::Leaf(1));
        state.prepare_preview(40, 12, Some(&mut preview));
        assert!(state.preview_cache.is_none());
        state.detail_only = true;
        state.prepare_preview(40, 12, Some(&mut preview));
        assert_eq!(state.preview_cache.as_ref().unwrap().1, "version 1");
        state.prepare_preview(80, 24, Some(&mut preview));
        state.help = true;
        state.prepare_preview(120, 40, Some(&mut preview));
        assert!(state.preview_cache.is_none());
        state.help = false;
        state.prepare_preview(12, 3, Some(&mut preview));
        assert!(state.preview_cache.is_none());
        state.prepare_preview(120, 40, Some(&mut preview));
        assert_eq!(state.preview_cache.as_ref().unwrap().1, "version 2");
        state.refresh(view());
        state.prepare_preview(120, 40, Some(&mut preview));
        assert_eq!(calls, ["src/b.rs", "src/b.rs", "src/b.rs"]);
    }

    #[test]
    fn narrow_detail_and_help_have_clear_context() {
        let mut state = State::new(view());
        state.selected = Some(Id::Leaf(0));
        state.detail_only = true;
        let mut out = Vec::new();
        draw(&mut state, &mut out, 35, 10, true).unwrap();
        let frame = String::from_utf8(out).unwrap();
        assert!(frame.contains("DETAIL"));
        assert!(frame.contains("src/a.rs"));
        assert!(frame.contains("q quit ? help"));
        state.help = true;
        let mut out = Vec::new();
        draw(&mut state, &mut out, 35, 10, true).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("Keyboard commands"));
    }

    #[test]
    fn mono_color_policy_and_diff_badges() {
        let view = view();
        let mut state = State::new(view);
        state.color = false;
        let mut out = Vec::new();
        draw(&mut state, &mut out, 100, 20, true).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("\x1b[38;"));
        state.color = true;
        let mut colored = Vec::new();
        draw(&mut state, &mut colored, 100, 20, true).unwrap();
        if color_enabled() {
            assert!(String::from_utf8(colored).unwrap().contains("\x1b[38;"));
        }
        assert_eq!(badge_color(" M"), Some(Color::Yellow));
        assert_eq!(diff_color("+new"), Some(Color::Green));
        assert_eq!(diff_color("-old"), Some(Color::Red));
        assert_eq!(diff_color("@@"), Some(Color::Cyan));
    }

    #[test]
    fn typed_batch_confirmation_lists_hidden_marks_and_cancel_preserves() {
        let mut state = State::new(view());
        state.marked.extend([0, 1]);
        state.query = "a.rs".into();
        state.reconcile();
        state.open_batch();
        let batch = state.batch.as_ref().unwrap();
        assert_eq!(batch.paths, ["src/a.rs", "src/b.rs"]);
        assert_eq!(batch.hidden, 1);
        let mut out = Vec::new();
        draw(&mut state, &mut out, 80, 10, true).unwrap();
        let frame = String::from_utf8(out).unwrap();
        assert!(frame.contains("Confirm stage 2 marked files"));
        assert!(frame.contains("1 hidden by filter/tree"));
        assert!(frame.contains("src/a.rs") && frame.contains("src/b.rs"));
        state.cancel_batch();
        assert_eq!(state.marked, [0, 1].into_iter().collect());
        state.open_batch();
        let mut received = Vec::new();
        state.confirm_batch(&mut |request| {
            received.push(request);
            let mut next = view();
            next.rows.reverse();
            ActionOutcome::Applied(next)
        });
        assert_eq!(
            received,
            [ActionRequest {
                kind: ActionKind::Stage,
                paths: vec!["src/a.rs".into(), "src/b.rs".into()]
            }]
        );
        assert!(state.marked.is_empty());
        assert_eq!(state.query, "a.rs");
    }

    #[test]
    fn batch_rejection_and_unknown_do_not_lose_marks() {
        let mut state = State::new(view());
        state.marked.extend([0, 1]);
        state.open_batch();
        state.confirm_batch(&mut |_| ActionOutcome::Rejected("index lock held".into()));
        assert_eq!(state.marked.len(), 2);
        assert!(!state.mutation_disabled);
        state.open_batch();
        state.confirm_batch(&mut |_| ActionOutcome::Indeterminate("I/O failure".into()));
        assert_eq!(state.marked.len(), 2);
        assert!(state.mutation_disabled);
        state.selected = Some(Id::Leaf(0));
        state.selected_action(ActionKind::Unstage, &mut |_| panic!("must not retry"));
        state.open_batch();
        assert!(state.batch.is_none());
    }

    #[test]
    fn stale_rejection_disables_mutation_and_preserves_marks() {
        let mut state = State::new(view());
        state.marked.extend([0, 1]);
        state.open_batch();
        state.confirm_batch(&mut |_| ActionOutcome::StaleView("index fingerprint changed".into()));
        assert!(state.mutation_disabled);
        assert_eq!(state.marked.len(), 2);
        assert!(state
            .feedback
            .as_ref()
            .unwrap()
            .contains("index unchanged by this action"));
        state.selected = Some(Id::Leaf(0));
        state.selected_action(ActionKind::Unstage, &mut |_| {
            panic!("stale view must not retry")
        });
    }

    #[test]
    fn applied_batch_with_failed_refresh_clears_only_confirmed_marks_and_disables() {
        let mut state = State::new(view());
        state.marked.extend([0, 1]);
        state.open_batch();
        // Additional mark cannot change via the UI modal, but must not disappear
        // if the view model gains it between snapshot and confirmation.
        state.marked.insert(2);
        state.confirm_batch(&mut |_| {
            ActionOutcome::AppliedRefreshFailed("fresh view unavailable".into())
        });
        assert_eq!(state.marked, [2].into_iter().collect());
        assert!(state.mutation_disabled);
        assert!(state
            .feedback
            .as_ref()
            .unwrap()
            .contains("applied; refresh failed"));
    }

    #[test]
    fn unstage_selected_is_single_file_and_never_acts_from_folder_or_search() {
        let mut state = State::new(view());
        state.selected = Some(Id::Folder("src".into()));
        state.selected_action(ActionKind::Unstage, &mut |_| panic!("folder must be inert"));
        state.selected = Some(Id::Leaf(0));
        state.search = true;
        state.selected_action(ActionKind::Unstage, &mut |_| panic!("search must be inert"));
        state.search = false;
        state.help = true;
        state.selected_action(ActionKind::Unstage, &mut |_| panic!("help must be inert"));
        state.help = false;
        state.marked.insert(1);
        state.selected_action(ActionKind::Unstage, &mut |request| {
            assert_eq!(
                request,
                ActionRequest {
                    kind: ActionKind::Unstage,
                    paths: vec!["src/a.rs".into()]
                }
            );
            ActionOutcome::Applied(view())
        });
        assert_eq!(state.marked, [1].into_iter().collect());
    }

    #[test]
    fn stale_hunk_rejection_disables_other_actions_and_preserves_marks() {
        let mut state = State::new(view());
        state.selected = Some(Id::Leaf(0));
        state.marked.insert(1);
        let fixture = |path: &str| HunkSnapshot {
            path: path.into(),
            token: "expected".into(),
            incomplete: None,
            hunks: vec![DiffHunk {
                id: "0".into(),
                old_start: 0,
                new_start: 0,
                old_len: 0,
                new_len: 1,
                lines: vec![DiffLine {
                    kind: DiffKind::Add,
                    old_line: None,
                    new_line: Some(1),
                    text: "new".into(),
                    has_newline: true,
                }],
            }],
        };
        state.open_hunks(&mut |_| Ok(fixture("wrong/path")));
        assert!(state.hunks.is_none());
        state.open_hunks(&mut |path| Ok(fixture(path)));
        state.hunks.as_mut().unwrap().request_confirmation();
        state.confirm_hunk(&mut |request| {
            assert_eq!(request.path, "src/a.rs");
            assert_eq!(request.token, "expected");
            assert_eq!(request.id, "0");
            ActionOutcome::StaleView("changed".into())
        });
        assert!(state.hunks.is_none());
        assert!(state.mutation_disabled);
        assert_eq!(state.marked, [1].into_iter().collect());
        state.open_hunks(&mut |_| panic!("stale view cannot reopen diff"));
        state.selected_action(ActionKind::Stage, &mut |_| {
            panic!("stale view cannot stage")
        });
    }

    #[test]
    fn stale_lines_disable_actions_and_preserve_tree_marks() {
        let mut state = State::new(view());
        state.line_actions = true;
        state.marked.insert(1);
        state.selected = Some(Id::Leaf(0));
        state.open_hunks(&mut |path| {
            Ok(HunkSnapshot {
                path: path.into(),
                token: "expected".into(),
                incomplete: None,
                hunks: vec![DiffHunk {
                    id: "0".into(),
                    old_start: 0,
                    new_start: 0,
                    old_len: 0,
                    new_len: 1,
                    lines: vec![DiffLine {
                        kind: DiffKind::Add,
                        old_line: None,
                        new_line: Some(1),
                        text: "new".into(),
                        has_newline: true,
                    }],
                }],
            })
        });
        let pane = state.hunks.as_mut().unwrap();
        pane.toggle_lines();
        pane.mark_line();
        pane.request_lines_confirmation();
        state.confirm_lines(&mut |request| {
            assert_eq!(
                request.changes,
                [LineChangeId {
                    hunk_id: "0".into(),
                    line_index: 0
                }]
            );
            ActionOutcome::StaleView("changed index".into())
        });
        assert!(state.hunks.is_none());
        assert!(state.mutation_disabled);
        assert_eq!(state.marked, [1].into_iter().collect());
        state.selected_action(ActionKind::Stage, &mut |_| {
            panic!("stale line diff cannot stage")
        });
    }
}

#[cfg(test)]
mod benchmark;

/// Inspect immutable reflog destinations without changing repository state.
pub fn run_reflog(
    title: &str,
    rows: &[(String, String)],
    inspect: impl FnMut(&str) -> Result<Vec<(String, String)>>,
    preview: impl FnMut(&str, &str) -> Result<Vec<String>>,
) -> Result<()> {
    snapshot_browser(&format!("Reflog {title}"), rows, false, inspect, preview)
}

/// Browse verified stash roles by immutable commit, never by a moving selector.
pub fn run_stash_roles(
    stash: &str,
    roles: &[(&str, String, String)],
    inspect: impl FnMut(&str) -> Result<Vec<(String, String)>>,
    preview: impl FnMut(&str, &str) -> Result<Vec<String>>,
) -> Result<()> {
    let rows = roles
        .iter()
        .map(|(role, id, _)| (id.clone(), role.to_string()))
        .collect::<Vec<_>>();
    snapshot_browser(&format!("Stash {stash}"), &rows, true, inspect, preview)
}

fn snapshot_browser(
    title: &str,
    rows: &[(String, String)],
    stash_roles: bool,
    mut inspect: impl FnMut(&str) -> Result<Vec<(String, String)>>,
    mut preview: impl FnMut(&str, &str) -> Result<Vec<String>>,
) -> Result<()> {
    let mut out = io::stdout();
    anyhow::ensure!(
        io::stdin().is_terminal() && out.is_terminal(),
        "reflog browser requires a terminal"
    );
    let _guard = Screen::enter()?;
    let mut selected = 0usize;
    let mut doc: Option<Vec<String>> = None;
    let mut tree: Option<Vec<(String, String)>> = None;
    let mut file = 0usize;
    let mut top = 0usize;
    loop {
        let (w, h) = terminal::size()?;
        let height = usize::from(h.saturating_sub(2)).max(1);
        // Abbreviate only the screen label. All callbacks keep the complete ID.
        let compact = stash_roles && w < 72;
        let header = if compact {
            if tree.is_none() {
                "Stash | Enter inspect  q quit".to_string()
            } else if doc.is_some() {
                format!("{} | blob  Esc back", rows[selected].1)
            } else {
                format!("{} | v/Enter view  Esc back", rows[selected].1)
            }
        } else if doc.is_some() {
            format!("Historical blob {} | Esc back", rows[selected].0)
        } else if tree.is_some() {
            format!(
                "Snapshot {} | j/k move  v/Enter view  Esc back",
                rows[selected].0
            )
        } else {
            format!("{} | j/k move  Enter inspect  q quit", title)
        };
        let mut lines = vec![header];
        if let Some(body) = &doc {
            lines.extend(body.iter().skip(top).take(height).cloned());
        } else if let Some(entries) = &tree {
            for (i, (line, _)) in entries
                .iter()
                .enumerate()
                .skip(file.saturating_sub(height - 1))
                .take(height)
            {
                lines.push(format!("{} {}", if i == file { ">" } else { " " }, line));
            }
        } else {
            let start = selected.saturating_sub(height - 1);
            for (i, (oid, label)) in rows.iter().enumerate().skip(start).take(height) {
                if compact {
                    let cursor = if i == selected { ">" } else { " " };
                    lines.push(format!("{cursor} {label} {:.12}", oid));
                    continue;
                }
                lines.push(format!(
                    "{} {} {}",
                    if i == selected { ">" } else { " " },
                    oid,
                    label
                ));
            }
        }
        queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
        for (y, s) in lines.iter().take(h as usize).enumerate() {
            queue!(
                out,
                MoveTo(0, y as u16),
                Print(
                    clean(s)
                        .chars()
                        .take(usize::from(w.saturating_sub(1)))
                        .collect::<String>()
                )
            )?;
        }
        out.flush()?;
        if let Event::Key(k) = event::read()? {
            if k.kind == KeyEventKind::Release {
                continue;
            }
            if k.code == KeyCode::Char('c') && k.modifiers == KeyModifiers::CONTROL {
                break;
            }
            if !k.modifiers.is_empty() {
                continue;
            }
            match k.code {
                KeyCode::Char('q') => break,
                KeyCode::Esc if doc.is_some() => {
                    doc = None;
                    top = 0
                }
                KeyCode::Esc if tree.is_some() => tree = None,
                KeyCode::Esc => break,
                KeyCode::Enter | KeyCode::Char('v') if tree.is_some() && doc.is_none() => {
                    if let Some((_, path)) = tree
                        .as_ref()
                        .and_then(|t| t.get(file))
                        .filter(|(_, p)| !p.is_empty())
                    {
                        doc = Some(
                            preview(&rows[selected].0, path)
                                .unwrap_or_else(|e| vec![format!("Preview unavailable: {e}")]),
                        );
                        top = 0;
                    }
                }
                KeyCode::Enter if doc.is_none() && !rows.is_empty() => {
                    tree = Some(inspect(&rows[selected].0).unwrap_or_else(|e| {
                        vec![(format!("Snapshot unavailable: {e}"), String::new())]
                    }));
                    file = 0;
                    top = 0
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    if let Some(body) = &doc {
                        top = (top + 1).min(body.len().saturating_sub(height))
                    } else if let Some(entries) = &tree {
                        file = (file + 1).min(entries.len().saturating_sub(1));
                    } else {
                        selected = (selected + 1).min(rows.len().saturating_sub(1))
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if doc.is_some() {
                        top = top.saturating_sub(1)
                    } else if tree.is_some() {
                        file = file.saturating_sub(1);
                    } else {
                        selected = selected.saturating_sub(1)
                    }
                }
                _ => (),
            }
        }
    }
    Ok(())
}

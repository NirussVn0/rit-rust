//! Read-only ref → commit → snapshot drill-down. No checkout or index callbacks.
use super::*;

#[derive(Clone, Debug)]
pub struct HistoryRef {
    pub name: String,
    pub oid: String,
    pub kind: String,
}
#[derive(Clone, Debug)]
pub struct HistoryCommit {
    pub oid: String,
    pub parents: Vec<String>,
    pub subject: String,
}

fn short(oid: &str) -> String {
    oid.chars().take(12).collect()
}
fn stepped(i: usize, key: KeyCode, n: usize, page: usize) -> usize {
    let last = n.saturating_sub(1);
    match key {
        KeyCode::Char('j') | KeyCode::Down => i.saturating_add(1),
        KeyCode::Char('k') | KeyCode::Up => i.saturating_sub(1),
        KeyCode::PageDown => i.saturating_add(page),
        KeyCode::PageUp => i.saturating_sub(page),
        KeyCode::Home => 0,
        KeyCode::End => last,
        _ => i,
    }
    .min(last)
}

// Stable Kahn ordering: every displayed child precedes its displayed parents.
// Original input position is the tie-breaker, never commit dates.
struct HistoryDag {
    rows: Vec<HistoryCommit>,
    positions: BTreeMap<String, usize>,
    boundary: usize,
}
impl HistoryDag {
    fn new(rows: Vec<HistoryCommit>) -> Result<Self> {
        let mut lookup = BTreeMap::new();
        for (i, row) in rows.iter().enumerate() {
            anyhow::ensure!(
                lookup.insert(row.oid.as_str(), i).is_none(),
                "duplicate commit ID"
            );
        }
        let mut children = vec![0usize; rows.len()];
        let mut external = BTreeSet::new();
        for row in &rows {
            let mut seen = BTreeSet::new();
            for p in &row.parents {
                anyhow::ensure!(seen.insert(p.as_str()), "duplicate parent ID");
                if let Some(&i) = lookup.get(p.as_str()) {
                    children[i] += 1;
                } else {
                    external.insert(p.as_str());
                }
            }
        }
        let mut ready = children
            .iter()
            .enumerate()
            .filter_map(|(i, &n)| (n == 0).then_some(i))
            .collect::<BTreeSet<_>>();
        let mut order = Vec::with_capacity(rows.len());
        while let Some(i) = ready.pop_first() {
            order.push(i);
            for p in &rows[i].parents {
                if let Some(&j) = lookup.get(p.as_str()) {
                    children[j] -= 1;
                    if children[j] == 0 {
                        ready.insert(j);
                    }
                }
            }
        }
        anyhow::ensure!(order.len() == rows.len(), "cycle in history data");
        let boundary = external.len();
        let mut source = rows.into_iter().map(Some).collect::<Vec<_>>();
        let rows = order
            .into_iter()
            .map(|i| source[i].take().expect("unique order"))
            .collect::<Vec<_>>();
        let positions = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.oid.clone(), i + 1))
            .collect();
        Ok(Self {
            rows,
            positions,
            boundary,
        })
    }
    fn edges(&self, c: &HistoryCommit) -> String {
        if c.parents.is_empty() {
            return "root".into();
        }
        c.parents
            .iter()
            .map(|p| match self.positions.get(p) {
                Some(n) => format!("#{n}"),
                None => format!("~{}", short(p)),
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[derive(PartialEq)]
enum Pane {
    Commits,
    Refs,
}
struct Browser {
    title: String,
    refs: Vec<HistoryRef>,
    commits: HistoryDag,
    pane: Pane,
    r: usize,
    c: usize,
    tree: Option<State>,
    comparison: Option<String>,
    error: Option<String>,
    offset: usize,
}

impl Browser {
    fn key(
        &mut self,
        key: KeyCode,
        page: usize,
        history: &mut impl FnMut(&str) -> Result<Vec<HistoryCommit>>,
        files: &mut impl FnMut(&str) -> Result<View>,
    ) -> bool {
        if key == KeyCode::Char(']') {
            self.offset = self.offset.saturating_add(page.clamp(4, 20));
            return true;
        }
        if key == KeyCode::Char('[') {
            self.offset = self.offset.saturating_sub(page.clamp(4, 20));
            return true;
        }
        self.offset = 0;
        self.error = None;
        self.comparison = None;
        if key == KeyCode::Char('q') {
            return false;
        }
        if let Some(tree) = &mut self.tree {
            if key == KeyCode::Esc || key == KeyCode::Backspace {
                self.tree = None;
            } else if key != KeyCode::Char(' ') {
                tree.nav(key, page);
            }
            return true;
        }
        match key {
            KeyCode::Char('=') if self.pane == Pane::Refs => {
                if let (Some(r), Some(base)) = (self.refs.get(self.r), self.commits.rows.first()) {
                    let result = history(&r.name).and_then(|rows| {
                        anyhow::ensure!(
                            rows.first().is_some_and(|c| c.oid == r.oid),
                            "ref moved since inventory; reopen history"
                        );
                        let other = HistoryDag::new(rows)?;
                        let relation = if base.oid == r.oid {
                            "equal".to_string()
                        } else if self.commits.boundary != 0 || other.boundary != 0 {
                            "unknown: incomplete history".to_string()
                        } else {
                            let ahead = self
                                .commits
                                .positions
                                .keys()
                                .filter(|k| !other.positions.contains_key(*k))
                                .count();
                            let behind = other
                                .positions
                                .keys()
                                .filter(|k| !self.commits.positions.contains_key(*k))
                                .count();
                            let related = self
                                .commits
                                .positions
                                .keys()
                                .any(|k| other.positions.contains_key(k));
                            format!(
                                "{}ahead {ahead}, behind {behind}",
                                if !related {
                                    "unrelated; "
                                } else if behind == 0 {
                                    "view ahead; "
                                } else if ahead == 0 {
                                    "view can fast-forward; "
                                } else {
                                    "diverged; "
                                }
                            )
                        };
                        Ok(format!(
                            "{relation} | viewed {} vs {} ({})",
                            base.oid, r.oid, r.name
                        ))
                    });
                    match result {
                        Ok(s) => self.comparison = Some(s),
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
            }
            KeyCode::Tab => {
                self.pane = if self.pane == Pane::Commits {
                    Pane::Refs
                } else {
                    Pane::Commits
                }
            }
            KeyCode::Esc if self.pane == Pane::Refs => self.pane = Pane::Commits,
            KeyCode::Esc => return false,
            KeyCode::Enter if self.pane == Pane::Refs => {
                if let Some(r) = self.refs.get(self.r) {
                    match history(&r.name).and_then(|rows| {
                        anyhow::ensure!(
                            rows.first().is_some_and(|c| c.oid == r.oid),
                            "ref moved since inventory; reopen history"
                        );
                        HistoryDag::new(rows)
                    }) {
                        Ok(rows) => {
                            self.commits = rows;
                            self.title = r.name.clone();
                            self.c = 0;
                            self.pane = Pane::Commits;
                        }
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
            }
            KeyCode::Enter => {
                if let Some(c) = self.commits.rows.get(self.c) {
                    match files(&c.oid) {
                        Ok(v) => self.tree = Some(State::new(v)),
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
            }
            _ if self.pane == Pane::Refs => self.r = stepped(self.r, key, self.refs.len(), page),
            _ => self.c = stepped(self.c, key, self.commits.rows.len(), page),
        }
        true
    }
    fn lines(&self, width: usize, height: usize) -> Vec<String> {
        let page = height.saturating_sub(3).max(1);
        let (heading, count, pos, detail, help) = if let Some(s) = &self.tree {
            let entries = s.entries();
            let pos = entries
                .iter()
                .position(|e| Some(&e.id) == s.selected.as_ref())
                .unwrap_or(0);
            let detail = match &s.selected {
                Some(Id::Leaf(i)) => s.view.rows[*i].detail.clone(),
                Some(Id::Folder(path)) => format!("{path}/"),
                None => String::new(),
            };
            (
                format!(
                    "Tree | {} | {}",
                    short(&self.commits.rows[self.c].oid),
                    s.view.title
                ),
                entries.len(),
                pos,
                detail,
                "v view file  d first parent  1-9 choose parent  Esc back",
            )
        } else if self.pane == Pane::Refs {
            (
                "Refs | select a starting point".into(),
                self.refs.len(),
                self.r,
                self.refs
                    .get(self.r)
                    .map(|r| format!("{}  {}", r.kind, r.oid))
                    .unwrap_or_default(),
                if width <= 60 {
                    "i details  = relation  / find  p plan"
                } else {
                    "/ find  Tab history  Enter open  i details  = compare tips  p switch preview  q quit"
                },
            )
        } else {
            (
                format!(
                    "History | {} | DAG: {} outside-prefix",
                    self.title, self.commits.boundary
                ),
                self.commits.rows.len(),
                self.c,
                self.commits
                    .rows
                    .get(self.c)
                    .map(|c| {
                        if c.parents.is_empty() {
                            "Parents: none (root)".into()
                        } else {
                            format!(
                                "Parents: {} | {}",
                                c.parents.join(" "),
                                self.commits.edges(c)
                            )
                        }
                    })
                    .unwrap_or_default(),
                "Tab refs  Enter tree  ~ outside prefix  # row",
            )
        };
        let start = pos.saturating_sub(page / 2).min(count.saturating_sub(page));
        let mut out = vec![format!(
            "{heading}  [{}/{}]",
            if count == 0 { 0 } else { pos + 1 },
            count
        )];
        for i in start..start.saturating_add(page).min(count) {
            let label = if let Some(s) = &self.tree {
                let entries = s.entries();
                let e = &entries[i];
                format!(
                    "{}{}",
                    "  ".repeat(e.depth.min(width)),
                    e.label.trim_start_matches("[ ] ")
                )
            } else if self.pane == Pane::Refs {
                self.refs[i].name.clone()
            } else {
                let c = &self.commits.rows[i];
                if width >= 50 {
                    format!(
                        "#{} {} {} | -> {}",
                        i + 1,
                        short(&c.oid),
                        c.subject,
                        self.commits.edges(c)
                    )
                } else {
                    format!("{}  {}", short(&c.oid), c.subject)
                }
            };
            out.push(format!("{} {label}", if pos == i { ">" } else { " " }));
        }
        if count == 0 {
            out.push("(empty)".into());
        }
        let detail = clean(
            &self
                .error
                .as_ref()
                .map(|e| format!("Error: {e}"))
                .or_else(|| self.comparison.clone())
                .unwrap_or(detail),
        );
        out.push(
            detail
                .chars()
                .skip(
                    self.offset
                        .min(detail.chars().count().saturating_sub(width.max(1) / 2)),
                )
                .collect(),
        );
        out.push(format!("{help}  [/] scroll detail"));
        out.into_iter()
            .take(height)
            .map(|s| crop(&clean(&s), width))
            .collect()
    }
}

/// Ref selection calls `history` with its full name; opening a tree calls
/// `files` with the selected commit's full object ID, never HEAD. Redirected
/// output lists the initial history and its explicit parent edges without loading trees.
pub fn run_history(
    title: &str,
    refs: Vec<HistoryRef>,
    commits: Vec<HistoryCommit>,
    mut history: impl FnMut(&str) -> Result<Vec<HistoryCommit>>,
    mut files: impl FnMut(&str) -> Result<View>,
) -> Result<()> {
    run_history_with_switch(title, refs, commits, &mut history, &mut files, |_, _| {
        anyhow::bail!("switch preview unavailable")
    })
}

/// The preview callback must verify the displayed target OID before returning.
/// This browser never offers an apply action.
pub fn run_history_with_switch(
    title: &str,
    refs: Vec<HistoryRef>,
    commits: Vec<HistoryCommit>,
    history: impl FnMut(&str) -> Result<Vec<HistoryCommit>>,
    files: impl FnMut(&str) -> Result<View>,
    preview: impl FnMut(&str, &str) -> Result<String>,
) -> Result<()> {
    run_history_with_blob(title, refs, commits, history, files, preview, |_, _| {
        anyhow::bail!("blob preview unavailable")
    })
}

/// Inspect the selected immutable tree path without changing tree selection.
/// The blob callback returns a metadata header followed by bounded display lines.
pub fn run_history_with_blob(
    title: &str,
    refs: Vec<HistoryRef>,
    commits: Vec<HistoryCommit>,
    mut history: impl FnMut(&str) -> Result<Vec<HistoryCommit>>,
    mut files: impl FnMut(&str) -> Result<View>,
    mut preview: impl FnMut(&str, &str) -> Result<String>,
    mut blob: impl FnMut(&str, &str) -> Result<Vec<String>>,
) -> Result<()> {
    let commits = HistoryDag::new(commits)?;
    let mut stdout = io::stdout();
    if !io::stdin().is_terminal() || !stdout.is_terminal() {
        writeln!(
            stdout,
            "History | {} | DAG: {} outside-prefix (~)",
            clean(title),
            commits.boundary
        )?;
        for (i, c) in commits.rows.iter().enumerate() {
            writeln!(
                stdout,
                "#{} {} {} | parents: {} | {}",
                i + 1,
                clean(&c.oid),
                clean(&c.subject),
                clean(&c.parents.join(" ")),
                clean(&commits.edges(c))
            )?;
        }
        return Ok(());
    }
    let _guard = Screen::enter()?;
    let all_refs = refs.clone();
    let mut query = String::new();
    let mut editing = false;
    let mut b = Browser {
        title: title.into(),
        refs,
        commits,
        pane: Pane::Commits,
        r: 0,
        c: 0,
        tree: None,
        comparison: None,
        error: None,
        offset: 0,
    };
    let mut document: Option<(String, Vec<String>, usize, usize)> = None;
    loop {
        let (w, h) = terminal::size()?;
        queue!(stdout, MoveTo(0, 0), Clear(ClearType::All))?;
        let lines = if let Some((title, body, scroll, left)) = &document {
            let mut lines = vec![crop(title, w.into())];
            lines.extend(
                body.iter()
                    .skip(*scroll)
                    .take(h.saturating_sub(2).into())
                    .map(|s| crop(&clean(s).chars().skip(*left).collect::<String>(), w.into())),
            );
            lines.push(crop("j/k scroll  h/l pan  PgUp/PgDn  Esc back", w.into()));
            lines.truncate(h.into());
            lines
        } else {
            b.lines(w.into(), h.into())
        };
        for (y, line) in lines.into_iter().enumerate() {
            let line = if y == 0
                && document.is_none()
                && b.pane == Pane::Refs
                && (!query.is_empty() || editing)
            {
                crop(
                    &format!(
                        "Find /{} | {} matches | Esc clear",
                        clean(&query),
                        b.refs.len()
                    ),
                    w.into(),
                )
            } else {
                line
            };
            queue!(stdout, MoveTo(0, y as u16), Print(line))?;
        }
        stdout.flush()?;
        if let Event::Key(k) = event::read()? {
            if k.kind == KeyEventKind::Release {
                continue;
            }
            if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                break;
            }
            if let Some((_, lines, top, left)) = &mut document {
                match k.code {
                    KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('v') => document = None,
                    KeyCode::Char('q') => break,
                    KeyCode::Left | KeyCode::Char('h') => *left = left.saturating_sub(8),
                    KeyCode::Right | KeyCode::Char('l') => {
                        let limit = lines
                            .iter()
                            .map(|s| clean(s).chars().count())
                            .max()
                            .unwrap_or(0)
                            .saturating_sub(1);
                        *left = left.saturating_add(8).min(limit);
                    }
                    key => {
                        let page = usize::from(h.saturating_sub(2)).max(1);
                        *top = stepped(*top, key, lines.len().saturating_sub(page) + 1, page);
                    }
                }
                continue;
            }
            if let (KeyCode::Char(key @ ('d' | '1'..='9')), true, Some(tree)) =
                (k.code, k.modifiers.is_empty(), &b.tree)
            {
                if let Some(Id::Leaf(i)) = tree.selected.as_ref() {
                    let path = &tree.view.rows[*i].path;
                    let commit = &b.commits.rows[b.c];
                    let mut lines = Vec::new();
                    let number = key.to_digit(10).unwrap_or(1) as usize;
                    if let Some(parent) = commit.parents.get(number - 1) {
                        // Each view retains its own verified OID, size and omission notices.
                        // Omit common prefix/suffix, without inferring byte equality
                        // from the display-normalized or truncated preview.
                        let old = blob(parent, path);
                        let new = blob(&commit.oid, path);
                        lines.push(if number == 1 {
                            format!("First parent: {parent}")
                        } else {
                            format!("Parent {number}: {parent}")
                        });
                        lines.push(format!("Selected: {}", commit.oid));
                        match (old, new) {
                            (Ok(old), Ok(new)) => {
                                // The blob callback begins with its metadata header.
                                let (old_header, old) = old
                                    .split_first()
                                    .map_or(("", &[][..]), |(h, body)| (h.as_str(), body));
                                let (new_header, new) = new
                                    .split_first()
                                    .map_or(("", &[][..]), |(h, body)| (h.as_str(), body));
                                lines.push(format!("Parent {old_header}"));
                                lines.push(format!("Selected {new_header}"));
                                let prefix =
                                    old.iter().zip(new).take_while(|(a, b)| a == b).count();
                                let notices = old
                                    .iter()
                                    .chain(new)
                                    .filter(|x| {
                                        x.as_str() == "[preview truncated]"
                                            || x.as_str()
                                                == "[binary or terminal-unsafe content omitted]"
                                    })
                                    .cloned()
                                    .collect::<Vec<_>>();
                                let (old, new) = (&old[prefix..], &new[prefix..]);
                                let suffix = old
                                    .iter()
                                    .rev()
                                    .zip(new.iter().rev())
                                    .take_while(|(a, b)| a == b)
                                    .count();
                                lines.push(format!(
                                    "Preview changes ({} leading, {} trailing lines omitted)",
                                    prefix, suffix
                                ));
                                lines.extend(
                                    old[..old.len() - suffix].iter().map(|x| format!("- {x}")),
                                );
                                lines.extend(
                                    new[..new.len() - suffix].iter().map(|x| format!("+ {x}")),
                                );
                                // Equal omission notices must remain visible.
                                for line in notices {
                                    if !lines.contains(&line) {
                                        lines.push(line);
                                    }
                                }
                            }
                            (Err(e), _) => lines.push(format!("Parent preview unavailable: {e}")),
                            (_, Err(e)) => lines.push(format!("Selected preview unavailable: {e}")),
                        }
                    } else {
                        lines.push(if commit.parents.is_empty() {
                            "Root commit has no parent to compare".into()
                        } else {
                            format!(
                                "No parent {number}: commit has {} parents",
                                commit.parents.len()
                            )
                        });
                    }
                    document = Some((format!("Compare previews | {}", clean(path)), lines, 0, 0));
                }
                continue;
            }
            if k.code == KeyCode::Char('v') && k.modifiers.is_empty() {
                if let Some(s) = &b.tree {
                    if let Some(Id::Leaf(i)) = s.selected.as_ref() {
                        let path = &s.view.rows[*i].path;
                        let oid = &b.commits.rows[b.c].oid;
                        let body = blob(oid, path)
                            .unwrap_or_else(|e| vec![format!("Preview unavailable: {e}")]);
                        document = Some((
                            format!("Blob | {} | {}", short(oid), clean(path)),
                            body,
                            0,
                            0,
                        ));
                    }
                    continue;
                }
            }
            if b.pane == Pane::Refs && b.tree.is_none() {
                if editing || k.code == KeyCode::Char('/') {
                    if !editing {
                        editing = true;
                        query.clear();
                    } else {
                        match k.code {
                            KeyCode::Esc => {
                                query.clear();
                                editing = false;
                            }
                            KeyCode::Enter => {
                                editing = false;
                                b.comparison = None;
                                continue;
                            }
                            KeyCode::Backspace => {
                                query.pop();
                            }
                            KeyCode::Char(c)
                                if !c.is_control()
                                    && query.len() < 128
                                    && !k
                                        .modifiers
                                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                            {
                                query.push(c)
                            }
                            _ => continue,
                        }
                    }
                    b.refs = all_refs
                        .iter()
                        .filter(|r| {
                            let name = r
                                .name
                                .strip_prefix("refs/heads/")
                                .unwrap_or(&r.name)
                                .to_ascii_lowercase();
                            let mut chars = name.chars();
                            query
                                .chars()
                                .all(|c| chars.any(|n| n == c.to_ascii_lowercase()))
                        })
                        .cloned()
                        .collect();
                    b.r = 0;
                    b.offset = 0;
                    b.error = None;
                    b.comparison = editing.then(|| {
                        format!(
                            "Find: {} | {} matches | Enter select, Esc clear",
                            query,
                            b.refs.len()
                        )
                    });
                    continue;
                }
                if k.code == KeyCode::Esc && !query.is_empty() {
                    query.clear();
                    b.refs.clone_from(&all_refs);
                    b.r = 0;
                    b.comparison = None;
                    b.error = None;
                    continue;
                }
            }
            if k.code == KeyCode::Char('i')
                && k.modifiers.is_empty()
                && b.pane == Pane::Refs
                && b.tree.is_none()
            {
                b.key(KeyCode::Char('='), 1, &mut history, &mut files);
                if let (Some(summary), Some(base), Some(target)) =
                    (&b.comparison, b.commits.rows.first(), b.refs.get(b.r))
                {
                    let relation = summary.split_once(" | ").map_or(summary.as_str(), |s| s.0);
                    document = Some((
                        "Branch comparison".into(),
                        vec![
                            relation.to_string(),
                            "Graph only: worktree not checked.".into(),
                            "Viewed snapshot:".into(),
                            base.oid.clone(),
                            "Selected ref:".into(),
                            target.name.clone(),
                            target.oid.clone(),
                        ],
                        0,
                        0,
                    ));
                }
                continue;
            }
            if k.code == KeyCode::Char('p')
                && k.modifiers.is_empty()
                && b.pane == Pane::Refs
                && b.tree.is_none()
            {
                b.error = None;
                b.comparison = None;
                b.offset = 0;
                if let Some(r) = b.refs.get(b.r) {
                    if !r.name.starts_with("refs/heads/") {
                        b.error = Some("select a local branch".into());
                    } else {
                        match preview(&r.name, &r.oid) {
                            Ok(summary) => b.comparison = Some(summary),
                            Err(e) => b.error = Some(e.to_string()),
                        }
                    }
                }
                continue;
            }
            if (k.modifiers.is_empty() || k.modifiers == KeyModifiers::SHIFT)
                && !b.key(
                    k.code,
                    usize::from(h).saturating_sub(3).max(1),
                    &mut history,
                    &mut files,
                )
            {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn commit(id: &str, parents: &[&str]) -> HistoryCommit {
        HistoryCommit {
            oid: id.into(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
            subject: id.into(),
        }
    }
    #[test]
    fn merge_reorders_bfs_prefix_and_shared_parent_once() {
        // BFS can discover a parent via the short route before another child.
        let graph = HistoryDag::new(vec![
            commit("merge", &["base", "side"]),
            commit("base", &["outside"]),
            commit("side", &["base", "outside"]),
        ])
        .unwrap();
        let ids = graph
            .rows
            .iter()
            .map(|c| c.oid.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["merge", "side", "base"]);
        assert_eq!(graph.edges(&graph.rows[0]), "#3,#2");
        assert_eq!(graph.edges(&graph.rows[1]), "#3,~outside");
        assert_eq!(graph.edges(&graph.rows[2]), "~outside");
        assert_eq!(graph.boundary, 1);
    }
    #[test]
    fn reject_invalid_dag() {
        assert!(HistoryDag::new(vec![commit("a", &["b"]), commit("b", &["a"])]).is_err());
        assert!(HistoryDag::new(vec![commit("a", &["a"])]).is_err());
        assert!(HistoryDag::new(vec![commit("a", &[]), commit("a", &[])]).is_err());
        assert!(HistoryDag::new(vec![commit("a", &["hole", "hole"])]).is_err());
    }
    #[test]
    fn empty_navigation_and_limits() {
        assert_eq!(stepped(0, KeyCode::End, 0, 5), 0);
        assert_eq!(stepped(1, KeyCode::PageDown, 3, 9), 2);
        assert_eq!(stepped(1, KeyCode::PageUp, 3, 9), 0);
    }
    #[test]
    fn metadata_safe_and_bounded_at_all_sizes() {
        let b = Browser {
            title: "A\x1b[2J".into(),
            refs: vec![],
            commits: HistoryDag::new(vec![HistoryCommit {
                oid: "opaque".into(),
                parents: vec!["x".into(), "y".into()],
                subject: "bad\n題".into(),
            }])
            .unwrap(),
            pane: Pane::Commits,
            c: 0,
            r: 0,
            comparison: None,
            error: None,
            tree: None,
            offset: 0,
        };
        for h in 0..10 {
            for w in 0..50 {
                let lines = b.lines(w, h);
                assert!(lines.len() <= h);
                assert!(lines
                    .iter()
                    .all(|s| !s.chars().any(char::is_control) && s.width() <= w));
            }
        }
        assert!(b
            .lines(80, 8)
            .iter()
            .any(|s| s.starts_with("Parents: x y | ~x,~y")));
    }
    #[test]
    fn compare_scoped_ref_rejects_moved_and_incomplete_counts() {
        let mut b = Browser {
            title: "snapshot".into(),
            refs: vec![HistoryRef {
                name: "refs/remotes/demo/main".into(),
                oid: "old".into(),
                kind: "tracking".into(),
            }],
            commits: HistoryDag::new(vec![commit("new", &["outside"])]).unwrap(),
            pane: Pane::Refs,
            c: 0,
            r: 0,
            comparison: None,
            error: None,
            tree: None,
            offset: 0,
        };
        b.key(
            KeyCode::Char('='),
            5,
            &mut |_| Ok(vec![commit("old", &[])]),
            &mut |_| panic!(),
        );
        assert!(b
            .comparison
            .as_ref()
            .unwrap()
            .contains("unknown: incomplete"));
        b.key(
            KeyCode::Char('='),
            5,
            &mut |_| Ok(vec![commit("moved", &[])]),
            &mut |_| panic!(),
        );
        assert!(b.error.as_ref().unwrap().contains("ref moved"));
        assert!(b.comparison.is_none());
        b.key(
            KeyCode::Enter,
            5,
            &mut |_| Ok(vec![commit("moved", &[])]),
            &mut |_| panic!(),
        );
        assert!(b.error.as_ref().unwrap().contains("ref moved"));
        assert!(b.pane == Pane::Refs);
        b.commits = HistoryDag::new(vec![commit("new", &[])]).unwrap();
        b.key(
            KeyCode::Char('='),
            5,
            &mut |_| Ok(vec![commit("old", &[])]),
            &mut |_| panic!(),
        );
        assert!(b
            .comparison
            .as_ref()
            .unwrap()
            .contains("unrelated; ahead 1, behind 1"));
    }
    #[test]
    fn read_error_preserves_selection_without_fallback() {
        let mut b = Browser {
            title: "HEAD".into(),
            refs: vec![],
            commits: HistoryDag::new(vec![HistoryCommit {
                oid: "unchanged".into(),
                parents: vec![],
                subject: "a".into(),
            }])
            .unwrap(),
            pane: Pane::Commits,
            c: 0,
            r: 0,
            comparison: None,
            error: None,
            tree: None,
            offset: 0,
        };
        assert!(b.key(KeyCode::Enter, 3, &mut |_| panic!(), &mut |oid| {
            assert_eq!(oid, "unchanged");
            anyhow::bail!("unavailable")
        }));
        assert!(b.tree.is_none() && b.error.as_deref() == Some("unavailable") && b.c == 0);
    }
}

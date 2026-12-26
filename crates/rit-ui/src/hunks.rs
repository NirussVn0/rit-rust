//! Typed, selected-file unstaged hunks. The UI never parses a display patch or
//! applies bytes; the caller must verify the opaque snapshot and hunk identity.
use super::{clean, crop, print_colored};
use anyhow::Result;
use crossterm::{
    cursor::MoveTo,
    event::KeyCode,
    queue,
    style::{Attribute, Color, Print, SetAttribute},
};
use std::{collections::BTreeSet, io::Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Equal,
    Remove,
    Add,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    /// Line content; the explicit newline state must not be inferred from text.
    pub text: String,
    pub has_newline: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub id: String,
    pub old_start: usize,
    pub new_start: usize,
    pub old_len: usize,
    pub new_len: usize,
    pub lines: Vec<DiffLine>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkSnapshot {
    pub path: String,
    /// Opaque backend-issued identity of the complete displayed snapshot.
    pub token: String,
    /// A reason means stage must remain unavailable (binary/large/unsupported).
    pub incomplete: Option<String>,
    pub hunks: Vec<DiffHunk>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkRequest {
    pub path: String,
    pub token: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineChangeId {
    /// Backend hunk identity from the complete displayed snapshot.
    pub hunk_id: String,
    /// Raw zero-based index into the typed hunk's lines; not the visual row.
    pub line_index: usize,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineRequest {
    pub path: String,
    pub token: String,
    pub changes: Vec<LineChangeId>,
}

mod lines;

pub(crate) struct HunkPane {
    pub(crate) snapshot: HunkSnapshot,
    selected: usize,
    scroll: usize,
    horizontal: usize,
    split: bool,
    pub(crate) confirming: bool,
    pub(crate) feedback: Option<String>,
    pub(crate) line_enabled: bool,
    line_selection: Option<lines::LineSelection>,
}

/// An invalid structure can be displayed only as an unavailable snapshot.
fn validate(snapshot: &HunkSnapshot) -> Option<String> {
    if let Some(reason) = &snapshot.incomplete {
        return Some(reason.clone());
    }
    if snapshot.token.is_empty() {
        return Some("Missing complete snapshot identity".into());
    }
    let mut ids = BTreeSet::new();
    for hunk in &snapshot.hunks {
        if hunk.id.is_empty() || !ids.insert(&hunk.id) {
            return Some("Invalid hunk identity".into());
        }
        if !hunk.lines.iter().any(|line| line.kind != DiffKind::Equal) {
            return Some("Hunk has no changed lines".into());
        }
        let mut old = hunk.old_start;
        let mut new = hunk.new_start;
        for line in &hunk.lines {
            let expected_old = if line.kind != DiffKind::Add {
                let Some(next) = old.checked_add(1) else {
                    return Some("Invalid old diff range".into());
                };
                old = next;
                Some(old)
            } else {
                None
            };
            let expected_new = if line.kind != DiffKind::Remove {
                let Some(next) = new.checked_add(1) else {
                    return Some("Invalid new diff range".into());
                };
                new = next;
                Some(new)
            } else {
                None
            };
            if line.old_line != expected_old || line.new_line != expected_new {
                return Some("Invalid typed diff line numbers".into());
            }
        }
        if old - hunk.old_start != hunk.old_len || new - hunk.new_start != hunk.new_len {
            return Some("Invalid typed diff range".into());
        }
    }
    None
}

impl HunkPane {
    pub(crate) fn new(mut snapshot: HunkSnapshot) -> Self {
        snapshot.incomplete = validate(&snapshot);
        Self {
            snapshot,
            selected: 0,
            scroll: 0,
            horizontal: 0,
            split: true,
            confirming: false,
            feedback: None,
            line_enabled: false,
            line_selection: None,
        }
    }

    pub(crate) fn request_confirmation(&mut self) {
        if self.in_line_mode() {
            return;
        }
        if self.snapshot.incomplete.is_some() || self.snapshot.hunks.get(self.selected).is_none() {
            self.feedback = Some("Stage unavailable: requires a complete text hunk".into());
            return;
        }
        self.confirming = true;
        self.feedback = None;
    }

    pub(crate) fn confirmed_request(&mut self) -> Option<HunkRequest> {
        if !self.confirming || self.snapshot.incomplete.is_some() || self.in_line_mode() {
            return None;
        }
        self.confirming = false;
        let hunk = self.snapshot.hunks.get(self.selected)?;
        Some(HunkRequest {
            path: self.snapshot.path.clone(),
            token: self.snapshot.token.clone(),
            id: hunk.id.clone(),
        })
    }

    pub(crate) fn cancel(&mut self) -> bool {
        if self.confirming {
            self.confirming = false;
            self.feedback = Some("Hunk stage canceled; nothing changed".into());
            true
        } else {
            false
        }
    }

    pub(crate) fn nav(&mut self, code: KeyCode) {
        // Once confirmed, selection cannot change; scroll/pan is still safe.
        let before = self.selected;
        let max = self.snapshot.hunks.len().saturating_sub(1);
        match code {
            KeyCode::Char('j') | KeyCode::Char(']') if !self.confirming => {
                self.selected = self.selected.saturating_add(1).min(max)
            }
            KeyCode::Char('k') | KeyCode::Char('[') if !self.confirming => {
                self.selected = self.selected.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('J') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('K') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(10),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Home => {
                self.scroll = 0;
                self.horizontal = 0;
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.horizontal = self.horizontal.saturating_sub(1)
            }
            KeyCode::Right | KeyCode::Char('l') => {
                let mut max = clean(&self.snapshot.path).chars().count();
                if let Some(reason) = &self.snapshot.incomplete {
                    max = max.max(clean(reason).chars().count());
                }
                if let Some(hunk) = self.snapshot.hunks.get(self.selected) {
                    max = max.max(
                        hunk.lines
                            .iter()
                            .map(|line| content(line, 0).chars().count())
                            .max()
                            .unwrap_or(0),
                    );
                }
                self.horizontal = self.horizontal.saturating_add(1).min(max.saturating_sub(1));
            }
            KeyCode::Tab => {
                self.split = !self.split;
                self.scroll = 0;
            }
            _ => {}
        }
        if self.selected != before {
            self.scroll = 0;
            self.horizontal = 0;
            self.feedback = None;
        }
    }
}

type Pair<'a> = (Option<&'a DiffLine>, Option<&'a DiffLine>);

/// Context lines align with themselves. Pair contiguous old/new changes only
/// for display; this alignment is not a patch-splitting or matching algorithm.
fn align(lines: &[DiffLine]) -> Vec<Pair<'_>> {
    let mut pairs = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind == DiffKind::Equal {
            pairs.push((Some(&lines[i]), Some(&lines[i])));
            i += 1;
        } else {
            let start = i;
            while i < lines.len() && lines[i].kind != DiffKind::Equal {
                i += 1;
            }
            let old: Vec<_> = lines[start..i]
                .iter()
                .filter(|l| l.kind == DiffKind::Remove)
                .collect();
            let new: Vec<_> = lines[start..i]
                .iter()
                .filter(|l| l.kind == DiffKind::Add)
                .collect();
            for n in 0..old.len().max(new.len()) {
                pairs.push((old.get(n).copied(), new.get(n).copied()));
            }
        }
    }
    pairs
}

fn marker(kind: DiffKind) -> &'static str {
    match kind {
        DiffKind::Equal => " ",
        DiffKind::Remove => "-",
        DiffKind::Add => "+",
    }
}
fn color(kind: DiffKind, enabled: bool) -> Option<Color> {
    if !enabled {
        return None;
    }
    match kind {
        DiffKind::Equal => None,
        DiffKind::Remove => Some(Color::Red),
        DiffKind::Add => Some(Color::Green),
    }
}

fn content(line: &DiffLine, offset: usize) -> String {
    let mut content = if line.has_newline && line.text.ends_with('\r') {
        format!(
            "{} [CRLF]",
            clean(line.text.strip_suffix('\r').unwrap_or(&line.text))
        )
    } else {
        clean(&line.text)
    };
    if !line.has_newline {
        content.push_str(" [no final newline]");
    }
    content.chars().skip(offset).collect()
}

fn side(line: Option<&DiffLine>, old: bool, offset: usize) -> String {
    let Some(line) = line else {
        return String::new();
    };
    let n = if old { line.old_line } else { line.new_line };
    format!(
        "{:>5} {} {}",
        n.map(|n| n.to_string()).unwrap_or_default(),
        marker(line.kind),
        content(line, offset)
    )
}

fn range(start: usize, len: usize) -> String {
    if len == 0 {
        format!("at {start}")
    } else {
        format!("{}–{}", start.saturating_add(1), start.saturating_add(len))
    }
}

fn unified(line: &DiffLine, offset: usize) -> String {
    format!(
        "{:>5} {:>5} {} {}",
        line.old_line.map(|n| n.to_string()).unwrap_or_default(),
        line.new_line.map(|n| n.to_string()).unwrap_or_default(),
        marker(line.kind),
        content(line, offset)
    )
}

pub(crate) fn draw_hunks(
    pane: &mut HunkPane,
    stdout: &mut impl Write,
    width: usize,
    height: usize,
    colors: bool,
) -> Result<()> {
    if pane.in_line_mode() {
        return lines::draw_lines(pane, stdout, width, height, colors);
    }
    // Minimum size also gates Enter in the caller; never confirm offscreen.
    if width < 32 || height < 7 {
        queue!(
            stdout,
            MoveTo(0, 0),
            Print(crop("Resize / Esc back", width))
        )?;
        stdout.flush()?;
        return Ok(());
    }
    let title = if pane.confirming {
        "CONFIRM STAGE SELECTED HUNK"
    } else {
        "UNSTAGED DIFF · index → worktree"
    };
    queue!(
        stdout,
        MoveTo(0, 0),
        SetAttribute(Attribute::Bold),
        Print(crop(title, width)),
        SetAttribute(Attribute::Reset)
    )?;
    let path: String = clean(&pane.snapshot.path)
        .chars()
        .skip(pane.horizontal)
        .collect();
    queue!(stdout, MoveTo(0, 1), Print(crop(&path, width)))?;
    if let Some(reason) = &pane.snapshot.incomplete {
        queue!(
            stdout,
            MoveTo(0, 2),
            Print(crop("Stage disabled: incomplete or unsupported", width))
        )?;
        let text: String = clean(reason).chars().skip(pane.horizontal).collect();
        queue!(stdout, MoveTo(0, 3), Print(crop(&text, width)))?;
    } else if let Some(hunk) = pane.snapshot.hunks.get(pane.selected) {
        let split = pane.split && width >= 80;
        let pairs = split.then(|| align(&hunk.lines));
        let total = pairs.as_ref().map_or(hunk.lines.len(), Vec::len);
        pane.scroll = pane.scroll.min(total.saturating_sub(1));
        let heading = format!(
            "Hunk {}/{} [ID {}] • {} • row {}/{} • pan {}",
            pane.selected + 1,
            pane.snapshot.hunks.len(),
            clean(&hunk.id),
            if split { "split" } else { "unified" },
            pane.scroll + 1,
            total,
            pane.horizontal
        );
        queue!(stdout, MoveTo(0, 2), Print(crop(&heading, width)))?;
        let ranges = format!(
            "Index {} → Worktree {}",
            range(hunk.old_start, hunk.old_len),
            range(hunk.new_start, hunk.new_len)
        );
        queue!(stdout, MoveTo(0, 3), Print(crop(&ranges, width)))?;
        let visible = height.saturating_sub(if pane.feedback.is_some() { 7 } else { 6 });
        if let Some(pairs) = pairs {
            let left = (width - 1) / 2;
            let right = width - left - 1;
            queue!(
                stdout,
                MoveTo(0, 4),
                Print("INDEX (old)"),
                MoveTo((left + 1) as u16, 4),
                Print("WORKTREE (new)")
            )?;
            for (line, (old, new)) in pairs
                .into_iter()
                .skip(pane.scroll)
                .take(visible)
                .enumerate()
            {
                let y = (line + 5) as u16;
                queue!(stdout, MoveTo(0, y))?;
                print_colored(
                    stdout,
                    &crop(&side(old, true, pane.horizontal), left),
                    old.and_then(|l| color(l.kind, colors)),
                )?;
                queue!(
                    stdout,
                    MoveTo(left as u16, y),
                    Print("│"),
                    MoveTo((left + 1) as u16, y)
                )?;
                print_colored(
                    stdout,
                    &crop(&side(new, false, pane.horizontal), right),
                    new.and_then(|l| color(l.kind, colors)),
                )?;
            }
        } else {
            queue!(stdout, MoveTo(0, 4), Print("  OLD   NEW   DIFF"))?;
            for (n, line) in hunk
                .lines
                .iter()
                .skip(pane.scroll)
                .take(visible)
                .enumerate()
            {
                queue!(stdout, MoveTo(0, (n + 5) as u16))?;
                print_colored(
                    stdout,
                    &crop(&unified(line, pane.horizontal), width),
                    color(line.kind, colors),
                )?;
            }
        }
    } else {
        queue!(stdout, MoveTo(0, 2), Print("No unstaged text hunks"))?;
    }
    if let Some(feedback) = &pane.feedback {
        queue!(
            stdout,
            MoveTo(0, (height - 2) as u16),
            Print(crop(feedback, width))
        )?;
    }
    let footer = if pane.confirming {
        "Enter stage hunk • Esc cancel • arrows scroll"
    } else if pane.snapshot.incomplete.is_some() || pane.snapshot.hunks.is_empty() {
        "Esc back • h/l pan"
    } else if pane.line_enabled && width < 64 {
        "Esc back L lines s hunk j/k h/l"
    } else if pane.line_enabled {
        "Esc back • L line stage • s stage hunk • j/k hunk • arrows scroll • Tab split/unified"
    } else if width < 64 {
        "Esc back s stage j/k hunk ↑↓ h/l"
    } else {
        "Esc back • s stage hunk • j/k hunk • arrows scroll • Tab split/unified • h/l pan"
    };
    queue!(
        stdout,
        MoveTo(0, (height - 1) as u16),
        Print(crop(footer, width))
    )?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn snapshot() -> HunkSnapshot {
        HunkSnapshot {
            path: "src/a.rs".into(),
            token: "expected-fixture".into(),
            incomplete: None,
            hunks: vec![
                DiffHunk {
                    id: "h1".into(),
                    old_start: 0,
                    new_start: 0,
                    old_len: 2,
                    new_len: 2,
                    lines: vec![
                        DiffLine {
                            kind: DiffKind::Equal,
                            old_line: Some(1),
                            new_line: Some(1),
                            text: "context".into(),
                            has_newline: true,
                        },
                        DiffLine {
                            kind: DiffKind::Remove,
                            old_line: Some(2),
                            new_line: None,
                            text: "old\r".into(),
                            has_newline: true,
                        },
                        DiffLine {
                            kind: DiffKind::Add,
                            old_line: None,
                            new_line: Some(2),
                            text: "new".into(),
                            has_newline: false,
                        },
                    ],
                },
                DiffHunk {
                    id: "h2".into(),
                    old_start: 19,
                    new_start: 19,
                    old_len: 0,
                    new_len: 1,
                    lines: vec![DiffLine {
                        kind: DiffKind::Add,
                        old_line: None,
                        new_line: Some(20),
                        text: "second".into(),
                        has_newline: true,
                    }],
                },
            ],
        }
    }

    #[test]
    fn snapshot_bound_single_hunk_and_cancel() {
        let mut pane = HunkPane::new(snapshot());
        assert!(pane.confirmed_request().is_none());
        pane.nav(KeyCode::Char('j'));
        pane.request_confirmation();
        pane.nav(KeyCode::Char('k'));
        assert!(pane.cancel());
        assert!(pane.confirmed_request().is_none());
        pane.request_confirmation();
        assert_eq!(
            pane.confirmed_request(),
            Some(HunkRequest {
                path: "src/a.rs".into(),
                token: "expected-fixture".into(),
                id: "h2".into()
            })
        );
        assert!(pane.confirmed_request().is_none());
    }

    #[test]
    fn incomplete_or_invalid_cannot_stage() {
        let mut data = snapshot();
        data.incomplete = Some("binary".into());
        let mut pane = HunkPane::new(data);
        pane.request_confirmation();
        assert!(pane.confirmed_request().is_none());
        let mut data = snapshot();
        data.hunks[1].id = "h1".into();
        let mut pane = HunkPane::new(data);
        pane.request_confirmation();
        assert!(pane.confirmed_request().is_none());
        let mut data = snapshot();
        data.hunks[0].old_len += 1;
        let mut pane = HunkPane::new(data);
        pane.request_confirmation();
        assert!(pane.confirmed_request().is_none());
    }

    #[test]
    fn split_and_narrow_unified_render_no_final_newline() {
        let mut pane = HunkPane::new(snapshot());
        let mut buf = Vec::new();
        draw_hunks(&mut pane, &mut buf, 100, 20, false).unwrap();
        let frame = String::from_utf8(buf).unwrap();
        assert!(frame.contains("INDEX (old)") && frame.contains("WORKTREE (new)"));
        assert!(frame.contains("- old") && frame.contains("+ new"));
        assert!(frame.contains("[no final newline]"));
        assert!(frame.contains("[CRLF]"));
        let mut buf = Vec::new();
        draw_hunks(&mut pane, &mut buf, 50, 20, false).unwrap();
        let frame = String::from_utf8(buf).unwrap();
        assert!(frame.contains("OLD   NEW   DIFF") && frame.contains("unified"));
    }
}

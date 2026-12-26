//! Explicit raw typed-line selection. The selected IDs are immutable while
//! confirming; context rows and display alignment can never become changes.
use super::{
    clean, color, content, crop, print_colored, unified, DiffKind, HunkPane, LineChangeId,
    LineRequest,
};
use anyhow::Result;
use crossterm::{
    cursor::MoveTo,
    event::KeyCode,
    queue,
    style::{Attribute, Print, SetAttribute},
};
use std::{collections::BTreeSet, io::Write};

pub(super) struct LineSelection {
    cursor: usize,
    marked: BTreeSet<(usize, usize)>,
    confirming: bool,
    confirm_scroll: usize,
}

impl HunkPane {
    pub(crate) fn in_line_mode(&self) -> bool {
        self.line_selection.is_some()
    }

    pub(crate) fn lines_confirming(&self) -> bool {
        self.line_selection.as_ref().is_some_and(|s| s.confirming)
    }

    /// Enter with the first non-context row focused. Closing the mode clears
    /// only transient line selections; no repo action occurs.
    pub(crate) fn toggle_lines(&mut self) {
        if self.confirming || self.lines_confirming() {
            return;
        }
        if self.line_selection.is_some() {
            self.line_selection = None;
            self.scroll = 0;
            self.horizontal = 0;
            self.feedback = Some("Line selection cleared; nothing staged".into());
            return;
        }
        if !self.line_enabled {
            return;
        }
        if self.snapshot.incomplete.is_some() || self.snapshot.hunks.is_empty() {
            self.feedback = Some("Line stage unavailable: requires a complete text diff".into());
            return;
        }
        let cursor = self.snapshot.hunks[self.selected]
            .lines
            .iter()
            .position(|line| line.kind != DiffKind::Equal)
            .unwrap_or(0);
        self.scroll = 0;
        self.horizontal = 0;
        self.feedback = None;
        self.line_selection = Some(LineSelection {
            cursor,
            marked: BTreeSet::new(),
            confirming: false,
            confirm_scroll: 0,
        });
    }

    pub(crate) fn cancel_lines(&mut self) {
        if let Some(selection) = self.line_selection.as_mut() {
            if selection.confirming {
                selection.confirming = false;
                selection.confirm_scroll = 0;
                self.scroll = 0;
                self.horizontal = 0;
                self.feedback = Some("Line stage canceled; selection retained".into());
                return;
            }
        }
        self.toggle_lines();
    }

    pub(crate) fn mark_line(&mut self) {
        let Some(selection) = self.line_selection.as_mut() else {
            return;
        };
        if selection.confirming || self.snapshot.incomplete.is_some() {
            return;
        }
        let Some(line) = self
            .snapshot
            .hunks
            .get(self.selected)
            .and_then(|h| h.lines.get(selection.cursor))
        else {
            return;
        };
        if line.kind == DiffKind::Equal {
            self.feedback = Some("Context row is not a selectable change".into());
            return;
        }
        let identity = (self.selected, selection.cursor);
        if !selection.marked.remove(&identity) {
            selection.marked.insert(identity);
        }
        self.feedback = None;
    }

    pub(crate) fn request_lines_confirmation(&mut self) {
        let Some(selection) = self.line_selection.as_mut() else {
            return;
        };
        if selection.confirming {
            return;
        }
        if self.snapshot.incomplete.is_some() || selection.marked.is_empty() {
            self.feedback = Some("Mark at least one changed row before staging".into());
            return;
        }
        selection.confirming = true;
        selection.confirm_scroll = 0;
        self.horizontal = 0;
        self.feedback = None;
    }

    pub(crate) fn confirmed_lines(&mut self) -> Option<LineRequest> {
        let selection = self.line_selection.as_mut()?;
        if !selection.confirming || self.snapshot.incomplete.is_some() || !self.line_enabled {
            return None;
        }
        selection.confirming = false;
        // Resolve every tuple against the frozen snapshot, never a rendered row.
        let changes: Option<Vec<LineChangeId>> = selection
            .marked
            .iter()
            .map(|&(h, i)| {
                let hunk = self.snapshot.hunks.get(h)?;
                let line = hunk.lines.get(i)?;
                (line.kind != DiffKind::Equal).then(|| LineChangeId {
                    hunk_id: hunk.id.clone(),
                    line_index: i,
                })
            })
            .collect();
        let changes = changes?;
        if changes.is_empty() {
            return None;
        }
        self.scroll = 0;
        Some(LineRequest {
            path: self.snapshot.path.clone(),
            token: self.snapshot.token.clone(),
            changes,
        })
    }

    pub(crate) fn line_nav(&mut self, key: KeyCode) {
        let Some(selection) = self.line_selection.as_mut() else {
            return;
        };
        if selection.confirming {
            let last = selection.marked.len().saturating_sub(1);
            match key {
                KeyCode::Up | KeyCode::Char('k') => {
                    selection.confirm_scroll = selection.confirm_scroll.saturating_sub(1)
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    selection.confirm_scroll = selection.confirm_scroll.saturating_add(1).min(last)
                }
                KeyCode::PageUp => {
                    selection.confirm_scroll = selection.confirm_scroll.saturating_sub(10)
                }
                KeyCode::PageDown => {
                    selection.confirm_scroll = selection.confirm_scroll.saturating_add(10).min(last)
                }
                KeyCode::Home => {
                    selection.confirm_scroll = 0;
                    self.horizontal = 0;
                }
                KeyCode::End => selection.confirm_scroll = last,
                _ => {}
            }
        } else {
            let before = self.selected;
            let last = self.snapshot.hunks[self.selected]
                .lines
                .len()
                .saturating_sub(1);
            match key {
                KeyCode::Char(']') => {
                    self.selected = self
                        .selected
                        .saturating_add(1)
                        .min(self.snapshot.hunks.len().saturating_sub(1))
                }
                KeyCode::Char('[') => self.selected = self.selected.saturating_sub(1),
                KeyCode::Char('j') | KeyCode::Down => {
                    selection.cursor = selection.cursor.saturating_add(1).min(last)
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    selection.cursor = selection.cursor.saturating_sub(1)
                }
                KeyCode::PageDown => {
                    selection.cursor = selection.cursor.saturating_add(10).min(last)
                }
                KeyCode::PageUp => selection.cursor = selection.cursor.saturating_sub(10),
                KeyCode::Home => {
                    selection.cursor = 0;
                    self.horizontal = 0;
                }
                KeyCode::End => selection.cursor = last,
                _ => {}
            }
            if before != self.selected {
                selection.cursor = self.snapshot.hunks[self.selected]
                    .lines
                    .iter()
                    .position(|line| line.kind != DiffKind::Equal)
                    .unwrap_or(0);
                self.scroll = 0;
                self.horizontal = 0;
                self.feedback = None;
            }
        }
        match key {
            KeyCode::Left | KeyCode::Char('h') => {
                self.horizontal = self.horizontal.saturating_sub(1)
            }
            KeyCode::Right | KeyCode::Char('l') => {
                let mut max = clean(&self.snapshot.path).chars().count();
                if selection.confirming {
                    for &(h, i) in &selection.marked {
                        if let Some(line) = self
                            .snapshot
                            .hunks
                            .get(h)
                            .and_then(|hunk| hunk.lines.get(i))
                        {
                            max = max.max(content(line, 0).chars().count());
                        }
                    }
                } else {
                    max = max.max(
                        self.snapshot.hunks[self.selected]
                            .lines
                            .iter()
                            .map(|line| content(line, 0).chars().count())
                            .max()
                            .unwrap_or(0),
                    );
                }
                self.horizontal = self.horizontal.saturating_add(1).min(max.saturating_sub(1));
            }
            _ => {}
        }
    }
}

pub(super) fn draw_lines(
    pane: &mut HunkPane,
    stdout: &mut impl Write,
    width: usize,
    height: usize,
    colors: bool,
) -> Result<()> {
    if width < 32 || height < 7 {
        queue!(
            stdout,
            MoveTo(0, 0),
            Print(crop("Resize / Esc cancel", width))
        )?;
        stdout.flush()?;
        return Ok(());
    }
    let selection = pane.line_selection.as_mut().expect("line mode");
    let title = if selection.confirming {
        "CONFIRM STAGE SELECTED LINES"
    } else {
        "LINE STAGING · unified diff"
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
    let current = selection
        .marked
        .iter()
        .filter(|&&(h, _)| h == pane.selected)
        .count();
    let hidden = selection.marked.len() - current;
    let stats = format!(
        "{} marked • {} in other hunks • pan {}",
        selection.marked.len(),
        hidden,
        pane.horizontal
    );
    queue!(stdout, MoveTo(0, 2), Print(crop(&stats, width)))?;
    let visible = height.saturating_sub(if pane.feedback.is_some() { 6 } else { 5 });
    if selection.confirming {
        let heading = format!(
            "Exact IDs (hunk:raw line index, 0-based) • row {}/{}",
            selection.confirm_scroll + 1,
            selection.marked.len()
        );
        queue!(stdout, MoveTo(0, 3), Print(crop(&heading, width)))?;
        for (row, &(h, i)) in selection
            .marked
            .iter()
            .skip(selection.confirm_scroll)
            .take(visible)
            .enumerate()
        {
            let hunk = &pane.snapshot.hunks[h];
            let line = &hunk.lines[i];
            let text = format!(
                "ID {}:{} {}",
                clean(&hunk.id),
                i,
                unified(line, pane.horizontal)
            );
            queue!(stdout, MoveTo(0, (row + 4) as u16))?;
            print_colored(stdout, &crop(&text, width), color(line.kind, colors))?;
        }
    } else {
        let hunk = &pane.snapshot.hunks[pane.selected];
        pane.scroll = pane.scroll.min(selection.cursor);
        if selection.cursor >= pane.scroll + visible.max(1) {
            pane.scroll = selection.cursor + 1 - visible.max(1);
        }
        let heading = format!(
            "Hunk {}/{} [ID {}] raw row {} of {}",
            pane.selected + 1,
            pane.snapshot.hunks.len(),
            clean(&hunk.id),
            selection.cursor,
            hunk.lines.len()
        );
        queue!(stdout, MoveTo(0, 3), Print(crop(&heading, width)))?;
        for (i, line) in hunk
            .lines
            .iter()
            .enumerate()
            .skip(pane.scroll)
            .take(visible)
        {
            let active = i == selection.cursor;
            let mark = if line.kind == DiffKind::Equal {
                "CTX"
            } else if selection.marked.contains(&(pane.selected, i)) {
                "[x]"
            } else {
                "[ ]"
            };
            let text = format!(
                "{}{} #{i} {}",
                if active { ">" } else { " " },
                mark,
                unified(line, pane.horizontal)
            );
            queue!(stdout, MoveTo(0, (i - pane.scroll + 4) as u16))?;
            if active {
                queue!(stdout, SetAttribute(Attribute::Reverse))?;
            }
            print_colored(
                stdout,
                &crop(&text, width),
                if active {
                    None
                } else {
                    color(line.kind, colors)
                },
            )?;
            if active {
                queue!(stdout, SetAttribute(Attribute::Reset))?;
            }
        }
    }
    if let Some(feedback) = &pane.feedback {
        queue!(
            stdout,
            MoveTo(0, (height - 2) as u16),
            Print(crop(feedback, width))
        )?;
    }
    let footer = if selection.confirming {
        "Enter stage lines • Esc cancel • j/k scroll h/l pan"
    } else if width < 64 {
        "Space mark s review [/] hunk Esc"
    } else {
        "Space mark • s review • j/k row • [/] hunk • h/l pan • Esc/L leave"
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
    use crate::hunks::tests::snapshot;

    fn enabled() -> HunkPane {
        let mut pane = HunkPane::new(snapshot());
        pane.line_enabled = true;
        pane
    }

    #[test]
    fn raw_ids_across_hunks_context_and_cancel() {
        let mut pane = enabled();
        pane.toggle_lines();
        assert!(pane.in_line_mode());
        pane.line_nav(KeyCode::Char('k'));
        pane.mark_line();
        assert!(pane.feedback.as_ref().unwrap().contains("Context row"));
        pane.line_nav(KeyCode::Char('j'));
        pane.line_nav(KeyCode::Char('j'));
        pane.mark_line(); // h1 raw index 2 (added)
        pane.line_nav(KeyCode::Char(']'));
        pane.mark_line(); // h2 raw index 0 (added)
        pane.request_lines_confirmation();
        let mut output = Vec::new();
        draw_lines(&mut pane, &mut output, 100, 20, false).unwrap();
        let frame = String::from_utf8(output).unwrap();
        assert!(frame.contains("2 marked") && frame.contains("1 in other hunks"));
        assert!(frame.contains("ID h1:2") && frame.contains("ID h2:0"));
        pane.line_nav(KeyCode::Char('[')); // confirmation cannot switch hunk
        pane.mark_line(); // confirmation cannot alter marks
        pane.cancel_lines();
        assert!(pane.confirmed_lines().is_none());
        pane.request_confirmation(); // hunk API must remain inert in line mode
        assert!(pane.confirmed_request().is_none());
        pane.request_lines_confirmation();
        let req = pane.confirmed_lines().unwrap();
        assert_eq!(req.path, "src/a.rs");
        assert_eq!(req.token, "expected-fixture");
        assert_eq!(
            req.changes,
            [
                LineChangeId {
                    hunk_id: "h1".into(),
                    line_index: 2
                },
                LineChangeId {
                    hunk_id: "h2".into(),
                    line_index: 0
                },
            ]
        );
        assert!(pane.confirmed_lines().is_none());
        // A rejected request can be reviewed again without losing selected IDs.
        pane.request_lines_confirmation();
        assert_eq!(pane.confirmed_lines(), Some(req));
        pane.cancel_lines();
        assert!(!pane.in_line_mode());
        pane.toggle_lines();
        pane.request_lines_confirmation();
        assert!(pane.confirmed_lines().is_none());
    }

    #[test]
    fn incomplete_and_old_api_have_no_line_selection() {
        let mut pane = HunkPane::new(snapshot());
        pane.toggle_lines();
        assert!(!pane.in_line_mode());
        let mut incomplete = snapshot();
        incomplete.incomplete = Some("binary".into());
        let mut pane = HunkPane::new(incomplete);
        pane.line_enabled = true;
        pane.toggle_lines();
        assert!(!pane.in_line_mode());
        assert!(pane.confirmed_lines().is_none());
    }

    #[test]
    fn line_mode_always_unified_and_context_explicit() {
        let mut pane = enabled();
        pane.toggle_lines();
        let mut output = Vec::new();
        draw_lines(&mut pane, &mut output, 100, 20, false).unwrap();
        let frame = String::from_utf8(output).unwrap();
        assert!(frame.contains("LINE STAGING · unified diff"));
        assert!(frame.contains("CTX #0"));
        assert!(frame.contains(">[ ] #1"));
        assert!(!frame.contains("INDEX (old)"));
    }
}

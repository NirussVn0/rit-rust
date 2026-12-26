use rit_ui::{Row, View};
fn main() -> anyhow::Result<()> {
    let view = View {
        title: "RIT Tree Demo".into(),
        rows: vec![
            Row {
                path: "src/main.rs".into(),
                badge: "M".into(),
                detail: "Modified fixture".into(),
            },
            Row {
                path: "src/lib.rs".into(),
                badge: "A".into(),
                detail: "Added fixture".into(),
            },
            Row {
                path: "README.md".into(),
                badge: "?".into(),
                detail: "Untracked fixture".into(),
            },
        ],
    };
    if std::env::args().any(|arg| arg == "--line-actions") {
        let mut current = view.clone();
        rit_ui::run_with_line_actions(
            view,
            |path| Ok(format!("Lazy preview of {path}")),
            |_| rit_ui::ActionOutcome::Rejected("fixture whole-file action not permitted".into()),
            |path| {
                let mut diff = fixture_diff(path);
                if let Some(hunk) = diff.hunks.first_mut() {
                    for line in &mut hunk.lines {
                        line.old_line = line.old_line.map(|n| n + 1);
                        line.new_line = line.new_line.map(|n| n + 1);
                    }
                    hunk.lines.insert(
                        0,
                        rit_ui::DiffLine {
                            kind: rit_ui::DiffKind::Equal,
                            old_line: Some(1),
                            new_line: Some(1),
                            text: "context fixture".into(),
                            has_newline: true,
                        },
                    );
                    hunk.old_len += 1;
                    hunk.new_len += 1;
                }
                Ok(diff)
            },
            |_| rit_ui::ActionOutcome::Rejected("fixture hunk callback not permitted".into()),
            move |request| {
                if request.token != format!("fixture:{}", request.path) {
                    return rit_ui::ActionOutcome::Indeterminate("incorrect fixture token".into());
                }
                if request.path == "src/lib.rs" {
                    return rit_ui::ActionOutcome::StaleView("fixture changed index".into());
                }
                if request.path != "src/main.rs"
                    || request.changes
                        != [
                            rit_ui::LineChangeId {
                                hunk_id: "0".into(),
                                line_index: 2,
                            },
                            rit_ui::LineChangeId {
                                hunk_id: "1".into(),
                                line_index: 0,
                            },
                        ]
                {
                    return rit_ui::ActionOutcome::Rejected(
                        "fixture expected exact two selected raw IDs".into(),
                    );
                }
                current.rows[0].badge = "MM".into();
                current.rows[0].detail =
                    "Simulated selected line fixture (no disk mutation)".into();
                rit_ui::ActionOutcome::Applied(current.clone())
            },
        )
    } else if std::env::args().any(|arg| arg == "--hunk-actions") {
        let mut current = view.clone();
        rit_ui::run_with_hunk_actions(
            view,
            |path| Ok(format!("Lazy preview of {path}")),
            |_| rit_ui::ActionOutcome::Rejected("fixture whole-file action not permitted".into()),
            |path| Ok(fixture_diff(path)),
            move |request| {
                if request.token != format!("fixture:{}", request.path) {
                    return rit_ui::ActionOutcome::Indeterminate("incorrect fixture token".into());
                }
                if request.path == "src/lib.rs" {
                    return rit_ui::ActionOutcome::StaleView("fixture changed index".into());
                }
                if request.path != "src/main.rs" || request.id != "1" {
                    return rit_ui::ActionOutcome::Rejected(
                        "fixture expected the selected second hunk only".into(),
                    );
                }
                current.rows[0].badge = "MM".into();
                current.rows[0].detail =
                    "Simulated selected hunk fixture (no disk mutation)".into();
                rit_ui::ActionOutcome::Applied(current.clone())
            },
        )
    } else if std::env::args().any(|arg| arg == "--repo-actions") {
        let mut current = view.clone();
        rit_ui::run_with_repo_actions(
            view,
            |path| Ok(format!("Lazy preview of {path}")),
            move |request| {
                if request.kind == rit_ui::ActionKind::Stage
                    && request.paths.iter().any(|p| p == "README.md")
                {
                    return rit_ui::ActionOutcome::Rejected("fixture rejects README.md".into());
                }
                for row in &mut current.rows {
                    if request.paths.contains(&row.path) {
                        row.badge = match request.kind {
                            rit_ui::ActionKind::Stage => "STAGED",
                            rit_ui::ActionKind::Unstage => "UNSTAGED",
                        }
                        .into();
                        row.detail = "Simulated fixture action (no disk mutation)".into();
                    }
                }
                rit_ui::ActionOutcome::Applied(current.clone())
            },
        )
    } else if std::env::args().any(|arg| arg == "--actions") {
        let original = view.clone();
        rit_ui::run_interactive(
            view,
            |path| Ok(format!("Lazy preview of {path}")),
            move |path| {
                if path != "src/main.rs" {
                    anyhow::bail!("fixture refuses {path}");
                }
                let mut updated = original.clone();
                updated.rows[0].badge = "STAGED".into();
                updated.rows[0].detail = "Simulated fixture stage (no disk mutation)".into();
                Ok(updated)
            },
        )
    } else {
        rit_ui::run(view)
    }
}

fn fixture_diff(path: &str) -> rit_ui::HunkSnapshot {
    use rit_ui::{DiffHunk, DiffKind, DiffLine, HunkSnapshot};
    let hunk = |id: usize, start: usize, old: &str, new: &str, has_newline| DiffHunk {
        id: id.to_string(),
        old_start: start,
        new_start: start,
        old_len: 1,
        new_len: 1,
        lines: vec![
            DiffLine {
                kind: DiffKind::Remove,
                old_line: Some(start + 1),
                new_line: None,
                text: old.into(),
                has_newline: true,
            },
            DiffLine {
                kind: DiffKind::Add,
                old_line: None,
                new_line: Some(start + 1),
                text: new.into(),
                has_newline,
            },
        ],
    };
    HunkSnapshot {
        path: path.into(),
        token: format!("fixture:{path}"),
        incomplete: (path == "README.md").then(|| "binary fixture".to_owned()),
        hunks: if path == "README.md" {
            Vec::new()
        } else {
            vec![
                hunk(0, 0, "old first\r", "new first", true),
                hunk(1, 20, "old second", "new second", false),
            ]
        },
    }
}

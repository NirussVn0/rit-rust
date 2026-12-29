//! Worktree executable-bit parity, checked with stock Git in disposable repositories.
#![cfg(unix)]
use rit_core::{DiffChangeId, DiffLineKind, HunkSet, Repository};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Oracle",
            "-c",
            "user.email=o@example.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
}
fn index_mode(dir: &Path, name: &str) -> String {
    git(dir, &["ls-files", "--stage", "--", name])
        .split_ascii_whitespace()
        .next()
        .unwrap()
        .into()
}

#[test]
fn trusted_mode_uses_only_owner_execute_like_git() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let repo = Repository::init(d, false).unwrap();
    for bits in [0o644, 0o645, 0o654, 0o655, 0o744, 0o755] {
        for name in ["native", "stock"] {
            fs::write(d.join(name), "payload\n").unwrap();
            mode(&d.join(name), bits);
        }
        git(d, &["add", "--", "stock"]);
        repo.add(Path::new("native")).unwrap();
        assert_eq!(index_mode(d, "native"), index_mode(d, "stock"), "{bits:o}");
    }
}

#[test]
fn untrusted_mode_preserves_tracked_index_and_ignores_new_exec_bits() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let repo = Repository::init(d, false).unwrap();
    fs::create_dir(d.join("bin")).unwrap();
    let file = "bin/runner";
    fs::write(d.join(file), "first\n").unwrap();
    mode(&d.join(file), 0o755);
    git(d, &["add", "--", file]);
    git(d, &["commit", "-qm", "base"]);
    // Change config after Repository::open, as can happen during a TUI session.
    git(d, &["config", "core.filemode", "false"]);
    mode(&d.join(file), 0o644);
    assert_eq!(git(d, &["status", "--porcelain"]), "");
    assert!(repo.status().unwrap().is_empty());
    assert!(!repo.preview(file).unwrap().contains("Mode:"));
    let snap = repo.diff_snapshot(file).unwrap();
    assert_eq!(snap.worktree.mode, Some(0o100755));
    assert!(matches!(snap.unstaged, HunkSet::Complete(ref hunks) if hunks.is_empty()));

    fs::write(d.join(file), "first\nsecond\n").unwrap();
    let snap = repo.diff_snapshot(file).unwrap();
    assert!(matches!(snap.unstaged, HunkSet::Complete(ref h) if h.len() == 1));
    // The same bytes become a true mode change if the policy changes before staging.
    let before = fs::read(d.join(".git/index")).unwrap();
    git(d, &["config", "core.filemode", "true"]);
    assert!(repo.stage_hunks(&snap, &[0]).is_err());
    assert_eq!(fs::read(d.join(".git/index")).unwrap(), before);
    git(d, &["config", "core.filemode", "false"]);
    repo.stage_hunks(&snap, &[0]).unwrap();
    assert_eq!(git(d, &["show", ":bin/runner"]), "first\nsecond\n");
    assert_eq!(index_mode(d, file), "100755");

    fs::write(d.join(file), "first\nsecond\nthird\nfourth\n").unwrap();
    let snap = repo.diff_snapshot(file).unwrap();
    let HunkSet::Complete(hunks) = &snap.unstaged else {
        panic!("expected a text diff")
    };
    let h = &hunks[0];
    let line_index = h
        .lines
        .iter()
        .position(|line| line.kind == DiffLineKind::Added && line.bytes == b"fourth\n")
        .unwrap();
    repo.stage_lines(
        &snap,
        &[DiffChangeId {
            hunk_id: h.id,
            line_index,
        }],
    )
    .unwrap();
    assert_eq!(git(d, &["show", ":bin/runner"]), "first\nsecond\nfourth\n");
    assert_eq!(index_mode(d, file), "100755");

    // Full-file staging also preserves the index mode, not the old HEAD mode.
    git(d, &["update-index", "--chmod=-x", "--", file]);
    fs::write(d.join(file), "third\n").unwrap();
    mode(&d.join(file), 0o755);
    repo.add(Path::new(file)).unwrap();
    assert_eq!(index_mode(d, file), "100644");
    for name in ["native", "stock"] {
        fs::write(d.join(name), "new\n").unwrap();
        mode(&d.join(name), 0o755);
    }
    git(d, &["add", "--", "stock"]);
    repo.add(Path::new("native")).unwrap();
    assert_eq!(index_mode(d, "native"), index_mode(d, "stock"));
    fs::remove_file(d.join(file)).unwrap();
    repo.add(Path::new(file)).unwrap();
    assert!(git(d, &["ls-files", "--stage", "--", file]).is_empty());
    fs::write(d.join(file), "again\n").unwrap();
    mode(&d.join(file), 0o755);
    repo.add(Path::new(file)).unwrap();
    assert_eq!(index_mode(d, file), "100644"); // no indexed mode; don't copy executable HEAD
    git(d, &["fsck", "--full", "--strict"]);
}

#[test]
fn local_config_sections_comments_and_rejection_do_not_rewrite_index() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let repo = Repository::init(d, false).unwrap();
    let cfg = d.join(".git/config");
    let original = fs::read_to_string(&cfg).unwrap();
    fs::write(d.join("f"), "base\n").unwrap();
    mode(&d.join("f"), 0o755);
    repo.add(Path::new("f")).unwrap();
    mode(&d.join("f"), 0o644);
    let before = fs::read(d.join(".git/index")).unwrap();
    for snippet in [
        "[core]\nfilemode=no\n",
        "[CORE] FileMode = \"Off\" ; note\n",
        "[core]\nfilemode=0\n[other]\nfilemode=true\n",
        "[core]\nfilemode=true\nfilemode=\n[core \"else\"]\nfilemode=true\n",
        "[core]\nfilemode\n[alias]\nx = continued \\\n[core]\nfilemode=false\n",
        "[alias]\nx = \"#\\\n[core]\"\nfilemode=false\n",
        "[alias]\nx = one # not a continuation\\\n[core]\nfilemode=yes\n",
    ] {
        fs::write(&cfg, format!("{original}{snippet}")).unwrap();
        let stock = git(d, &["config", "--bool", "--get", "core.filemode"]);
        let expected_mode = if stock.trim() == "true" {
            0o100644
        } else {
            0o100755
        };
        assert_eq!(
            repo.diff_snapshot("f").unwrap().worktree.mode,
            Some(expected_mode),
            "{snippet}"
        );
        assert_eq!(fs::read(d.join(".git/index")).unwrap(), before);
    }
    fs::write(&cfg, "\u{feff}[CoRe] fIleMode = false # first line\r\n").unwrap();
    assert_eq!(
        git(d, &["config", "--bool", "--get", "core.filemode"]).trim(),
        "false"
    );
    assert_eq!(
        repo.diff_snapshot("f").unwrap().worktree.mode,
        Some(0o100755)
    );
    for value in ["maybe", "\"true#not-a-comment\"", "fa\\\nlse"] {
        fs::write(&cfg, format!("{original}[core]\nfilemode = {value}\n")).unwrap();
        assert!(repo.add(Path::new("f")).is_err());
        assert_eq!(fs::read(d.join(".git/index")).unwrap(), before);
    }
}

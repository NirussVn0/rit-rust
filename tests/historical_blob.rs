use std::{fs, path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Oracle",
            "-c",
            "user.email=oracle@example.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
#[test]
fn exact_verified_history_cli_oracle() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    git(p, &["init", "-b", "main"]);
    fs::create_dir(p.join("dir")).unwrap();
    fs::write(p.join("dir/readme"), "old 🦀\n").unwrap();
    fs::write(p.join("big"), format!("{}🦀", "x".repeat(8191))).unwrap();
    fs::write(p.join("crlf"), b"win\r\nline\r\n").unwrap();
    fs::write(p.join("lonecr"), b"one\rtwo").unwrap();
    fs::write(p.join("binary"), [0xff, 0x1b]).unwrap();
    fs::write(p.join("unsafe"), format!("{}\x1b[2J", "x".repeat(8192))).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("dir/readme", p.join("link")).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "first"]);
    let revision = String::from_utf8(git(p, &["rev-parse", "HEAD"])).unwrap();
    let rev = revision.trim();
    git(
        p,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{rev},nested"),
        ],
    );
    git(p, &["commit", "-m", "gitlink"]);
    let with_gitlink = String::from_utf8(git(p, &["rev-parse", "HEAD"])).unwrap();
    let rev = with_gitlink.trim();
    // Keep mixed modes in the selected historical commit, not the active index:
    // stock RIT rejects a live index with unsupported modes for every command.
    git(p, &["rm", "--cached", "nested"]);
    #[cfg(unix)]
    git(p, &["rm", "--cached", "link"]);
    fs::write(p.join("dir/readme"), "staged").unwrap();
    git(p, &["add", "dir/readme"]);
    fs::write(p.join("dir/readme"), "unstaged").unwrap();
    git(p, &["gc", "--prune=now"]);
    let inventory = rit_core::Repository::open(p)
        .unwrap()
        .historical_tree(rev, 32)
        .unwrap();
    assert!(inventory
        .iter()
        .any(|e| e.path == "nested" && e.kind == "gitlink"));
    #[cfg(unix)]
    assert!(inventory
        .iter()
        .any(|e| e.path == "link" && e.kind == "symlink"));
    let idx = fs::read(p.join(".git/index")).unwrap();
    let show = |commit: &str, path: &str| {
        Command::new(env!("CARGO_BIN_EXE_rit"))
            .current_dir(p)
            .args(["show-file", commit, path])
            .output()
            .unwrap()
    };
    let raw = |path: &str| {
        Command::new(env!("CARGO_BIN_EXE_rit"))
            .current_dir(p)
            .args(["show-file", "--raw", rev, path])
            .output()
            .unwrap()
    };
    for path in ["dir/readme", "crlf", "big", "binary", "unsafe", "lonecr"] {
        let o = raw(path);
        assert!(o.status.success());
        assert_eq!(o.stdout, git(p, &["show", &format!("{rev}:{path}")]));
    }
    for path in ["dir", "missing", "nested", "../escape"] {
        let o = raw(path);
        assert!(!o.status.success());
        assert!(o.stdout.is_empty());
    }
    let out = show(rev, "dir/readme");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected = git(p, &["show", &format!("{rev}:dir/readme")]);
    assert!(out.stdout.ends_with(&expected));
    let oid = String::from_utf8(git(p, &["rev-parse", &format!("{rev}:dir/readme")])).unwrap();
    assert!(String::from_utf8(out.stdout).unwrap().contains(oid.trim()));
    assert!(show(rev, "crlf").stdout.ends_with(b"win\nline\n"));
    for path in ["binary", "unsafe", "lonecr"] {
        let o = show(rev, path);
        assert!(o.status.success());
        assert!(o.stdout.len() < 160);
        assert!(o.stdout.ends_with(b"omitted]\n"));
    }
    let o = show(rev, "big");
    assert!(o.status.success());
    assert!(String::from_utf8(o.stdout)
        .unwrap()
        .ends_with("[preview truncated]\n"));
    for path in [
        "dir",
        "missing",
        "nested",
        "nested/child",
        "../dir/readme",
        "/dir/readme",
        "dir//readme",
    ] {
        assert!(!show(rev, path).status.success(), "{path}");
    }
    #[cfg(unix)]
    assert!(!show(rev, "link").status.success());
    assert!(!show("HEAD", "dir/readme").status.success());
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), idx);
    assert_eq!(fs::read(p.join("dir/readme")).unwrap(), b"unstaged");
    assert_eq!(git(p, &["rev-parse", "HEAD"]), with_gitlink.as_bytes());
}

#[test]
fn corrupt_loose_blob_yields_no_preview_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    git(p, &["init", "-b", "main"]);
    fs::write(p.join("data"), b"first").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "snapshot"]);
    let rev = String::from_utf8(git(p, &["rev-parse", "HEAD"])).unwrap();
    let oid = String::from_utf8(git(p, &["rev-parse", "HEAD:data"])).unwrap();
    fs::write(p.join("other"), b"other").unwrap();
    let other = String::from_utf8(git(p, &["hash-object", "-w", "other"])).unwrap();
    let obj = |id: &str| p.join(".git/objects").join(&id[0..2]).join(&id[2..]);
    // Swap a syntactically valid object at the selected path in a disposable repo.
    let wrong = fs::read(obj(other.trim())).unwrap();
    fs::remove_file(obj(oid.trim())).unwrap();
    fs::write(obj(oid.trim()), wrong).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rit"))
        .current_dir(p)
        .args(["show-file", rev.trim(), "data"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}

use std::{
    path::Path,
    process::{Command, Output},
};
use tempfile::TempDir;

fn run(bin: &str, cwd: &Path, args: &[&str]) -> Output {
    let output = Command::new(bin)
        .current_dir(cwd)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Oracle")
        .env("GIT_AUTHOR_EMAIL", "oracle@example.invalid")
        .env("GIT_COMMITTER_NAME", "Oracle")
        .env("GIT_COMMITTER_EMAIL", "oracle@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("run binary");
    assert!(
        output.status.success(),
        "{bin} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}
fn git(cwd: &Path, args: &[&str]) -> Output {
    run("git", cwd, args)
}
fn rit(cwd: &Path, args: &[&str]) -> Output {
    run(env!("CARGO_BIN_EXE_rit"), cwd, args)
}
fn host(cwd: &Path, args: &[&str]) -> Output {
    run(env!("CARGO_BIN_EXE_rithost"), cwd, args)
}

#[test]
fn clone_edit_push_then_stock_clone() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join("host")).unwrap();
    host(root, &["--root", "host", "create", "demo"]);
    let bare = root.join("host/demo.git");
    assert!(bare.join("HEAD").is_file());
    git(root, &["init", "-b", "main", "original"]);
    let original = root.join("original");
    std::fs::write(original.join("hello.txt"), "first\n").unwrap();
    git(&original, &["add", "hello.txt"]);
    git(&original, &["commit", "-m", "first"]);
    // Native clone from ordinary Git repository.
    rit(root, &["clone", "original", "work"]);
    let work = root.join("work");
    assert_eq!(std::fs::read(work.join("hello.txt")).unwrap(), b"first\n");
    git(&work, &["fsck", "--full", "--strict"]);
    std::fs::write(work.join("hello.txt"), "second\n").unwrap();
    rit(&work, &["add", "hello.txt"]);
    rit(&work, &["commit", "-m", "second"]);
    git(&work, &["fsck", "--full", "--strict"]);
    git(&work, &["show", "HEAD:hello.txt"]);
    rit(&work, &["push", bare.to_str().unwrap()]);
    git(&bare, &["fsck", "--full", "--strict"]);
    git(root, &["clone", "host/demo.git", "stock"]);
    assert_eq!(
        std::fs::read(root.join("stock/hello.txt")).unwrap(),
        b"second\n"
    );
    assert_eq!(
        git(&work, &["rev-parse", "HEAD"]).stdout,
        git(&root.join("stock"), &["rev-parse", "HEAD"]).stdout
    );
    assert!(!host(root, &["--root", "host", "list"]).stdout.is_empty());
}

#[test]
fn host_import_export_cli_preserves_branch_and_bytes() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    std::fs::create_dir(root.join("host")).unwrap();
    git(root, &["init", "-b", "main", "source"]);
    let source = root.join("source");
    std::fs::write(source.join("binary.dat"), [0u8, 1, 2, 255]).unwrap();
    git(&source, &["add", "binary.dat"]);
    git(&source, &["commit", "-m", "original"]);
    host(root, &["--root", "host", "import", "archive", "source"]);
    host(
        root,
        &["--root", "host", "export", "archive", "snapshot.git"],
    );
    git(root, &["clone", "snapshot.git", "restored"]);
    assert_eq!(
        std::fs::read(root.join("restored/binary.dat")).unwrap(),
        [0, 1, 2, 255]
    );
    assert_eq!(
        git(&source, &["rev-parse", "HEAD"]).stdout,
        git(&root.join("restored"), &["rev-parse", "HEAD"]).stdout
    );
    git(&root.join("snapshot.git"), &["fsck", "--full", "--strict"]);
}

#[test]
fn native_preview_staged_and_unstaged() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    rit(root, &["init", "work"]);
    let work = root.join("work");
    std::fs::write(work.join("file.txt"), "before\n").unwrap();
    rit(&work, &["add", "file.txt"]);
    rit(&work, &["commit", "-m", "base"]);
    std::fs::write(work.join("file.txt"), "staged\n").unwrap();
    rit(&work, &["add", "file.txt"]);
    std::fs::write(work.join("file.txt"), "worktree\n").unwrap();
    let o = rit(&work, &["diff", "file.txt"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("STAGED")
            && text.contains("UNSTAGED")
            && text.contains("before")
            && text.contains("staged")
            && text.contains("worktree"),
        "{text}"
    );
    assert_eq!(git(&work, &["show", ":file.txt"]).stdout, b"staged\n");
}

#[test]
fn log_escapes_terminal_control_bytes() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    git(root, &["init", "-b", "main", "work"]);
    let work = root.join("work");
    std::fs::write(work.join("a"), "data").unwrap();
    git(&work, &["add", "a"]);
    git(&work, &["commit", "-m", "bad \u{1b}[31m \u{202e}title"]);
    let o = rit(&work, &["log"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text:?}");
    assert!(text.contains("bad") && text.contains("\\u{1b}"));
}

#[cfg(unix)]
#[test]
fn fifo_object_fails_closed_without_opening_pipe() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    git(root, &["init", "-b", "main", "work"]);
    let work = root.join("work");
    std::fs::write(work.join("a"), "data").unwrap();
    git(&work, &["add", "a"]);
    git(&work, &["commit", "-m", "base"]);
    let oid = String::from_utf8(git(&work, &["rev-parse", "HEAD"]).stdout).unwrap();
    let oid = oid.trim();
    let p = work.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
    std::fs::remove_file(&p).unwrap();
    run("mkfifo", &work, &[p.to_str().unwrap()]);
    let child = Command::new(env!("CARGO_BIN_EXE_rit"))
        .current_dir(&work)
        .arg("log")
        .spawn()
        .unwrap();
    let mut child = child;
    let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        if std::time::Instant::now() >= end {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("FIFO opened and blocked");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn packed_history_roundtrip_via_actual_binaries() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    git(root, &["init", "-b", "main", "work"]);
    let work = root.join("work");
    for i in 0..15 {
        let data = format!(
            "{}revision {i}\n",
            "shared content repeated for delta compression\n".repeat(120)
        );
        std::fs::write(work.join("a.txt"), data).unwrap();
        git(&work, &["add", "a.txt"]);
        git(&work, &["commit", "-m", &format!("revision {i}")]);
    }
    git(&work, &["gc", "--aggressive", "--prune=now"]);
    git(root, &["clone", "--bare", "work", "host.git"]);
    let bare = root.join("host.git");
    assert!(work.join(".git/packed-refs").exists());
    assert!(
        std::fs::read_dir(work.join(".git/objects/pack"))
            .unwrap()
            .count()
            > 0
    );
    let o = rit(&work, &["log"]);
    assert!(String::from_utf8(o.stdout).unwrap().contains("revision 0"));
    rit(root, &["clone", "work", "fresh"]);
    let fresh = root.join("fresh");
    assert_eq!(
        std::fs::read(fresh.join("a.txt")).unwrap(),
        std::fs::read(work.join("a.txt")).unwrap()
    );
    let content = format!(
        "{}native commit after gc\n",
        "shared content repeated for delta compression\n".repeat(120)
    );
    std::fs::write(work.join("a.txt"), &content).unwrap();
    let preview = rit(&work, &["diff", "a.txt"]);
    assert!(String::from_utf8(preview.stdout)
        .unwrap()
        .contains("native commit after gc"));
    rit(&work, &["add", "a.txt"]);
    rit(&work, &["commit", "-m", "native after gc"]);
    rit(&work, &["push", bare.to_str().unwrap()]);
    git(&bare, &["fsck", "--full", "--strict"]);
    git(root, &["clone", "host.git", "stock"]);
    assert_eq!(
        std::fs::read(root.join("stock/a.txt")).unwrap(),
        content.as_bytes()
    );
}

#[test]
fn atomic_multi_stage_and_unstage_cli() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    rit(root, &["init", "-b", "feature/test", "work"]);
    let work = root.join("work");
    std::fs::write(work.join("a"), "a0\n").unwrap();
    std::fs::write(work.join("b"), "b0\n").unwrap();
    rit(&work, &["add", "a", "b"]);
    rit(&work, &["commit", "-m", "base"]);
    let index = work.join(".git/index");
    let before = std::fs::read(&index).unwrap();
    std::fs::write(work.join("a"), "a1\n").unwrap();
    std::fs::write(work.join("b"), "b1\n").unwrap();
    let failed = Command::new(env!("CARGO_BIN_EXE_rit"))
        .current_dir(&work)
        .args(["add", "a", "../bad"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(std::fs::read(&index).unwrap(), before);
    rit(&work, &["add", "a", "b"]);
    assert_eq!(git(&work, &["show", ":a"]).stdout, b"a1\n");
    assert_eq!(git(&work, &["show", ":b"]).stdout, b"b1\n");
    rit(&work, &["unstage", "a", "b"]);
    assert_eq!(git(&work, &["show", ":a"]).stdout, b"a0\n");
    assert_eq!(git(&work, &["show", ":b"]).stdout, b"b0\n");
    assert_eq!(std::fs::read(work.join("a")).unwrap(), b"a1\n");
    assert_eq!(std::fs::read(work.join("b")).unwrap(), b"b1\n");
}

#[test]
fn operator_local_policy_cli_checks_and_revokes_token() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    std::fs::create_dir(root.join("host")).unwrap();
    let call = |args: &[&str]| -> Output {
        let mut a = vec!["--root", "host", "policy", "--database", "policy.sqlite"];
        a.extend_from_slice(args);
        host(root, &a)
    };
    let id = |o: Output| String::from_utf8(o.stdout).unwrap().trim().to_owned();
    call(&["init"]);
    let org = id(call(&["org", "sample-org"]));
    let user = id(call(&["user", "sample-user"]));
    call(&["member-add", &org, &user]);
    let repo = id(call(&["register", &org, "sample-repo"]));
    call(&["grant-user", &org, &repo, &user, "read"]);
    let secret = id(call(&[
        "issue-token",
        &user,
        &repo,
        "read",
        "--ttl-seconds",
        "120",
    ]));
    let token_id = secret.split_once('.').unwrap().0;
    let check = |access: &str| -> bool {
        Command::new(env!("CARGO_BIN_EXE_rithost"))
            .current_dir(root)
            .args([
                "--root",
                "host",
                "policy",
                "--database",
                "policy.sqlite",
                "check-token",
                &repo,
                access,
            ])
            .env("RIT_POLICY_TOKEN", &secret)
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(check("read"));
    assert!(!check("write"));
    call(&["revoke-token", token_id]);
    assert!(!check("read"));
    // Registration is deliberately metadata-only; no host repo created.
    assert!(!root.join("host/sample-repo.git").exists());
}

#[test]
fn local_fetch_cli_preserves_dirty_target_and_ref_on_rewind() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    git(root, &["init", "-b", "feature/source", "source"]);
    let source = root.join("source");
    std::fs::write(source.join("a.bin"), [1, 2, 0, 255]).unwrap();
    git(&source, &["add", "a.bin"]);
    git(&source, &["commit", "-m", "first"]);
    let first = String::from_utf8(git(&source, &["rev-parse", "HEAD"]).stdout).unwrap();
    git(root, &["init", "-b", "main", "target"]);
    let target = root.join("target");
    std::fs::write(target.join("dirty"), "initial").unwrap();
    git(&target, &["add", "dirty"]);
    git(&target, &["commit", "-m", "local"]);
    std::fs::write(target.join("dirty"), "staged").unwrap();
    git(&target, &["add", "dirty"]);
    std::fs::write(target.join("dirty"), "unstaged").unwrap();
    std::fs::write(target.join("untracked"), "untouched").unwrap();
    let head = std::fs::read(target.join(".git/HEAD")).unwrap();
    let local_tip = git(&target, &["rev-parse", "HEAD"]).stdout;
    let index = std::fs::read(target.join(".git/index")).unwrap();
    let config = std::fs::read(target.join(".git/config")).unwrap();
    let tracking = "refs/remotes/demo/feature/source";
    rit(&target, &["fetch", "../source", "--alias", "demo"]);
    assert_eq!(
        git(&target, &["rev-parse", tracking]).stdout,
        first.as_bytes()
    );
    std::fs::write(source.join("a.bin"), [9, 8, 7, 0]).unwrap();
    git(&source, &["add", "a.bin"]);
    git(&source, &["commit", "-m", "second"]);
    rit(&target, &["fetch", "../source", "--alias", "demo"]);
    let second = git(&source, &["rev-parse", "HEAD"]).stdout;
    assert_eq!(git(&target, &["rev-parse", tracking]).stdout, second);
    assert_eq!(
        git(&target, &["show", &format!("{tracking}:a.bin")]).stdout,
        [9, 8, 7, 0]
    );
    git(&source, &["reset", "--hard", first.trim()]);
    let failed = Command::new(env!("CARGO_BIN_EXE_rit"))
        .current_dir(&target)
        .args(["fetch", "../source", "--alias", "demo"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(git(&target, &["rev-parse", tracking]).stdout, second);
    assert_eq!(git(&target, &["rev-parse", "HEAD"]).stdout, local_tip);
    assert_eq!(std::fs::read(target.join(".git/HEAD")).unwrap(), head);
    assert_eq!(std::fs::read(target.join(".git/index")).unwrap(), index);
    assert_eq!(std::fs::read(target.join(".git/config")).unwrap(), config);
    assert_eq!(std::fs::read(target.join("dirty")).unwrap(), b"unstaged");
    assert_eq!(
        std::fs::read(target.join("untracked")).unwrap(),
        b"untouched"
    );
    assert!(!target.join(".git/FETCH_HEAD").exists());
    git(&target, &["fsck", "--full", "--strict"]);
}

#[test]
fn native_branch_create_and_merge_preview_is_read_only() {
    let t = TempDir::new().unwrap();
    let root = t.path();
    git(root, &["init", "-b", "main", "work"]);
    let work = root.join("work");
    std::fs::write(work.join("file"), "base\n").unwrap();
    git(&work, &["add", "file"]);
    git(&work, &["commit", "-m", "base"]);
    let base = git(&work, &["rev-parse", "HEAD"]).stdout;
    git(&work, &["switch", "-c", "feature"]);
    std::fs::write(work.join("file"), "feature\n").unwrap();
    git(&work, &["add", "file"]);
    git(&work, &["commit", "-m", "feature"]);
    let feature = git(&work, &["rev-parse", "HEAD"]).stdout;
    git(&work, &["switch", "main"]);
    std::fs::write(work.join("file"), "dirty\n").unwrap();
    let index = std::fs::read(work.join(".git/index")).unwrap();
    rit(
        &work,
        &["branch", "native", "--start", "refs/heads/feature"],
    );
    assert_eq!(git(&work, &["rev-parse", "native"]).stdout, feature);
    let o = rit(&work, &["merge-preview", "refs/heads/feature"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("FastForward") && text.contains("Dirty: yes") && text.contains("M file"));
    assert_eq!(git(&work, &["rev-parse", "HEAD"]).stdout, base);
    assert_eq!(std::fs::read(work.join(".git/index")).unwrap(), index);
    assert_eq!(std::fs::read(work.join("file")).unwrap(), b"dirty\n");
    let o = Command::new(env!("CARGO_BIN_EXE_rit"))
        .current_dir(&work)
        .args(["branch", "native", "--start", "refs/heads/main"])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert_eq!(git(&work, &["rev-parse", "native"]).stdout, feature);
    git(&work, &["fsck", "--full", "--strict"]);
}

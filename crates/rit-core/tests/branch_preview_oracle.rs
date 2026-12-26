use rit_core::Repository;
use std::{collections::BTreeSet, fs, path::Path, process::Command};
fn git(p: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .current_dir(p)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=f@example.invalid",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap().trim_end().into()
}
#[test]
fn create_and_compare_three_ancestry_relations() {
    use rit_core::MergeRelation::*;
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    fs::write(p.join("base"), "base").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "base"]);
    let base = git(p, &["rev-parse", "HEAD"]);
    git(p, &["checkout", "-qb", "side"]);
    fs::write(p.join("side"), "side").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "side"]);
    let side = git(p, &["rev-parse", "HEAD"]);
    git(p, &["checkout", "-q", "main"]);
    let repo = Repository::open(p).unwrap();
    assert_eq!(
        repo.merge_preview("refs/heads/side", 20).unwrap().relation,
        FastForward
    );
    let index = fs::read(p.join(".git/index")).unwrap();
    let head = fs::read(p.join(".git/HEAD")).unwrap();
    assert_eq!(
        repo.create_branch("refs/heads/topic/nested", "refs/heads/side")
            .unwrap(),
        side
    );
    assert_eq!(git(p, &["rev-parse", "refs/heads/topic/nested"]), side);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(p.join(".git/HEAD")).unwrap(), head);
    assert!(!p.join("side").exists());
    for name in [
        "refs/heads/topic/nested",
        "refs/heads/topic",
        "refs/heads/topic/nested/deeper",
        "refs/heads/HEAD",
        "refs/heads/../bad",
        "bad",
        "refs/heads/main",
    ] {
        assert!(repo.create_branch(name, &base).is_err(), "{name}");
    }
    fs::write(p.join(".git/refs/heads/locked.lock"), "").unwrap();
    assert!(repo.create_branch("refs/heads/locked", &base).is_err());
    assert!(p.join(".git/refs/heads/locked.lock").exists());
    git(p, &["pack-refs", "--all"]);
    assert!(repo
        .create_branch("refs/heads/topic/nested", &base)
        .is_err());
    fs::write(p.join("main"), "main").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "main"]);
    let repo = Repository::open(p).unwrap();
    let clean = repo.merge_preview(&side, 20).unwrap();
    assert_eq!(clean.relation, Diverged);
    assert_eq!(clean.dirty, Some(false));
    let oracle = git(p, &["diff", "--name-only", "HEAD", &side]);
    assert_eq!(
        clean
            .changes
            .iter()
            .map(|c| c.path.clone())
            .collect::<BTreeSet<_>>(),
        oracle.lines().map(String::from).collect()
    );
    assert_eq!(
        repo.merge_preview(&base, 20).unwrap().relation,
        AlreadyUpToDate
    );
    assert!(repo.merge_preview(&side, 1).is_err());
    let index = fs::read(p.join(".git/index")).unwrap();
    fs::write(p.join("main"), "dirty").unwrap();
    assert_eq!(repo.merge_preview(&side, 20).unwrap().dirty, Some(true));
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(p.join("main")).unwrap(), b"dirty");
    assert_eq!(fs::read(p.join(".git/HEAD")).unwrap(), head);
    assert!(repo.merge_preview("side", 20).is_err());
    assert!(repo
        .create_branch("refs/heads/invalid-start", "side")
        .is_err());
}

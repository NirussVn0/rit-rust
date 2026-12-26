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
fn packed_merge_and_loose_override_match_git() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    fs::create_dir(p.join("dir")).unwrap();
    fs::write(p.join("dir/base"), "base").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "other"]);
    fs::write(p.join("other"), "other").unwrap();
    git(p, &["add", "other"]);
    git(p, &["commit", "-qm", "side"]);
    git(p, &["checkout", "-q", "main"]);
    fs::write(p.join("main"), "main").unwrap();
    git(p, &["add", "main"]);
    git(p, &["commit", "-qm", "main"]);
    git(p, &["tag", "-a", "release", "-m", "release"]);
    git(p, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(p, &["gc", "--prune=now"]);
    git(p, &["merge", "-q", "--no-ff", "other", "-m", "merge"]);
    let repo = Repository::open(p).unwrap();
    let refs = repo.browse_refs(30).unwrap();
    assert_eq!(
        refs.iter()
            .map(|r| format!("{} {} {}", r.name, r.oid, r.kind))
            .collect::<Vec<_>>()
            .join("\n"),
        git(
            p,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname) %(objecttype)"
            ]
        )
    );
    let index_before = fs::read(p.join(".git/index")).unwrap();
    let packed_before = fs::read(p.join(".git/packed-refs")).unwrap();
    let tip_before = fs::read(p.join(".git/refs/heads/main")).unwrap();
    assert!(repo.browse_history_page("refs/heads/main", 1).unwrap().1);
    assert!(!repo.browse_history_page("refs/heads/main", 4).unwrap().1);
    let history = repo.browse_history("refs/heads/main", 30).unwrap();
    let lines = history
        .iter()
        .map(|n| {
            std::iter::once(n.oid.clone())
                .chain(n.parents.clone())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        lines,
        git(p, &["rev-list", "--parents", "HEAD"])
            .lines()
            .map(String::from)
            .collect()
    );
    assert_eq!(
        repo.browse_history("refs/heads/main", 1).unwrap()[0]
            .parents
            .len(),
        2
    );
    let sha = git(p, &["rev-parse", "HEAD"]);
    let tree = repo.browse_tree(&sha, 30).unwrap();
    let actual = tree
        .iter()
        .map(|v| format!("{:06o} {} {}\t{}", v.mode, v.kind, v.oid, v.path))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        actual,
        git(p, &["ls-tree", "-rt", "HEAD"])
            .lines()
            .map(String::from)
            .collect()
    );
    assert!(repo.browse_refs(1).is_err());
    assert!(repo.browse_tree(&sha, 1).is_err());
    assert!(repo.browse_history("main", 1).is_err());
    assert!(repo.browse_history("refs/tags/release", 1).is_err());
    assert!(repo.browse_history(&sha, 0).is_err());
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index_before);
    assert_eq!(fs::read(p.join(".git/packed-refs")).unwrap(), packed_before);
    assert_eq!(
        fs::read(p.join(".git/refs/heads/main")).unwrap(),
        tip_before
    );
    assert_eq!(fs::read(p.join("dir/base")).unwrap(), b"base");
    let tip = p.join(".git/refs/heads/main");
    fs::write(&tip, "ref: refs/heads/other\n").unwrap();
    assert!(repo.browse_refs(30).is_err());
    assert!(repo.browse_history("refs/heads/main", 1).is_err());
    fs::write(&tip, "1111111111111111111111111111111111111111\n").unwrap();
    assert!(repo.browse_refs(30).is_err());
    assert!(repo.browse_history("refs/heads/main", 1).is_err());
}

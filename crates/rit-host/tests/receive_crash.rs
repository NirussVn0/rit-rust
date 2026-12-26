//! Isolated negative control: a durable intent plus matching tip cannot prove
//! which writer moved a ref. No network handler or recovery writer is enabled.
use anyhow::Result;
use rit_control::{Access, Control};
use rit_core::Repository;
use std::{fs, io::Write, path::Path, process::Command};

const BRANCH: &str = "refs/heads/main";

#[derive(Debug, PartialEq)]
enum Recovery {
    Conflict,
    UnknownWriter,
}
fn classify(record: &str, retry: &str, tip: &str) -> Option<Recovery> {
    if record != retry {
        return Some(Recovery::Conflict);
    }
    let (_, target) = record.split_once('\n')?;
    (target == tip).then_some(Recovery::UnknownWriter)
}

#[test]
#[ignore = "child-process entry point, exercised by lost_outcome_cannot_be_inferred_from_tip"]
fn child_publish() -> Result<()> {
    let Some(root) = std::env::var_os("RIT_TEST_CRASH_SANDBOX") else {
        return Ok(());
    };
    let root = Path::new(&root);
    let intent = fs::read_to_string(root.join("intent"))?;
    let (old, new) = intent.split_once('\n').unwrap();
    Repository::open(root.join("bare"))?.publish_received_tip(BRANCH, old, new)?;
    // Abrupt exit before the application can persist an outcome or acknowledge.
    std::process::exit(73);
}

#[test]
fn lost_outcome_cannot_be_inferred_from_tip() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let src = Repository::init(root.join("src"), false)?;
    let file = root.join("src/file");
    let commit = |s: &str| -> Result<String> {
        fs::write(&file, s)?;
        src.add(Path::new("file"))?;
        Ok(src.commit(s, "Fixture", "test@example.invalid")?)
    };
    let old = commit("old")?;
    let new = commit("new")?;
    let repo = Repository::init(root.join("bare"), true)?;
    for id in src.reachable(&new)? {
        let obj = src.read_verified(&id)?;
        repo.insert(&obj.kind, &obj.data)?;
    }
    repo.cas_ref(BRANCH, None, &old)?;
    let db = root.join("auth.db");
    let mut auth = Control::open(&db)?;
    let org = auth.create_org("org")?;
    let user = auth.create_user("writer")?;
    auth.add_member(org, user)?;
    let rid = auth.register_repo(org, "bare")?;
    auth.grant_user(org, rid, user, Access::Write)?;
    let token = auth.issue_token(user, rid, Access::Write, 1, 100)?;
    assert!(auth.authorize(&token.secret, rid, Access::Write, 2)?);
    let intent = format!("{old}\n{new}");
    let mut f = fs::File::create_new(root.join("intent"))?;
    f.write_all(intent.as_bytes())?;
    f.sync_all()?;
    fs::File::open(root)?.sync_all()?;
    let exit = Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "child_publish"])
        .env("RIT_TEST_CRASH_SANDBOX", root)
        .status()?;
    assert_eq!(exit.code(), Some(73));
    let reopened = Repository::open(root.join("bare"))?;
    assert_eq!(reopened.read_ref(BRANCH)?.as_deref(), Some(new.as_str()));
    assert!(reopened.publish_received_tip(BRANCH, &old, &new).is_err());
    assert_eq!(fs::read_to_string(root.join("intent"))?, intent);
    assert_eq!(
        classify(&intent, &format!("{old}\n{old}"), &new),
        Some(Recovery::Conflict)
    );
    assert_eq!(
        classify(&intent, &intent, &new),
        Some(Recovery::UnknownWriter)
    );
    // Counterexample: a different writer can perform the same transition.
    let other = Repository::init(root.join("other"), true)?;
    for id in src.reachable(&new)? {
        let obj = src.read_verified(&id)?;
        other.insert(&obj.kind, &obj.data)?;
    }
    other.cas_ref(BRANCH, None, &old)?;
    other.cas_ref(BRANCH, Some(&old), &new)?;
    assert_eq!(other.read_ref(BRANCH)?, reopened.read_ref(BRANCH)?);
    assert!(!root.join("receipt").try_exists()?);
    auth.revoke_token(token.id)?;
    drop(auth);
    assert!(!Control::open(&db)?.authorize(&token.secret, rid, Access::Write, 3)?);
    Ok(())
}

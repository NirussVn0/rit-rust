//! Local filesystem transport. Only a fully prepared working copy is published.
use anyhow::{bail, Context, Result};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

pub(crate) fn new_destination(dst: &Path, prepare: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let leaf = dst
        .file_name()
        .context("destination must name a new directory")?;
    match dst.symlink_metadata() {
        Ok(_) => bail!("destination already exists"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let staged = tempfile::Builder::new()
        .prefix(".rit-clone-")
        .tempdir_in(parent)?;
    let repo = staged.path().join("repo");
    prepare(&repo)?;
    #[cfg(target_os = "linux")]
    {
        let dir = fs::File::open(parent)?;
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            &repo,
            &dir,
            leaf,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .context("destination changed or atomic clone publication unavailable")?;
        dir.sync_all()?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = leaf;
        bail!("atomic clone publication currently requires Linux")
    }
}

fn reject_nested_source(src: &Path, dst: &Path) -> Result<()> {
    let src = fs::canonicalize(src).context("source directory unavailable")?;
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if fs::canonicalize(parent)?.starts_with(&src) {
        bail!("destination inside source is unsupported");
    }
    Ok(())
}

/// Clone a single checked-out branch through a verified native object transfer.
/// Refuses existing destinations and never runs hooks, filters, or Git subprocesses.
pub fn clone_local(src: &Path, dst: &Path) -> Result<()> {
    clone_branch_local(src, dst, false, None)
}

/// A bare snapshot of the supported HEAD branch, not a full backup/mirror.
pub fn clone_bare_local(src: &Path, dst: &Path) -> Result<()> {
    clone_branch_local(src, dst, true, None)
}

/// Clone exactly one existing local branch, independently of source HEAD.
pub fn clone_selected_local(src: &Path, dst: &Path, branch: &str) -> Result<()> {
    if !branch.starts_with("refs/heads/") || branch.len() > 255 {
        bail!("expected a full local branch ref");
    }
    clone_branch_local(src, dst, false, Some(branch))
}

fn clone_branch_local(src: &Path, dst: &Path, bare: bool, selected: Option<&str>) -> Result<()> {
    // Reject symlinked source/target ancestors even if called outside Host.
    let src = super::real_directory(src)?;
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    super::real_directory(parent)?;
    reject_nested_source(&src, dst)?;
    let source = rit_core::Repository::open(src)?;
    let branch = match selected {
        Some(name) => name.to_owned(),
        None => source.head_ref()?,
    };
    let tip = source.read_ref(&branch)?;
    if selected.is_some() && tip.is_none() {
        bail!("selected branch has no commit");
    }
    new_destination(dst, |stage| {
        let target = rit_core::Repository::init_with_branch(stage, bare, &branch)?;
        if let Some(oid) = tip.as_deref() {
            transfer(&source, &target, oid)?;
            target.cas_ref(&branch, None, oid)?;
            if !bare {
                target.checkout_head()?;
            }
        }
        if selected.is_some() && source.read_ref(&branch)? != tip {
            bail!("selected branch changed during clone");
        }
        Ok(())
    })
}

/// Publish only a fast-forward to a bare local repository's matching branch.
pub fn push_local(src: &Path, dst: &Path) -> Result<()> {
    let src = fetch_real_directory(src)?;
    let dst = fetch_real_directory(dst)?;
    if src.starts_with(&dst) || dst.starts_with(&src) {
        bail!("source and destination must be distinct, non-nested repositories");
    }
    let source = rit_core::Repository::open(&src)?;
    let target = rit_core::Repository::open(&dst)?;
    if target.work_dir.is_some() || source.git_dir == target.git_dir {
        bail!("push requires a distinct bare target");
    }
    target.confirm_default_bare_receive_target()?;
    let branch = source.head_ref()?;
    if target.head_ref()? != branch {
        bail!("push requires matching branches");
    }
    let tip = source
        .read_ref(&branch)?
        .context("source branch has no commit")?;
    let old = target.read_ref(&branch)?;
    if let Some(prev) = old.as_deref() {
        if !source.is_ancestor(prev, &tip)? {
            bail!("non-fast-forward push refused");
        }
    }
    transfer(&source, &target, &tip)?;
    if source.head_ref()? != branch || source.read_ref(&branch)?.as_deref() != Some(&tip) {
        bail!("source HEAD changed during push");
    }
    target.confirm_default_bare_receive_target()?;
    if target.head_ref()? != branch {
        bail!("destination HEAD changed during push");
    }
    target.cas_ref(&branch, old.as_deref(), &tip)?;
    Ok(())
}

/// Publish one explicitly named local branch, only to the reviewed destination state.
pub fn push_selected_local(
    src: &Path,
    dst: &Path,
    branch: &str,
    to: &str,
    expected: &str,
) -> Result<()> {
    for name in [branch, to] {
        if !name.starts_with("refs/heads/") || name.len() > 255 {
            bail!("expected full local branch ref");
        }
    }
    let old = match expected {
        "absent" => None,
        oid if oid.len() == 40
            && oid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            Some(oid)
        }
        _ => bail!("expected absent or full lowercase SHA-1"),
    };
    let src = fetch_real_directory(src)?;
    let dst = fetch_real_directory(dst)?;
    if src.starts_with(&dst) || dst.starts_with(&src) {
        bail!("source and destination must be distinct, non-nested repositories");
    }
    let source = rit_core::Repository::open(&src)?;
    let target = rit_core::Repository::open(&dst)?;
    if target.work_dir.is_some() || source.git_dir == target.git_dir {
        bail!("selected push requires a distinct bare target");
    }
    target.confirm_bare_receive_target()?;
    let tip = source
        .read_ref(branch)?
        .context("source branch has no commit")?;
    if target.read_ref(to)?.as_deref() != old {
        bail!("unexpected destination tip");
    }
    if let Some(prev) = old {
        if !source.is_ancestor(prev, &tip)? {
            bail!("non-fast-forward push refused");
        }
    }
    transfer(&source, &target, &tip)?;
    if source.read_ref(branch)?.as_deref() != Some(&tip) {
        bail!("source branch changed during push");
    }
    target.confirm_bare_receive_target()?;
    target.cas_ref(to, old, &tip)?;
    Ok(())
}

// Unlike managed-root selection, an explicitly supplied local fetch path may
// contain parent components (e.g. ../source). Walk every existing component
// before popping, never traversing a symlink even if a later parent hides it.
fn fetch_real_directory(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut resolved = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::RootDir => resolved.push(part),
            Component::Normal(name) => resolved.push(name),
            Component::CurDir => (),
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Prefix(_) => bail!("unsupported local fetch path prefix"),
        }
        if !fs::symlink_metadata(&resolved)?.is_dir() {
            bail!("local fetch path or ancestor is not a real directory");
        }
    }
    super::real_directory(&resolved)
}

/// A read-only source transfer into one destination remote-tracking ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchResult {
    pub branch: String,
    pub tracking_ref: String,
    pub old: Option<String>,
    pub new: String,
}

/// Fetch the source's pinned symbolic HEAD branch into exactly one local
/// remote-tracking ref. The alias is an explicit ref namespace, not a saved
/// remote URL. Never changes either worktree, HEAD, local branches, index,
/// config, FETCH_HEAD, reflogs or hooks; never rewrites a divergent ref.
pub fn fetch_local(source: &Path, destination: &Path, alias: &str) -> Result<FetchResult> {
    fetch_impl(source, destination, alias, None)
}

/// Select one local branch and one explicitly named remote-tracking ref.
pub fn fetch_local_branch(
    source: &Path,
    destination: &Path,
    branch: &str,
    tracking: &str,
) -> Result<FetchResult> {
    let (alias, suffix) = tracking
        .strip_prefix("refs/remotes/")
        .and_then(|s| s.split_once('/'))
        .context("expected refs/remotes/ALIAS/NAME")?;
    let dest_branch = format!("refs/heads/{suffix}");
    if rit_core::Repository::tracking_ref_name(alias, &dest_branch)? != tracking {
        bail!("invalid tracking ref");
    }
    fetch_impl(source, destination, alias, Some((branch, &dest_branch)))
}

/// A read-time graph observation, never permission to update HEAD or a worktree.
pub struct PullPlan {
    pub local: String,
    pub source: String,
    pub tracking: String,
    pub dirty: bool,
    pub relation: &'static str,
    pub decision: &'static str,
}

pub fn pull_plan(
    source: &Path,
    destination: &Path,
    local: &str,
    branch: &str,
    tracking: &str,
) -> Result<PullPlan> {
    let src = fetch_real_directory(source)?;
    let dst = fetch_real_directory(destination)?;
    if src.starts_with(&dst) || dst.starts_with(&src) {
        bail!("source and destination must be distinct and non-nested");
    }
    let src = rit_core::Repository::open(&src)?;
    let dst = rit_core::Repository::open(&dst)?;
    let (alias, name) = tracking
        .strip_prefix("refs/remotes/")
        .and_then(|s| s.split_once('/'))
        .context("expected refs/remotes/ALIAS/NAME")?;
    let dest_branch = format!("refs/heads/{name}");
    if rit_core::Repository::tracking_ref_name(alias, &dest_branch)? != tracking
        || dst.head_ref()? != local
        || dst.git_dir == src.git_dir
    {
        bail!("invalid tracking ref, local branch is not HEAD, or identical repositories");
    }
    let l = dst.read_ref(local)?.context("missing local branch")?;
    let s = src.read_ref(branch)?.context("missing source branch")?;
    let t = dst
        .read_tracking_ref(alias, &dest_branch)?
        .context("missing tracking ref: fetch first")?;
    if s != t {
        bail!("stale tracking ref: fetch first");
    }
    src.reachable_bounded(&s, 512, 8 * 1024 * 1024)?;
    let a = dst.reachable_bounded(&l, 512, 8 * 1024 * 1024)?;
    let b = dst.reachable_bounded(&t, 512, 8 * 1024 * 1024)?;
    let relation = if l == t {
        "equal"
    } else if b.contains(&l) {
        "fast-forward"
    } else if a.contains(&t) {
        "local-ahead"
    } else {
        "neither-ancestor"
    };
    let dirty = !dst.status()?.is_empty();
    if dst.head_ref()? != local
        || dst.read_ref(local)?.as_ref() != Some(&l)
        || src.read_ref(branch)?.as_ref() != Some(&s)
        || dst.read_tracking_ref(alias, &dest_branch)?.as_ref() != Some(&t)
    {
        bail!("reference changed during pull plan");
    }
    let decision = match (dirty, relation) {
        (false, "equal") => "up-to-date",
        (false, "fast-forward") => "graph-fast-forward",
        _ => "blocked",
    };
    Ok(PullPlan {
        local: l,
        source: s,
        tracking: t,
        dirty,
        relation,
        decision,
    })
}

fn fetch_impl(
    source: &Path,
    destination: &Path,
    alias: &str,
    selected: Option<(&str, &str)>,
) -> Result<FetchResult> {
    let source = fetch_real_directory(source)?;
    let destination = fetch_real_directory(destination)?;
    if destination.starts_with(&source) || source.starts_with(&destination) {
        bail!("source and destination must be distinct, non-nested repositories");
    }
    let source = rit_core::Repository::open(&source)?;
    let destination = rit_core::Repository::open(&destination)?;
    if source.git_dir == destination.git_dir {
        bail!("same repository fetch refused");
    }
    let branch = match selected {
        Some((name, _)) => name.to_owned(),
        None => source.head_ref()?,
    };
    let dest_branch = selected.map_or(branch.as_str(), |(_, name)| name);
    let tracking_ref = rit_core::Repository::tracking_ref_name(alias, dest_branch)?;
    let tip = source
        .read_ref(&branch)?
        .context("source branch has no commit")?;
    let old = destination.read_tracking_ref(alias, dest_branch)?;
    if let Some(prev) = old.as_deref() {
        if !source.is_ancestor(prev, &tip)? {
            bail!("non-fast-forward fetch refused");
        }
    }
    transfer(&source, &destination, &tip)?;
    if selected.is_some() && source.read_ref(&branch)?.as_deref() != Some(&tip) {
        bail!("source branch changed during fetch");
    }
    destination.cas_tracking_ref(alias, dest_branch, old.as_deref(), &tip)?;
    Ok(FetchResult {
        branch,
        tracking_ref,
        old,
        new: tip,
    })
}

fn transfer(src: &rit_core::Repository, dst: &rit_core::Repository, tip: &str) -> Result<()> {
    for id in src.reachable(tip)? {
        let object = src.read_verified(&id)?;
        if dst.insert(&object.kind, &object.data)? != id {
            bail!("object identity mismatch");
        }
    }
    dst.reachable(tip)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_push_refuses_worktree_gitdir_and_ambiguous_bare_configs() {
        let d = tempfile::tempdir().unwrap();
        let work = rit_core::Repository::init(d.path().join("work"), false).unwrap();
        assert!(rit_core::Repository::open(&work.git_dir)
            .unwrap()
            .confirm_bare_receive_target()
            .is_err());
        let bare = rit_core::Repository::init(d.path().join("bare"), true).unwrap();
        bare.confirm_bare_receive_target().unwrap();
        fs::write(
            bare.git_dir.join("config"),
            "[core]\nbare=true\nbare=false\n",
        )
        .unwrap();
        assert!(bare.confirm_bare_receive_target().is_err());
    }
    #[test]
    fn interrupted_prepare_leaves_no_destination() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("work");
        assert!(new_destination(&dest, |p| {
            fs::create_dir(p)?;
            bail!("injected")
        })
        .is_err());
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }
    #[test]
    fn destination_created_during_transfer_is_preserved() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("work");
        assert!(new_destination(&dest, |p| {
            fs::create_dir(p)?;
            fs::create_dir(&dest)?;
            Ok(())
        })
        .is_err());
        assert!(dest.is_dir());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod git_oracle {
    use super::*;
    use std::process::Command;
    fn git(root: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .current_dir(root)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_owned()
    }
    #[test]
    fn host_import_export_roundtrip_and_refusal() {
        use crate::Host;
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        git(p, &["init", "-qb", "main", "source"]);
        let src = p.join("source");
        fs::write(src.join("binary"), b"first\0binary").unwrap();
        git(&src, &["add", "binary"]);
        git(&src, &["commit", "-qm", "first"]);
        fs::write(src.join("binary"), b"second\0binary").unwrap();
        git(&src, &["commit", "-qam", "second"]);
        let expected_tip = git(&src, &["rev-parse", "HEAD"]);
        let root = p.join("host");
        fs::create_dir(&root).unwrap();
        let host = Host::open(&root).unwrap();
        let imported = host.import_branch("demo", &src).unwrap();
        assert!(host.import_branch("demo", &src).is_err());
        assert_eq!(git(&imported, &["rev-parse", "HEAD"]), expected_tip);
        let exported = p.join("exported");
        host.export_branch("demo", &exported).unwrap();
        git(&imported, &["fsck", "--strict"]);
        git(&exported, &["fsck", "--strict"]);
        assert_eq!(git(&exported, &["rev-parse", "HEAD"]), expected_tip);
        assert_eq!(git(&exported, &["rev-list", "--count", "HEAD"]), "2");
        git(p, &["clone", "-q", "exported", "checkout"]);
        assert_eq!(
            fs::read(p.join("checkout/binary")).unwrap(),
            b"second\0binary"
        );
        let sentinel = p.join("sentinel");
        fs::create_dir(&sentinel).unwrap();
        fs::write(sentinel.join("keep"), b"preserved").unwrap();
        assert!(host.export_branch("demo", &sentinel).is_err());
        assert_eq!(fs::read(sentinel.join("keep")).unwrap(), b"preserved");
        assert!(host
            .export_branch("demo", &root.join("not-registered"))
            .is_err());
        let link = p.join("link");
        std::os::unix::fs::symlink(&sentinel, &link).unwrap();
        assert!(host.export_branch("demo", &link.join("export")).is_err());
        assert!(host.import_branch("linked", &link).is_err());
        assert!(!sentinel.join("export").exists());

        // Corrupt a reachable source object without touching the other repositories.
        let blob = git(&src, &["rev-parse", "HEAD:binary"]);
        let prefix = format!("{}/{}", &blob[..2], &blob[2..]);
        let source_blob = src.join(".git/objects").join(&prefix);
        fs::remove_file(&source_blob).unwrap();
        fs::write(source_blob, b"corrupt").unwrap();
        assert!(host.import_branch("bad", &src).is_err());
        assert!(!root.join("bad.git").exists());
        let imported_blob = imported.join("objects").join(&prefix);
        fs::remove_file(&imported_blob).unwrap();
        fs::write(imported_blob, b"corrupt").unwrap();
        let refused = p.join("refused");
        assert!(host.export_branch("demo", &refused).is_err());
        assert!(!refused.exists());
        assert!(host.export_branch("demo", &sentinel).is_err());
        assert_eq!(fs::read(sentinel.join("keep")).unwrap(), b"preserved");
        git(&exported, &["fsck", "--strict"]);
    }

    #[test]
    fn clone_push_clone_with_git_and_reject_divergence() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        git(p, &["init", "-qb", "main", "a"]);
        let a = p.join("a");
        fs::write(a.join("note"), b"one\0two").unwrap();
        git(&a, &["add", "note"]);
        git(&a, &["commit", "-qm", "base"]);
        git(p, &["init", "--bare", "-qb", "main", "origin"]);
        let origin = p.join("origin");
        push_local(&a, &origin).unwrap();
        let b = p.join("b");
        clone_local(&origin, &b).unwrap();
        assert_eq!(fs::read(b.join("note")).unwrap(), b"one\0two");
        assert_eq!(git(&b, &["status", "--porcelain"]), "");
        fs::write(b.join("note"), b"updated").unwrap();
        git(&b, &["commit", "-qam", "update"]);
        push_local(&b, &origin).unwrap();
        git(&origin, &["fsck", "--strict"]);
        fs::write(a.join("note"), b"divergent").unwrap();
        git(&a, &["commit", "-qam", "diverge"]);
        assert!(push_local(&a, &origin).is_err());
        assert_eq!(
            git(&origin, &["rev-parse", "HEAD"]),
            git(&b, &["rev-parse", "HEAD"])
        );
        git(p, &["clone", "-q", "origin", "c"]);
        assert_eq!(fs::read(p.join("c/note")).unwrap(), b"updated");
    }
    #[test]
    fn packed_non_head_branch_is_cloned_without_source_worktree_bytes() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dst = root.path().join("target");
        git(root.path(), &["init", "-qb", "main", "source"]);
        fs::write(src.join("note"), b"selected").unwrap();
        git(&src, &["add", "note"]);
        git(&src, &["commit", "-qm", "selected"]);
        git(&src, &["branch", "nested/topic"]);
        git(&src, &["pack-refs", "--all"]);
        fs::write(src.join("note"), b"main").unwrap();
        git(&src, &["commit", "-qam", "main"]);
        fs::write(src.join("note"), b"dirty").unwrap();
        for name in ["nested/topic", "refs/heads/absent", "refs/tags/topic"] {
            assert!(clone_selected_local(&src, &dst, name).is_err());
            assert!(!dst.exists());
        }
        let branch = "refs/heads/nested/topic";
        clone_selected_local(&src, &dst, branch).unwrap();
        assert_eq!(git(&dst, &["symbolic-ref", "HEAD"]), branch);
        assert_eq!(
            git(&src, &["rev-parse", branch]),
            git(&dst, &["rev-parse", "HEAD"])
        );
        assert_eq!(fs::read(dst.join("note")).unwrap(), b"selected");
        assert_eq!(fs::read(src.join("note")).unwrap(), b"dirty");
        assert!(clone_selected_local(&src, &dst, branch).is_err());
        git(&dst, &["fsck", "--strict"]);
    }

    #[test]
    fn two_sibling_commits_cannot_both_win() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        git(p, &["init", "-qb", "main", "a"]);
        let a = p.join("a");
        fs::write(a.join("data"), b"0").unwrap();
        git(&a, &["add", "data"]);
        git(&a, &["commit", "-qm", "base"]);
        git(p, &["init", "--bare", "-qb", "main", "origin"]);
        let dest = p.join("origin");
        push_local(&a, &dest).unwrap();
        let b = p.join("b");
        clone_local(&dest, &b).unwrap();
        for (path, data) in [(&a, "first"), (&b, "second")] {
            fs::write(path.join("data"), data).unwrap();
            git(path, &["commit", "-qam", data]);
        }
        let gate = std::sync::Barrier::new(2);
        let (left, right) = std::thread::scope(|s| {
            let l = s.spawn(|| {
                gate.wait();
                push_local(&a, &dest)
            });
            let r = s.spawn(|| {
                gate.wait();
                push_local(&b, &dest)
            });
            (l.join().unwrap(), r.join().unwrap())
        });
        assert_ne!(left.is_ok(), right.is_ok(), "{left:?} {right:?}");
        let winner = if left.is_ok() { a } else { b };
        assert_eq!(
            git(&dest, &["rev-parse", "HEAD"]),
            git(&winner, &["rev-parse", "HEAD"])
        );
        git(&dest, &["fsck", "--strict"]);
    }
    #[test]
    fn corrupt_closure_leaves_destination_and_remote_ref_unchanged() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        git(p, &["init", "-qb", "main", "a"]);
        let a = p.join("a");
        fs::write(a.join("note"), b"base").unwrap();
        git(&a, &["add", "note"]);
        git(&a, &["commit", "-qm", "base"]);
        git(p, &["init", "--bare", "-qb", "main", "origin"]);
        let origin = p.join("origin");
        push_local(&a, &origin).unwrap();
        let old = git(&origin, &["rev-parse", "HEAD"]);
        fs::write(a.join("note"), b"new data").unwrap();
        git(&a, &["commit", "-qam", "new"]);
        let blob = git(&a, &["rev-parse", "HEAD:note"]);
        let blob_path = a.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        fs::remove_file(&blob_path).unwrap();
        fs::write(&blob_path, b"corrupt").unwrap();
        let dest = p.join("bad-clone");
        assert!(clone_local(&a, &dest).is_err());
        assert!(!dest.exists());
        assert!(push_local(&a, &origin).is_err());
        assert_eq!(git(&origin, &["rev-parse", "HEAD"]), old);
        git(&origin, &["fsck", "--strict"]);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod branch_oracle {
    use super::*;
    use std::process::Command;
    fn git(wd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(wd)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "a@b")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "a@b")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    #[test]
    fn named_stock_branch_clone_push_and_host_snapshots() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        for (i, branch) in ["master", "feature/foo"].iter().enumerate() {
            let full = format!("refs/heads/{branch}");
            let source = wd.join(format!("source-{i}"));
            fs::create_dir(&source).unwrap();
            git(&source, &["init", "-q", "-b", branch]);
            fs::write(source.join("f"), b"first\n").unwrap();
            git(&source, &["add", "f"]);
            git(&source, &["commit", "-qm", "first"]);
            let old = git(&source, &["rev-parse", "HEAD"]);
            let host_path = wd.join(format!("host-{i}"));
            fs::create_dir(&host_path).unwrap();
            let host = crate::Host::open(&host_path).unwrap();
            let bare = host.import_branch("demo", &source).unwrap();
            assert_eq!(host.inspect("demo").unwrap(), (full.clone(), Some(old)));
            let working = wd.join(format!("checkout-{i}"));
            clone_local(&bare, &working).unwrap();
            assert_eq!(git(&working, &["symbolic-ref", "HEAD"]), full);
            assert_eq!(fs::read(working.join("f")).unwrap(), b"first\n");
            let r = rit_core::Repository::open(&working).unwrap();
            fs::write(working.join("f"), b"native\n").unwrap();
            r.add(Path::new("f")).unwrap();
            let tip = r.commit("native", "Test", "a@b").unwrap();
            push_local(&working, &bare).unwrap();
            assert_eq!(
                host.inspect("demo").unwrap(),
                (full.clone(), Some(tip.clone()))
            );
            let export = wd.join(format!("export-{i}"));
            host.export_branch("demo", &export).unwrap();
            assert_eq!(git(&export, &["symbolic-ref", "HEAD"]), full);
            assert_eq!(git(&export, &["rev-parse", "HEAD"]), tip);
            assert_eq!(git(&export, &["show", "HEAD:f"]), "native");
            for repo in [&working, &bare, &export] {
                git(repo, &["fsck", "--strict"]);
            }
            let wrong = wd.join(format!("wrong-{i}"));
            let wrong_repo = rit_core::Repository::init(&wrong, true).unwrap();
            assert!(push_local(&working, &wrong).is_err());
            assert_eq!(wrong_repo.head_tip().unwrap(), None);
        }
    }
    #[test]
    fn clone_unborn_named_branch_preserves_head() {
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("empty");
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "-q", "-b", "feature/unborn"]);
        let target = d.path().join("clone");
        clone_local(&source, &target).unwrap();
        let repo = rit_core::Repository::open(&target).unwrap();
        assert_eq!(repo.head_ref().unwrap(), "refs/heads/feature/unborn");
        assert_eq!(repo.head_tip().unwrap(), None);
        assert_eq!(
            git(&target, &["symbolic-ref", "HEAD"]),
            "refs/heads/feature/unborn"
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod fetch_oracle {
    use super::*;
    use std::process::Command;
    fn git(path: &Path, args: &[&str]) -> Vec<u8> {
        let out = Command::new("git")
            .current_dir(path)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    }
    fn tip(path: &Path, reference: &str) -> String {
        String::from_utf8(git(path, &["rev-parse", reference]))
            .unwrap()
            .trim()
            .into()
    }
    fn init(path: &Path, branch: &str) {
        fs::create_dir(path).unwrap();
        git(path, &["init", "-q", "-b", branch]);
    }
    fn file_commit(path: &Path, bytes: &[u8]) {
        fs::write(path.join("data"), bytes).unwrap();
        git(path, &["add", "data"]);
        git(path, &["commit", "-qm", "fixture"]);
    }
    fn protected_state(path: &Path) -> Vec<Vec<u8>> {
        [
            ".git/HEAD",
            ".git/index",
            ".git/config",
            ".git/FETCH_HEAD",
            ".git/logs/HEAD",
            ".git/logs/refs/heads/local",
            "mine",
            "untracked",
        ]
        .iter()
        .map(|part| fs::read(path.join(part)).unwrap())
        .collect()
    }
    fn source_state(path: &Path) -> Vec<Vec<u8>> {
        [
            ".git/HEAD",
            ".git/index",
            ".git/config",
            ".git/logs/HEAD",
            ".git/logs/refs/heads/feature/work",
            "data",
        ]
        .iter()
        .map(|part| fs::read(path.join(part)).unwrap())
        .collect()
    }
    #[test]
    fn pull_plan_reads_packed_history_without_advancing_dirty_head() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        init(&src, "main");
        file_commit(&src, b"before");
        clone_local(&src, &dst).unwrap();
        let branch = "refs/heads/main";
        let old = tip(&dst, branch);
        file_commit(&src, b"after");
        git(&src, &["gc", "--quiet"]);
        let tracking = "refs/remotes/peer/review";
        fetch_local_branch(&src, &dst, branch, tracking).unwrap();
        let index = fs::read(dst.join(".git/index")).unwrap();
        let plan = || pull_plan(&src, &dst, branch, branch, tracking);
        let clean = plan().unwrap();
        assert_eq!(clean.decision, "graph-fast-forward");
        assert_eq!(clean.source, tip(&src, branch));
        fs::write(dst.join("data"), b"dirty").unwrap();
        let dirty = plan().unwrap();
        assert!(dirty.dirty);
        assert_eq!(dirty.decision, "blocked");
        file_commit(&src, b"stale");
        assert!(plan().is_err());
        assert_eq!(old, tip(&dst, branch));
        assert_eq!(index, fs::read(dst.join(".git/index")).unwrap());
        assert_eq!(fs::read(dst.join("data")).unwrap(), b"dirty");
    }
    #[test]
    fn selected_fetch_maps_non_head_branch_to_distinct_tracking_ref() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        let dst = tmp.path().join("destination");
        init(&src, "main");
        init(&dst, "local");
        file_commit(&src, b"topic bytes");
        git(&src, &["branch", "nested/topic"]);
        file_commit(&src, b"main bytes");
        git(&src, &["gc", "--quiet"]);
        let tracking = "refs/remotes/peer/review";
        let got = fetch_local_branch(&src, &dst, "refs/heads/nested/topic", tracking).unwrap();
        assert_eq!(got.new, tip(&src, "nested/topic"));
        assert_eq!(got.new, tip(&dst, tracking));
        assert_eq!(
            git(&dst, &["show", &format!("{tracking}:data")]),
            b"topic bytes"
        );
        for invalid in [
            "refs/heads/local",
            "refs/remotes/bad",
            "refs/remotes/peer/../x",
        ] {
            assert!(fetch_local_branch(&src, &dst, "refs/heads/main", invalid).is_err());
        }
        assert!(fetch_local_branch(&src, &dst, "refs/tags/x", tracking).is_err());
        assert_eq!(tip(&dst, tracking), got.new);
    }

    #[test]
    fn native_fetch_create_and_fast_forward_preserve_dirty_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        let dst = tmp.path().join("destination");
        init(&src, "feature/work");
        init(&dst, "local");
        file_commit(&src, b"first\0binary");
        fs::write(dst.join("mine"), b"base").unwrap();
        git(&dst, &["add", "mine"]);
        git(&dst, &["commit", "-qm", "local"]);
        fs::write(dst.join("mine"), b"staged").unwrap();
        git(&dst, &["add", "mine"]);
        fs::write(dst.join("mine"), b"dirty working bytes").unwrap();
        fs::write(dst.join("untracked"), b"do not touch").unwrap();
        fs::write(
            dst.join(".git/FETCH_HEAD"),
            b"existing fetch head sentinel\n",
        )
        .unwrap();
        let before = protected_state(&dst);
        let local = tip(&dst, "HEAD");
        let first = tip(&src, "HEAD");
        let tracking = "refs/remotes/demo/feature/work";
        let source_before = source_state(&src);
        let result = fetch_local(&src, &dst, "demo").unwrap();
        assert_eq!(result.branch, "refs/heads/feature/work");
        assert_eq!(result.tracking_ref, tracking);
        assert_eq!(result.old, None);
        assert_eq!(result.new, first);
        assert_eq!(tip(&dst, tracking), first);
        assert_eq!(protected_state(&dst), before);
        assert_eq!(tip(&dst, "HEAD"), local);
        assert_eq!(source_state(&src), source_before);
        assert_eq!(tip(&src, "HEAD"), first);
        assert!(!dst.join(".git/logs/refs/remotes").exists());

        // Existing packed tracking refs and packed source objects are accepted.
        git(&dst, &["pack-refs", "--all"]);
        let packed = fs::read(dst.join(".git/packed-refs")).unwrap();
        file_commit(&src, b"new\0binary\xff");
        let second = tip(&src, "HEAD");
        git(&src, &["gc", "--prune=now"]);
        let source_before = source_state(&src);
        let result = fetch_local(&src, &dst, "demo").unwrap();
        assert_eq!(result.old, Some(first.clone()));
        assert_eq!(result.new, second);
        assert_eq!(tip(&dst, tracking), second);
        assert_eq!(
            git(&dst, &["show", &format!("{tracking}:data")]),
            b"new\0binary\xff"
        );
        assert_eq!(protected_state(&dst), before);
        assert_eq!(fs::read(dst.join(".git/packed-refs")).unwrap(), packed);
        assert_eq!(tip(&dst, "HEAD"), local);
        assert_eq!(
            fetch_local(&src, &dst, "demo").unwrap().old,
            Some(second.clone())
        );
        git(&dst, &["fsck", "--strict"]);
        assert_eq!(source_state(&src), source_before);
        assert_eq!(tip(&src, "HEAD"), second);
        assert!(!dst.join(".git/logs/refs/remotes").exists());

        // Source rewind is refused; existing tracking lease and dirt are kept.
        git(&src, &["reset", "--hard", &first]);
        assert!(fetch_local(&src, &dst, "demo").is_err());
        assert_eq!(tip(&dst, tracking), second);
        assert_eq!(protected_state(&dst), before);
        assert_eq!(tip(&dst, "HEAD"), local);
    }

    #[test]
    fn fetch_refuses_unsafe_names_source_corruption_and_target_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        let dst = tmp.path().join("dest");
        init(&src, "main");
        init(&dst, "local");
        file_commit(&src, b"base");
        file_commit(&dst, b"destination data");
        let first = tip(&src, "HEAD");
        for alias in ["..", "nested/alias", "a.lock", "-bad", "bad name"] {
            assert!(fetch_local(&src, &dst, alias).is_err());
        }
        assert!(fetch_local(&src, &src, "demo").is_err());
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&src, &link).unwrap();
        assert!(fetch_local(&link, &dst, "demo").is_err());
        assert!(fetch_local(&dst, &link, "demo").is_err());
        assert!(!dst.join(".git/refs/remotes").exists());
        assert!(fetch_local(&link.join("..").join("source"), &dst, "demo").is_err());
        fetch_local(&dst.join("../source"), &dst, "demo").unwrap();
        let tracking = "refs/remotes/demo/main";
        file_commit(&src, b"new payload");
        let lock = dst.join(".git/refs/remotes/demo/main.lock");
        fs::write(&lock, b"other writer").unwrap();
        assert!(fetch_local(&src, &dst, "demo").is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"other writer");
        assert_eq!(tip(&dst, tracking), first);
        fs::remove_file(&lock).unwrap();

        let blob = tip(&src, "HEAD:data");
        let path = src.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"corrupt").unwrap();
        assert!(fetch_local(&src, &dst, "demo").is_err());
        assert_eq!(tip(&dst, tracking), first);
        git(&dst, &["fsck", "--strict"]);
    }

    #[test]
    fn competing_fetches_keep_one_fast_forward_tracking_ref() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        let other = tmp.path().join("other");
        let dst = tmp.path().join("dest");
        init(&src, "main");
        init(&dst, "local");
        file_commit(&src, b"base");
        file_commit(&dst, b"destination");
        git(
            tmp.path(),
            &[
                "clone",
                "-q",
                src.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        fetch_local(&src, &dst, "demo").unwrap();
        file_commit(&src, b"left");
        file_commit(&other, b"right");
        let gate = std::sync::Barrier::new(2);
        let (left, right) = std::thread::scope(|s| {
            let l = s.spawn(|| {
                gate.wait();
                fetch_local(&src, &dst, "demo")
            });
            let r = s.spawn(|| {
                gate.wait();
                fetch_local(&other, &dst, "demo")
            });
            (l.join().unwrap(), r.join().unwrap())
        });
        assert_ne!(left.is_ok(), right.is_ok(), "{left:?} {right:?}");
        let winner = left.or(right).unwrap();
        assert_eq!(tip(&dst, "refs/remotes/demo/main"), winner.new);
        git(&dst, &["fsck", "--strict"]);
    }
}

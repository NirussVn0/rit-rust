//! Exact-path, batch index transactions. The index lock is held across validation
//! and publication; the worktree is never modified. A failed add can leave
//! unreachable immutable blobs, but never a partially staged index.
use super::*;

fn selected_paths(paths: &[PathBuf]) -> Result<BTreeSet<String>> {
    let mut selected = BTreeSet::new();
    for p in paths {
        let name = p
            .to_str()
            .ok_or_else(|| invalid("unsupported path encoding"))?;
        safe_path(name)?;
        if name
            .split('/')
            .any(|c| matches!(c, ".gitattributes" | ".gitmodules"))
        {
            return Err(invalid("attribute/submodule editing unsupported"));
        }
        selected.insert(name.to_owned());
    }
    if selected.is_empty() {
        return Err(invalid("no paths selected"));
    }
    validate_no_prefixes(&selected)?;
    Ok(selected)
}
fn validate_no_prefixes(names: &BTreeSet<String>) -> Result<()> {
    for name in names {
        if name
            .match_indices('/')
            .any(|(i, _)| names.contains(&name[..i]))
        {
            return Err(invalid(
                "directory/file path conflict; exact-path transaction refused",
            ));
        }
    }
    Ok(())
}
pub(super) fn validate_index(entries: &BTreeMap<String, Entry>) -> Result<()> {
    validate_no_prefixes(&entries.keys().cloned().collect())?;
    // The same bound used by read_index; do not write an index we cannot read.
    let total = entries
        .keys()
        .try_fold(32usize, |total, name| {
            total.checked_add((62 + name.len() + 1).div_ceil(8) * 8)
        })
        .ok_or_else(|| invalid("index size overflow"))?;
    if total > MAX_OBJECT || u32::try_from(entries.len()).is_err() {
        return Err(invalid("index exceeds limit"));
    }
    Ok(())
}
fn conflict_with_index(name: &str, entries: &BTreeMap<String, Entry>) -> bool {
    if name
        .match_indices('/')
        .any(|(i, _)| entries.contains_key(&name[..i]))
    {
        return true;
    }
    let prefix = format!("{name}/");
    entries
        .range(prefix.clone()..)
        .next()
        .is_some_and(|(candidate, _)| candidate.starts_with(&prefix))
}

#[derive(Clone, Copy)]
struct ExpectedHead<'a> {
    branch: &'a str,
    tip: Option<&'a str>,
}
impl ExpectedHead<'_> {
    fn validate(self, branch: &str, tip: Option<&str>) -> Result<()> {
        if self.branch != branch || self.tip != tip {
            return Err(invalid("stale HEAD selection"));
        }
        Ok(())
    }
    fn check(self, repo: &Repository) -> Result<()> {
        let branch = repo.head_ref()?;
        let tip = repo.read_ref(&branch)?;
        self.validate(&branch, tip.as_deref())
    }
}

impl Repository {
    pub fn add(&self, path: &Path) -> Result<()> {
        self.add_many(&[path.to_owned()])
    }

    /// Stage a batch of explicit regular files or deletions as one index update.
    /// Ignored untracked paths and directory/file replacements are unsupported.
    /// The caller must prevent concurrent untrusted worktree renames.
    pub fn add_many(&self, paths: &[PathBuf]) -> Result<()> {
        self.add_many_impl(paths, None, None)
    }

    /// Stage only if the locked index still matches the exact selection token.
    /// None as the expected fingerprint means the index must still be absent.
    pub fn add_many_if_index(&self, paths: &[PathBuf], expected: Option<&str>) -> Result<()> {
        self.add_many_impl(paths, Some(expected), None)
    }

    /// Check both index and the observed HEAD branch/tip under the index lock.
    /// HEAD is rechecked before publication. External ref/checkout concurrency
    /// remains unsupported; this is not an atomic cross-ref/index CAS.
    pub fn add_many_if_state(
        &self,
        paths: &[PathBuf],
        expected_index: Option<&str>,
        expected_branch: &str,
        expected_tip: Option<&str>,
    ) -> Result<()> {
        self.add_many_impl(
            paths,
            Some(expected_index),
            Some(ExpectedHead {
                branch: expected_branch,
                tip: expected_tip,
            }),
        )
    }

    fn add_many_impl(
        &self,
        paths: &[PathBuf],
        expected: Option<Option<&str>>,
        expected_head: Option<ExpectedHead<'_>>,
    ) -> Result<()> {
        let selected = selected_paths(paths)?;
        let mode_policy = self.validate_layout_inner(false)?;
        let wd = self.worktree()?;
        self.reject_attributes()?;
        let lock = Lock::new(&self.git_dir.join("index"))?;
        let (original, fingerprint) = self.read_index_snapshot()?;
        if expected.is_some_and(|expected| expected != fingerprint.as_deref()) {
            return Err(invalid("stale index selection"));
        }
        if let Some(head) = expected_head {
            head.check(self)?;
        }
        validate_index(&original)?;
        // Metadata/path checks for every selected entry before writing blobs.
        // Files are still read in bounded increments in the second phase.
        let mut planned = Vec::new();
        for name in &selected {
            if conflict_with_index(name, &original) {
                return Err(invalid("directory/file replacement unsupported"));
            }
            let p = wd.join(name);
            no_symlink(&p)?;
            match fs::symlink_metadata(&p) {
                Ok(m) if m.is_file() => {
                    if !original.contains_key(name) && ignore_rules::ignored_untracked(self, name)?
                    {
                        return Err(invalid("ignored untracked path; force-add unsupported"));
                    }
                    if m.len() > MAX_OBJECT as u64 {
                        return Err(invalid("file exceeds supported limit"));
                    }
                    planned.push((
                        name.clone(),
                        Some(mode_policy.regular(&m, original.get(name).map(|e| e.mode))),
                    ));
                }
                Ok(_) => return Err(invalid("add accepts explicit regular file only")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if !original.contains_key(name) {
                        return Err(e);
                    }
                    planned.push((name.clone(), None));
                }
                Err(e) => return Err(e),
            }
        }
        let mut candidate = original.clone();
        for (name, mode) in planned {
            if let Some(mode) = mode {
                let p = wd.join(&name);
                no_symlink(&p)?;
                let m = fs::symlink_metadata(&p)?;
                if !m.is_file()
                    || mode_policy.regular(&m, original.get(&name).map(|e| e.mode)) != mode
                {
                    return Err(invalid("file type/mode changed while staging"));
                }
                let data = read_small(&p, MAX_OBJECT)?;
                let oid = self.insert("blob", &data)?;
                candidate.insert(name, Entry { mode, oid });
            } else {
                // If a deletion vanished during planning and returned during
                // staging, fail rather than remove an index entry silently.
                let p = wd.join(&name);
                no_symlink(&p)?;
                match fs::symlink_metadata(&p) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                    Ok(_) => return Err(invalid("deleted path changed while staging")),
                }
                candidate.remove(&name);
            }
        }
        validate_index(&candidate)?;
        if let Some(head) = expected_head {
            head.check(self)?;
        }
        if self.local_file_mode_policy()? != mode_policy {
            return Err(invalid("core.fileMode changed while staging"));
        }
        if candidate == original {
            return Ok(());
        }
        self.write_index_locked(lock, &candidate)
    }

    /// Restore selected index entries from the pinned HEAD tree (or remove
    /// index-only entries, including in an unborn branch). Never writes the
    /// worktree. Concurrent external ref updates/checkout are unsupported;
    /// a changed branch or tip observed before publication is rejected.
    pub fn unstage_many(&self, paths: &[PathBuf]) -> Result<()> {
        self.unstage_many_impl(paths, None, None)
    }

    /// Unstage only if the locked index still matches the exact selection token.
    /// None as the expected fingerprint means the index must still be absent.
    pub fn unstage_many_if_index(&self, paths: &[PathBuf], expected: Option<&str>) -> Result<()> {
        self.unstage_many_impl(paths, Some(expected), None)
    }

    /// Unstage against the observed index and HEAD, never silently selecting a
    /// newer HEAD just because its ref changed without changing index bytes.
    /// Concurrent external ref/checkout remains unsupported.
    pub fn unstage_many_if_state(
        &self,
        paths: &[PathBuf],
        expected_index: Option<&str>,
        expected_branch: &str,
        expected_tip: Option<&str>,
    ) -> Result<()> {
        self.unstage_many_impl(
            paths,
            Some(expected_index),
            Some(ExpectedHead {
                branch: expected_branch,
                tip: expected_tip,
            }),
        )
    }

    fn unstage_many_impl(
        &self,
        paths: &[PathBuf],
        expected: Option<Option<&str>>,
        expected_head: Option<ExpectedHead<'_>>,
    ) -> Result<()> {
        let selected = selected_paths(paths)?;
        self.validate_layout_inner(false)?;
        self.worktree()?;
        let lock = Lock::new(&self.git_dir.join("index"))?;
        let (original, fingerprint) = self.read_index_snapshot()?;
        if expected.is_some_and(|expected| expected != fingerprint.as_deref()) {
            return Err(invalid("stale index selection"));
        }
        validate_index(&original)?;
        let branch = self.head_ref()?;
        let tip = self.read_ref(&branch)?;
        if let Some(head) = expected_head {
            head.validate(&branch, tip.as_deref())?;
        }
        let head = self.entries_at(tip.as_deref())?;
        let mut candidate = original.clone();
        for name in selected {
            if let Some(entry) = head.get(&name) {
                candidate.insert(name, entry.clone());
            } else if candidate.remove(&name).is_none() {
                return Err(invalid("path not present in HEAD or index"));
            }
        }
        validate_index(&candidate)?;
        if self.head_ref()? != branch || self.read_ref(&branch)? != tip {
            return Err(invalid("HEAD changed while unstaging"));
        }
        if candidate == original {
            return Ok(());
        }
        self.write_index_locked(lock, &candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    fn git(wd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(wd)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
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
        String::from_utf8(out.stdout).unwrap()
    }
    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }
    fn stage_bytes(r: &Repository) -> Vec<u8> {
        fs::read(r.git_dir.join("index")).unwrap()
    }
    #[test]
    fn atomic_batch_matches_stock_git_add_and_restore_staged() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let native = root.join("native");
        fs::create_dir(&native).unwrap();
        git(&native, &["init", "-qb", "main"]);
        for name in ["edited", "removed", "clean"] {
            fs::write(native.join(name), b"old\n").unwrap();
        }
        git(&native, &["add", "edited", "removed", "clean"]);
        git(&native, &["commit", "-qm", "base"]);
        git(root, &["clone", "-q", "native", "oracle"]);
        let oracle = root.join("oracle");
        for wd in [&native, &oracle] {
            fs::write(wd.join("edited"), b"new\n").unwrap();
            fs::remove_file(wd.join("removed")).unwrap();
            fs::write(wd.join("added"), b"added\0binary").unwrap();
        }
        let r = Repository::open(&native).unwrap();
        r.add_many(&paths(&["added", "edited", "removed", "added"]))
            .unwrap();
        git(&oracle, &["add", "--", "added", "edited", "removed"]);
        assert_eq!(
            git(&native, &["ls-files", "--stage"]),
            git(&oracle, &["ls-files", "--stage"])
        );
        assert_eq!(
            git(&native, &["status", "--porcelain", "-uall"]),
            git(&oracle, &["status", "--porcelain", "-uall"])
        );
        let unchanged = stage_bytes(&r);
        r.add_many(&paths(&["added", "edited", "added"])).unwrap();
        assert_eq!(stage_bytes(&r), unchanged);
        r.unstage_many(&paths(&["removed", "added", "edited", "edited"]))
            .unwrap();
        git(
            &oracle,
            &["restore", "--staged", "--", "removed", "added", "edited"],
        );
        assert_eq!(
            git(&native, &["ls-files", "--stage"]),
            git(&oracle, &["ls-files", "--stage"])
        );
        assert_eq!(
            git(&native, &["status", "--porcelain", "-uall"]),
            git(&oracle, &["status", "--porcelain", "-uall"])
        );
        for name in ["edited", "added", "clean"] {
            assert_eq!(
                fs::read(native.join(name)).unwrap(),
                fs::read(oracle.join(name)).unwrap()
            );
        }
        assert!(!native.join("removed").exists());
        let unchanged = stage_bytes(&r);
        r.unstage_many(&paths(&["edited", "clean"])).unwrap();
        assert_eq!(stage_bytes(&r), unchanged);
        git(&native, &["fsck", "--strict"]);
    }

    #[test]
    fn invalid_second_path_or_foreign_lock_preserves_index_and_worktree() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let r = Repository::init(wd, false).unwrap();
        fs::write(wd.join("tracked"), b"old").unwrap();
        r.add(Path::new("tracked")).unwrap();
        r.commit("base", "Test", "a@b").unwrap();
        fs::write(wd.join("tracked"), b"new").unwrap();
        fs::write(wd.join("fresh"), b"fresh").unwrap();
        fs::write(wd.join(".gitignore"), b"ignored\n").unwrap();
        fs::write(wd.join("ignored"), b"ignored").unwrap();
        let before = stage_bytes(&r);
        for invalid_name in ["../bad", "missing", "ignored"] {
            assert!(r.add_many(&paths(&["tracked", invalid_name])).is_err());
            assert_eq!(stage_bytes(&r), before);
        }
        assert!(r.add_many(&[]).is_err());
        r.add_many(&paths(&["fresh", "tracked"])).unwrap();
        let staged = stage_bytes(&r);
        assert!(r.unstage_many(&paths(&["fresh", "missing"])).is_err());
        assert_eq!(stage_bytes(&r), staged);
        let lock = r.git_dir.join("index.lock");
        fs::write(&lock, b"foreign").unwrap();
        assert!(r.add_many(&paths(&["fresh"])).is_err());
        assert!(r.unstage_many(&paths(&["fresh", "tracked"])).is_err());
        assert_eq!(stage_bytes(&r), staged);
        assert_eq!(fs::read(&lock).unwrap(), b"foreign");
        assert_eq!(fs::read(wd.join("tracked")).unwrap(), b"new");
        assert_eq!(fs::read(wd.join("fresh")).unwrap(), b"fresh");
        assert_eq!(fs::read(wd.join("ignored")).unwrap(), b"ignored");
    }

    #[test]
    fn unborn_unstage_and_duplicate_paths() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let r = Repository::init(wd, false).unwrap();
        fs::write(wd.join("a"), b"x").unwrap();
        fs::write(wd.join("b"), b"y").unwrap();
        r.add_many(&paths(&["a", "b", "a"])).unwrap();
        assert_eq!(r.read_index().unwrap().len(), 2);
        r.unstage_many(&paths(&["a", "a", "b"])).unwrap();
        assert!(r.read_index().unwrap().is_empty());
        assert_eq!(r.head_tip().unwrap(), None);
        assert!(git(wd, &["ls-files", "--stage"]).is_empty());
        assert_eq!(fs::read(wd.join("a")).unwrap(), b"x");
        assert_eq!(fs::read(wd.join("b")).unwrap(), b"y");
    }

    #[test]
    fn unsupported_directory_file_replacements_are_non_mutating() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let r = Repository::init(wd, false).unwrap();
        fs::write(wd.join("dir"), b"file").unwrap();
        r.add(Path::new("dir")).unwrap();
        r.commit("base", "Test", "a@b").unwrap();
        fs::remove_file(wd.join("dir")).unwrap();
        fs::create_dir(wd.join("dir")).unwrap();
        fs::write(wd.join("dir/child"), b"child").unwrap();
        let before = stage_bytes(&r);
        assert!(r.add_many(&paths(&["dir/child"])).is_err());
        assert!(r.add_many(&paths(&["dir", "dir/child"])).is_err());
        assert_eq!(stage_bytes(&r), before);
        git(wd, &["add", "-A"]);
        let replaced = stage_bytes(&r);
        assert!(r.unstage_many(&paths(&["dir"])).is_err());
        assert!(r.unstage_many(&paths(&["dir", "dir/child"])).is_err());
        assert_eq!(stage_bytes(&r), replaced);
        assert_eq!(fs::read(wd.join("dir/child")).unwrap(), b"child");
    }
}

#[cfg(test)]
mod fingerprint_tests {
    use super::*;
    #[test]
    fn expected_fingerprint_rejects_stale_and_matches_exact_bytes() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let r = Repository::init(wd, false).unwrap();
        fs::write(wd.join("a"), b"a").unwrap();
        fs::write(wd.join("b"), b"b").unwrap();
        assert_eq!(r.index_fingerprint().unwrap(), None);
        let a = vec![PathBuf::from("a")];
        let b = vec![PathBuf::from("b")];
        r.add_many_if_index(&a, None).unwrap();
        let first = r.index_fingerprint().unwrap().unwrap();
        assert_eq!(first, digest(&fs::read(r.git_dir.join("index")).unwrap()));
        r.add_many_if_index(&b, Some(&first)).unwrap();
        let second = r.index_fingerprint().unwrap().unwrap();
        assert_ne!(first, second);
        let saved = fs::read(r.git_dir.join("index")).unwrap();
        assert!(r.unstage_many_if_index(&a, Some(&first)).is_err());
        assert!(r.add_many_if_index(&a, None).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), saved);
        r.unstage_many_if_index(&a, Some(&second)).unwrap();
        assert!(!r.read_index().unwrap().contains_key("a"));
        // Exact fingerprint usable for error classification even if another
        // process supplied malformed bytes; the edit API still refuses them.
        fs::write(r.git_dir.join("index"), b"malformed").unwrap();
        assert_eq!(r.index_fingerprint().unwrap(), Some(digest(b"malformed")));
        assert!(r
            .add_many_if_index(&a, Some(&digest(b"malformed")))
            .is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), b"malformed");
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use std::process::Command;
    fn git(wd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(wd)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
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
    fn ref_only_and_symbolic_head_changes_reject_stale_state_even_with_matching_index() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let r = Repository::init(wd, false).unwrap();
        let a = vec![PathBuf::from("a")];
        let b = vec![PathBuf::from("b")];
        fs::write(wd.join("a"), b"base").unwrap();
        r.add_many(&a).unwrap();
        let old = r.commit("old", "Test", "a@b").unwrap();
        fs::write(wd.join("a"), b"staged").unwrap();
        r.add_many(&a).unwrap();
        fs::write(wd.join("b"), b"untracked").unwrap();
        let fingerprint = r.index_fingerprint().unwrap();
        let saved = fs::read(r.git_dir.join("index")).unwrap();
        let branch = "refs/heads/main";
        // Create a real Git commit with the old HEAD tree, then update only the
        // branch ref. The index remains byte-for-byte unchanged.
        let tree = git(wd, &["rev-parse", "HEAD^{tree}"]);
        let newer = git(wd, &["commit-tree", &tree, "-p", &old, "-m", "ref-only"]);
        git(wd, &["update-ref", branch, &newer, &old]);
        assert_eq!(r.index_fingerprint().unwrap(), fingerprint);
        assert!(r
            .add_many_if_state(&b, fingerprint.as_deref(), branch, Some(&old))
            .is_err());
        assert!(r
            .unstage_many_if_state(&a, fingerprint.as_deref(), branch, Some(&old))
            .is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), saved);
        assert_eq!(fs::read(wd.join("a")).unwrap(), b"staged");
        assert_eq!(fs::read(wd.join("b")).unwrap(), b"untracked");
        // Real symbolic HEAD switch, same commit and same index.
        git(wd, &["branch", "other", &newer]);
        git(wd, &["symbolic-ref", "HEAD", "refs/heads/other"]);
        assert_eq!(r.head_tip().unwrap().as_deref(), Some(newer.as_str()));
        assert_eq!(r.index_fingerprint().unwrap(), fingerprint);
        assert!(r
            .add_many_if_state(&b, fingerprint.as_deref(), branch, Some(&newer))
            .is_err());
        assert!(r
            .unstage_many_if_state(&a, fingerprint.as_deref(), branch, Some(&newer))
            .is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), saved);
        r.unstage_many_if_state(&a, fingerprint.as_deref(), "refs/heads/other", Some(&newer))
            .unwrap();
        assert_eq!(git(wd, &["show", ":a"]), "base");
        assert_eq!(fs::read(wd.join("a")).unwrap(), b"staged");
    }
}

//! Typed remote-tracking ref API for the explicitly selected local-fetch lane.
//! Branch HEADs keep their existing refs/heads-only validation. Tracking refs
//! never follow symbolic refs, never touch the worktree, and never force-update.
use super::*;

impl Repository {
    /// Build a safe full tracking ref from an explicit local alias and a full
    /// source branch name. This does not add or bind a remote in Git config.
    pub fn tracking_ref_name(alias: &str, branch: &str) -> Result<String> {
        if alias.is_empty()
            || alias.len() > 100
            || !alias.as_bytes()[0].is_ascii_alphanumeric()
            || !alias
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(invalid("invalid tracking alias"));
        }
        check_ref(branch)?;
        let tail = branch
            .strip_prefix("refs/heads/")
            .expect("branch prefix validated");
        // HEAD under each remote is reserved for Git's symbolic remote HEAD.
        if tail == "HEAD"
            || tail.starts_with("HEAD/")
            || tail.starts_with('-')
            || tail.split('/').any(|part| part.len() > 255)
        {
            return Err(invalid("unsupported tracking branch name"));
        }
        let name = format!("refs/remotes/{alias}/{tail}");
        if name.len() > 4000 {
            return Err(invalid("tracking ref name too long"));
        }
        Ok(name)
    }

    /// Read one direct commit tracking ref; loose ref takes precedence over a
    /// packed ref. A symbolic or malformed loose ref is an error, not fallback.
    pub fn read_tracking_ref(&self, alias: &str, branch: &str) -> Result<Option<String>> {
        self.read_named_commit_ref(&Self::tracking_ref_name(alias, branch)?)
    }

    /// Publish exactly one remote-tracking ref iff the effective old ref is
    /// still expected and the new commit is a fast-forward (or a creation).
    /// The destination object closure must already be complete.
    pub fn cas_tracking_ref(
        &self,
        alias: &str,
        branch: &str,
        expected: Option<&str>,
        new: &str,
    ) -> Result<()> {
        self.cas_named_commit_ref(
            &Self::tracking_ref_name(alias, branch)?,
            expected,
            new,
            true,
        )
    }

    /// Advance one existing branch in a managed bare repository. The caller
    /// must serialize live write authorization with this call. This gate
    /// accepts only already present immutable objects; it never ingests bytes.
    pub fn publish_received_tip(&self, name: &str, expected: &str, new: &str) -> Result<()> {
        check_ref(name)?;
        oid_bytes(expected)?;
        oid_bytes(new)?;
        if self.work_dir.is_some() || [expected, new].iter().any(|s| s.bytes().all(|b| b == b'0')) {
            return Err(invalid(
                "receive requires a bare repository and two existing tips",
            ));
        }
        // Deliberately accept only the managed bare template. Opening a
        // worktree's .git path directly also yields work_dir == None.
        self.validate_layout()?;
        let config = read_small(&self.git_dir.join("config"), 4096)?;
        if config != b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = true\n\tlogallrefupdates = false\n" {
            return Err(invalid("managed bare configuration required"));
        }
        self.cas_named_impl(name, Some(expected), new, true, true)
    }

    // Internal only. Public callers must validate the selected namespace first.
    pub(super) fn read_named_commit_ref(&self, name: &str) -> Result<Option<String>> {
        let p = self.git_dir.join(name);
        no_symlink(&p)?;
        match read_small(&p, 4096) {
            Ok(d) => {
                let s = std::str::from_utf8(&d)
                    .map_err(|_| invalid("invalid ref"))?
                    .trim_end();
                oid_bytes(s)?;
                Ok(Some(s.into()))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Ok(packed_refs::read_packed_refs(&self.git_dir)?.remove(name))
            }
            Err(e) => Err(e),
        }
    }

    /// Shared branch/tracking loose-ref CAS. Caller validated namespace;
    /// tracking operations always request nonforce fast-forward.
    pub(super) fn cas_named_commit_ref(
        &self,
        name: &str,
        expected: Option<&str>,
        new: &str,
        require_fast_forward: bool,
    ) -> Result<()> {
        self.cas_named_impl(name, expected, new, require_fast_forward, false)
    }

    fn cas_named_impl(
        &self,
        name: &str,
        expected: Option<&str>,
        new: &str,
        require_fast_forward: bool,
        receive: bool,
    ) -> Result<()> {
        self.validate_layout()?;
        let p = self.git_dir.join(name);
        no_symlink(&p)?;
        // Serialize RIT ref writers, and fail fast if stock Git is already
        // packing refs. Concurrent external GC/pack-refs/pruning is unsupported.
        let _packed_lock = Lock::new(&self.git_dir.join("packed-refs"))?;
        let packed = packed_refs::read_packed_refs(&self.git_dir)?;
        for other in packed.keys() {
            if other != name
                && (other.starts_with(&format!("{name}/"))
                    || name.starts_with(&format!("{other}/")))
            {
                return Err(invalid("ref name conflicts with packed ref"));
            }
        }
        // Durable parent-directory entries for newly created nested refs.
        // Existing special files/symlinks and file-prefix conflicts fail closed.
        let parent = p.parent().ok_or_else(|| invalid("ref parent required"))?;
        ensure_ref_parents(&self.git_dir, parent)?;
        let lock = Lock::new(&p)?;
        if self.read_named_commit_ref(name)?.as_deref() != expected {
            return Err(invalid("ref changed"));
        }
        if self.read_verified(new)?.kind != "commit" {
            return Err(invalid("branch tip not a commit"));
        }
        if receive {
            self.reachable_bounded(new, 10_000, 8 * 1024 * 1024)?;
        } else {
            self.reachable(new)?;
        }
        if require_fast_forward {
            // Keep an already-equal tracking ref untouched. The lease and
            // complete object closure were checked under lock above.
            if expected == Some(new) {
                return Ok(());
            }
            if let Some(old) = expected {
                if !self.is_ancestor(old, new)? {
                    return Err(invalid("non-fast-forward tracking ref refused"));
                }
            }
        }
        lock.publish(&p, format!("{new}\n").as_bytes())
    }
}

fn ensure_ref_parents(git_dir: &Path, parent: &Path) -> Result<()> {
    let relative = parent
        .strip_prefix(git_dir)
        .map_err(|_| invalid("ref parent outside Git directory"))?;
    let mut current = git_dir.to_owned();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err(invalid("invalid ref parent"));
        };
        let next = current.join(name);
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(invalid("ref parent is not a real directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(&next) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        if !fs::symlink_metadata(&next)?.is_dir() {
                            return Err(invalid("ref directory creation raced"));
                        }
                    }
                    Err(e) => return Err(e),
                }
                sync_dir(&current)?;
            }
            Err(e) => return Err(e),
        }
        current = next;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn two_commits(dir: &Path) -> (Repository, String, String) {
        let repo = Repository::init(dir, false).unwrap();
        fs::write(dir.join("file"), b"a").unwrap();
        repo.add(Path::new("file")).unwrap();
        let old = repo.commit("a", "Test", "test@example.invalid").unwrap();
        fs::write(dir.join("file"), b"b").unwrap();
        repo.add(Path::new("file")).unwrap();
        let new = repo.commit("b", "Test", "test@example.invalid").unwrap();
        (repo, old, new)
    }
    #[test]
    fn bare_receive_requires_exact_lease_and_fast_forward() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, old, new) = two_commits(tmp.path());
        let name = "refs/heads/main";
        assert!(src.publish_received_tip(name, &old, &new).is_err());
        assert!(Repository::open(&src.git_dir)
            .unwrap()
            .publish_received_tip(name, &new, &new)
            .is_err());
        let dest = tempfile::tempdir().unwrap();
        let repo = Repository::init(dest.path(), true).unwrap();
        for oid in src.reachable(&new).unwrap() {
            let obj = src.read_verified(&oid).unwrap();
            repo.insert(&obj.kind, &obj.data).unwrap();
        }
        assert!(repo.publish_received_tip(name, &old, &new).is_err());
        repo.cas_ref(name, None, &old).unwrap();
        // Remove an object needed by the proposed tip. Never publish first.
        let blob = src
            .reachable(&new)
            .unwrap()
            .into_iter()
            .find(|id| {
                let obj = src.read_verified(id).unwrap();
                obj.kind == "blob" && obj.data == b"b"
            })
            .unwrap();
        let path = repo
            .git_dir
            .join("objects")
            .join(&blob[..2])
            .join(&blob[2..]);
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(repo.publish_received_tip(name, &old, &new).is_err());
        assert_eq!(repo.read_ref(name).unwrap().as_deref(), Some(old.as_str()));
        fs::write(&path, &bytes).unwrap();

        // Two receivers race on the same expected ref. Only one may ACK.
        let barrier = std::sync::Barrier::new(2);
        let attempt = || {
            barrier.wait();
            repo.publish_received_tip(name, &old, &new).is_ok()
        };
        let successes = std::thread::scope(|scope| {
            let left = scope.spawn(attempt);
            let right = scope.spawn(attempt);
            usize::from(left.join().unwrap()) + usize::from(right.join().unwrap())
        });
        assert_eq!(successes, 1);
        // A receiver that lost its ACK must read the ref; not ACK a stale lease.
        let reopened = Repository::open(dest.path()).unwrap();
        assert_eq!(
            reopened.read_ref(name).unwrap().as_deref(),
            Some(new.as_str())
        );
        assert!(reopened.publish_received_tip(name, &old, &new).is_err());
        assert!(repo.publish_received_tip(name, &old, &new).is_err());
        assert!(repo.publish_received_tip(name, &new, &old).is_err());
        assert!(repo
            .publish_received_tip(name, &new, &"0".repeat(40))
            .is_err());
        assert_eq!(repo.read_ref(name).unwrap().as_deref(), Some(new.as_str()));
    }
    #[test]
    fn strict_tracking_namespace_and_packed_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let (r, old, new) = two_commits(tmp.path());
        let branch = "refs/heads/feature/work";
        let tracking = "refs/remotes/origin/feature/work";
        assert_eq!(
            Repository::tracking_ref_name("origin", branch).unwrap(),
            tracking
        );
        for alias in ["", "..", "x/y", "x.lock", "-bad", "a b", "a:b"] {
            assert!(Repository::tracking_ref_name(alias, branch).is_err());
        }
        for invalid in [
            "HEAD",
            "refs/remotes/origin/main",
            "refs/heads/HEAD",
            "refs/heads/HEAD/x",
            "refs/heads/../escape",
            "refs/heads/x.lock",
            "refs/heads/-bad",
        ] {
            assert!(Repository::tracking_ref_name("origin", invalid).is_err());
        }
        // A direct packed tracking ref must be recognized without allowing it
        // as a checked-out branch or rewriting packed-refs.
        let packed = format!("{old} {tracking}\n");
        fs::write(r.git_dir.join("packed-refs"), &packed).unwrap();
        assert_eq!(
            r.read_tracking_ref("origin", branch).unwrap().as_deref(),
            Some(old.as_str())
        );
        assert!(r.read_ref(tracking).is_err());
        assert!(r.cas_ref(tracking, Some(&old), &new).is_err());
        assert!(r.cas_tracking_ref("origin", branch, None, &new).is_err());
        r.cas_tracking_ref("origin", branch, Some(&old), &new)
            .unwrap();
        assert_eq!(
            r.read_tracking_ref("origin", branch).unwrap().as_deref(),
            Some(new.as_str())
        );
        assert_eq!(
            fs::read(r.git_dir.join("packed-refs")).unwrap(),
            packed.as_bytes()
        );
        assert!(r
            .cas_tracking_ref("origin", branch, Some(&new), &old)
            .is_err());
        assert_eq!(
            fs::read_to_string(r.git_dir.join(tracking)).unwrap(),
            format!("{new}\n")
        );
        assert_eq!(r.head_tip().unwrap().as_deref(), Some(new.as_str()));
    }
    #[test]
    fn tracking_prefix_conflict_and_symbolic_shadow_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (r, old, new) = two_commits(tmp.path());
        let leaf = r.git_dir.join("refs/remotes/origin/feature");
        fs::create_dir_all(leaf.parent().unwrap()).unwrap();
        fs::write(&leaf, format!("{old}\n")).unwrap();
        assert!(r
            .cas_tracking_ref("origin", "refs/heads/feature/work", None, &new)
            .is_err());
        assert_eq!(fs::read_to_string(&leaf).unwrap(), format!("{old}\n"));
        fs::remove_file(&leaf).unwrap();
        fs::write(
            r.git_dir.join("packed-refs"),
            format!("{old} refs/remotes/origin/feature\n"),
        )
        .unwrap();
        assert!(r
            .cas_tracking_ref("origin", "refs/heads/feature/work", None, &new)
            .is_err());
        fs::write(&leaf, b"ref: refs/heads/main\n").unwrap();
        assert!(r.read_tracking_ref("origin", "refs/heads/feature").is_err());
        assert!(r
            .cas_tracking_ref("origin", "refs/heads/feature", Some(&old), &new)
            .is_err());
        assert_eq!(fs::read(&leaf).unwrap(), b"ref: refs/heads/main\n");
    }
}

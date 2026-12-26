//! Managed repository identity and two-phase creation. Operator owns the local
//! root and database; concurrent untrusted filesystem renames are unsupported.
//! A marker is only identity, not authorization. No automatic adoption or
//! deletion/replacement of an existing final repository or stale staging path.
use anyhow::{ensure, Context, Result};
use rit_control::{Access, Binding, Control, Id, ManagedRepoInfo};
use rit_core::Repository;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub(crate) const ROOT_MARKER: &str = ".rit-managed-root";
pub(crate) const REPO_MARKER: &str = ".rit-managed-id";

fn database_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let parent = absolute.parent().context("database parent required")?;
    let parent = super::real_directory(parent)?;
    let leaf = absolute
        .file_name()
        .context("database file name required")?;
    Ok(parent.join(leaf))
}
fn root_name(root: &Path) -> Result<&str> {
    root.to_str()
        .context("managed root requires a UTF-8 canonical path")
}

fn marker_at(path: &Path) -> Result<[u8; 32]> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && !meta.is_symlink() && meta.len() == 32,
        "invalid managed identity marker"
    );
    let mut file = fs::File::open(path)?;
    let mut bytes = [0; 32];
    file.read_exact(&mut bytes)?;
    let mut extra = [0];
    ensure!(file.read(&mut extra)? == 0, "unexpected marker size");
    Ok(bytes)
}

fn missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

fn validate_root(root: &Path, marker: &[u8; 32]) -> Result<()> {
    ensure!(
        super::real_directory(root)? == root,
        "managed root path changed"
    );
    ensure!(
        &marker_at(&root.join(ROOT_MARKER))? == marker,
        "managed root marker differs"
    );
    Ok(())
}

fn sync_tree(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        !meta.is_symlink(),
        "unexpected symlink in created repository"
    );
    if meta.is_dir() {
        for child in fs::read_dir(path)? {
            sync_tree(&child?.path())?;
        }
    } else {
        ensure!(meta.is_file(), "unexpected file type in created repository");
    }
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Boundary {
    Reserved,
    Staged,
    Published,
    Activated,
}

/// Instantaneous marker/metadata health only; this does not validate object
/// integrity, refs, client connectivity, or authorization for any network user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedHealth {
    IdentityOk,
    AwaitingPublication,
    AwaitingActivation,
    Conflict,
    Unreadable,
}
impl std::fmt::Display for ManagedHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::IdentityOk => "identity OK",
            Self::AwaitingPublication => "awaiting publication",
            Self::AwaitingActivation => "awaiting activation",
            Self::Conflict => "identity/metadata conflict",
            Self::Unreadable => "unreadable",
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedRepoStatus {
    pub repo: ManagedRepoInfo,
    pub health: ManagedHealth,
}

fn health_error(error: &anyhow::Error) -> ManagedHealth {
    if let Some(error) = error.downcast_ref::<std::io::Error>() {
        if error.kind() != std::io::ErrorKind::NotFound {
            return ManagedHealth::Unreadable;
        }
    }
    ManagedHealth::Conflict
}

pub struct ManagedHost {
    control: Control,
    root: PathBuf,
    root_marker: [u8; 32],
}

impl ManagedHost {
    /// Explicitly bind an operator-owned existing root to this database. Legacy
    /// Host must not operate on this directory. Reopening the same binding is safe.
    pub fn open(database: impl AsRef<Path>, root: impl AsRef<Path>) -> Result<Self> {
        let root = super::real_directory(root)?;
        let root = fs::canonicalize(root)?;
        let database = database_path(database.as_ref())?;
        ensure!(
            !database.starts_with(&root),
            "control database must be outside managed root"
        );
        let marker_path = root.join(ROOT_MARKER);
        let (control, root_marker) = if missing(&marker_path)? {
            let entries = fs::read_dir(&root)?.collect::<std::io::Result<Vec<_>>>()?;
            let (control, expected) = if entries.is_empty() {
                let mut control = Control::open(&database)?;
                let expected = control.bind_managed_root(root_name(&root)?)?;
                (control, expected)
            } else {
                // Only a pre-existing database binding with its exact leftover
                // root-marker staging files can resume unfinished root setup.
                // Never hide existing foreign data from the legacy interface.
                let control = Control::open_current(&database)?;
                let expected = control.require_managed_root(root_name(&root)?)?;
                for entry in entries {
                    ensure!(
                        entry
                            .file_name()
                            .to_str()
                            .is_some_and(|n| n.starts_with(".rit-root-marker-"))
                            && marker_at(&entry.path())? == expected,
                        "unmarked managed root is not empty"
                    );
                }
                (control, expected)
            };
            // Create root marker with no replacement. Concurrent bind to the same
            // database resolves to the same marker; other bindings fail closed.
            let mut stage = tempfile::Builder::new()
                .prefix(".rit-root-marker-")
                .tempfile_in(&root)?;
            stage.write_all(&expected)?;
            stage.as_file().sync_all()?;
            match stage.persist_noclobber(&marker_path) {
                Ok(_) => (),
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.error.into()),
            }
            fs::File::open(&root)?.sync_all()?;
            (control, expected)
        } else {
            let control = Control::open_current(&database)?;
            let expected = control.require_managed_root(root_name(&root)?)?;
            (control, expected)
        };
        validate_root(&root, &root_marker)?;
        Ok(Self {
            control,
            root,
            root_marker,
        })
    }

    /// Read an existing binding only. Network adapters must never implicitly
    /// create a registry or its marker when authenticating requests.
    pub fn open_existing(database: impl AsRef<Path>, root: impl AsRef<Path>) -> Result<Self> {
        let database = database_path(database.as_ref())?;
        let meta = fs::symlink_metadata(&database)?;
        ensure!(
            meta.is_file() && !meta.is_symlink(),
            "database is not an existing file"
        );
        let root = fs::canonicalize(super::real_directory(root)?)?;
        ensure!(
            !database.starts_with(&root),
            "control database must be outside managed root"
        );
        let control = Control::open_current(database)?;
        let root_marker = control.require_managed_root(root_name(&root)?)?;
        validate_root(&root, &root_marker)?;
        Ok(Self {
            control,
            root,
            root_marker,
        })
    }

    fn path(&self, id: Id) -> Result<PathBuf> {
        ensure!(id > 0, "invalid repository ID");
        Ok(self.root.join(format!("repo-{id}.git")))
    }

    fn verify_identity(&self, binding: &Binding) -> Result<PathBuf> {
        validate_root(&self.root, &self.root_marker)?;
        let dest = self.path(binding.repo)?;
        ensure!(
            fs::symlink_metadata(&dest)?.is_dir(),
            "managed repository is not a real directory"
        );
        ensure!(
            marker_at(&dest.join(REPO_MARKER))? == binding.marker,
            "managed repository identity differs"
        );
        for file in ["HEAD", "config"] {
            ensure!(
                fs::symlink_metadata(dest.join(file))?.is_file(),
                "invalid bare metadata file"
            );
        }
        for dir in ["objects", "refs"] {
            ensure!(
                fs::symlink_metadata(dest.join(dir))?.is_dir(),
                "invalid bare metadata directory"
            );
        }
        ensure!(
            missing(&dest.join(".git"))?,
            "managed repository is not bare"
        );
        Ok(dest)
    }

    fn verify_repo(&self, binding: &Binding) -> Result<PathBuf> {
        let dest = self.verify_identity(binding)?;
        let repo = Repository::open(&dest)?;
        ensure!(repo.work_dir.is_none(), "managed repository is not bare");
        Ok(dest)
    }

    fn finish(&mut self, binding: &Binding, hook: impl Fn(Boundary) -> Result<()>) -> Result<()> {
        validate_root(&self.root, &self.root_marker)?;
        let dest = self.path(binding.repo)?;
        if binding.active {
            self.verify_repo(binding)?;
            return Ok(());
        }
        if missing(&dest)? {
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{renameat_with, RenameFlags, CWD};
                let stage = tempfile::Builder::new()
                    .prefix(".rit-managed-create-")
                    .tempdir_in(&self.root)?;
                Repository::init(stage.path(), true)?;
                let mut marker = fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(stage.path().join(REPO_MARKER))?;
                marker.write_all(&binding.marker)?;
                marker.sync_all()?;
                sync_tree(stage.path())?;
                hook(Boundary::Staged)?;
                match renameat_with(CWD, stage.path(), CWD, &dest, RenameFlags::NOREPLACE) {
                    Ok(()) => (),
                    Err(e) if e == rustix::io::Errno::EXIST => (), // competing valid publisher checked below
                    Err(e) => return Err(e.into()),
                }
            }
            #[cfg(not(target_os = "linux"))]
            anyhow::bail!("atomic managed publication requires Linux");
        }
        // A pending final path is accepted only if marker and bare layout match
        // exactly. For power-loss durability re-sync before activating even if a
        // previous process published but died before committing activation.
        self.verify_repo(binding)?;
        let current = self
            .control
            .managed_binding(root_name(&self.root)?, binding.repo)?
            .context("binding disappeared")?;
        ensure!(current.marker == binding.marker, "binding identity changed");
        if !current.active {
            let repo = Repository::open(&dest)?;
            ensure!(
                repo.head_tip()?.is_none(),
                "pending repository contains commits"
            );
        }
        fs::File::open(&dest)?.sync_all()?;
        fs::File::open(&self.root)?.sync_all()?;
        hook(Boundary::Published)?;
        self.control.activate_managed_repo(
            root_name(&self.root)?,
            binding.repo,
            &binding.marker,
        )?;
        hook(Boundary::Activated)?;
        Ok(())
    }

    fn create_with_hook(
        &mut self,
        org: Id,
        name: &str,
        hook: impl Fn(Boundary) -> Result<()>,
    ) -> Result<Id> {
        validate_root(&self.root, &self.root_marker)?;
        let binding = self
            .control
            .reserve_managed_repo(root_name(&self.root)?, org, name)?;
        hook(Boundary::Reserved)?;
        self.finish(&binding, hook)?;
        Ok(binding.repo)
    }

    /// Idempotently create a registered repository; matching org/name returns
    /// its immutable ID, never an existing unrelated filesystem directory.
    pub fn create(&mut self, org: Id, name: &str) -> Result<Id> {
        self.create_with_hook(org, name, |_| Ok(()))
    }

    pub fn recover(&mut self) -> Result<Vec<Id>> {
        validate_root(&self.root, &self.root_marker)?;
        let pending = self.control.pending_managed_repos(root_name(&self.root)?)?;
        let mut result = Vec::new();
        for binding in pending {
            self.finish(&binding, |_| Ok(()))?;
            result.push(binding.repo);
        }
        Ok(result)
    }

    /// Read-only operator registry view. Pending and conflicting rows are
    /// explicit and never trigger recovery; unknown directories are not listed.
    pub fn list(&self) -> Result<Vec<ManagedRepoStatus>> {
        validate_root(&self.root, &self.root_marker)?;
        let rows = self.control.managed_repos(root_name(&self.root)?)?;
        rows.into_iter()
            .map(|repo| {
                let binding = self
                    .control
                    .managed_binding(root_name(&self.root)?, repo.id)?
                    .context("binding disappeared")?;
                // A concurrent creation may activate between reads. Report current
                // state, never imply an identity is fully healthy or writable.
                let mut repo = repo;
                repo.active = binding.active;
                let health = match missing(&self.path(repo.id)?) {
                    Ok(true) if !repo.active => ManagedHealth::AwaitingPublication,
                    Ok(true) => ManagedHealth::Conflict,
                    Err(error) => health_error(&error),
                    Ok(false) => match self.verify_identity(&binding) {
                        Ok(_) if repo.active => ManagedHealth::IdentityOk,
                        Ok(_) => ManagedHealth::AwaitingActivation,
                        Err(error) => health_error(&error),
                    },
                };
                Ok(ManagedRepoStatus { repo, health })
            })
            .collect()
    }

    pub fn repo_identity(&self, id: Id) -> Result<(PathBuf, [u8; 32])> {
        let binding = self
            .control
            .managed_binding(root_name(&self.root)?, id)?
            .context("repository is not registered")?;
        ensure!(binding.active, "repository is pending");
        Ok((self.verify_identity(&binding)?, binding.marker))
    }

    pub fn repo_path(&self, id: Id) -> Result<PathBuf> {
        let (path, _) = self.repo_identity(id)?;
        let repo = Repository::open(&path)?;
        ensure!(repo.work_dir.is_none(), "managed repository is not bare");
        Ok(path)
    }

    /// Live policy check plus active immutable identity. Callers must repeat at
    /// each request and compare the identity to any frozen snapshot launch ID.
    pub fn authorize_repo_identity(
        &mut self,
        token: &str,
        id: Id,
        access: Access,
        now: i64,
    ) -> Result<Option<(PathBuf, [u8; 32])>> {
        if !self.control.authorize(token, id, access, now)? {
            return Ok(None);
        }
        Ok(Some(self.repo_identity(id)?))
    }
    pub fn authorize_repo(
        &mut self,
        token: &str,
        id: Id,
        access: Access,
        now: i64,
    ) -> Result<Option<PathBuf>> {
        Ok(self
            .authorize_repo_identity(token, id, access, now)?
            .map(|(path, _)| path))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    fn setup() -> Result<(tempfile::TempDir, PathBuf, PathBuf, Id)> {
        let t = tempfile::tempdir()?;
        let db = t.path().join("control.db");
        let root = t.path().join("repos");
        fs::create_dir(&root)?;
        let org = Control::open(&db)?.create_org("org")?;
        Ok((t, db, root, org))
    }

    #[test]
    fn list_reports_identity_and_pending_without_recovery() -> Result<()> {
        let (_t, db, root, org) = setup()?;
        let mut h = ManagedHost::open(&db, &root)?;
        let active = h.create(org, "active")?;
        let legacy = Control::open(&db)?.register_repo(org, "legacy")?;
        let unknown = root.join("unknown.git");
        Repository::init(&unknown, true)?;
        assert!(h
            .create_with_hook(org, "waiting", |b| {
                ensure!(b != Boundary::Reserved, "injected");
                Ok(())
            })
            .is_err());
        assert!(h
            .create_with_hook(org, "published", |b| {
                ensure!(b != Boundary::Published, "injected");
                Ok(())
            })
            .is_err());
        let rows = h.list()?;
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.repo.id != legacy));
        let find = |name: &str| rows.iter().find(|r| r.repo.name == name).unwrap();
        assert_eq!(find("active").health, ManagedHealth::IdentityOk);
        assert!(find("active").repo.active);
        assert_eq!(find("active").repo.org_name, "org");
        assert_eq!(find("waiting").health, ManagedHealth::AwaitingPublication);
        assert!(!find("waiting").repo.active);
        assert_eq!(find("published").health, ManagedHealth::AwaitingActivation);
        assert!(!find("published").repo.active);
        fs::write(h.path(active)?.join(REPO_MARKER), [0; 32])?;
        let after = h.list()?;
        assert_eq!(
            after.iter().find(|r| r.repo.id == active).unwrap().health,
            ManagedHealth::Conflict
        );
        assert_eq!(after.iter().filter(|r| !r.repo.active).count(), 2);
        assert!(unknown.exists());
        Ok(())
    }

    // Test-only process harness. The child invokes the same exact test binary,
    // not a hidden production CLI command or kill injection in release builds.
    #[test]
    fn kill_each_boundary_in_real_process() -> Result<()> {
        const CHILD_ENV: &str = "RIT_TEST_MANAGED_KILL_PHASE";
        if let Ok(phase) = std::env::var(CHILD_ENV) {
            let boundary = match phase.as_str() {
                "Reserved" => Boundary::Reserved,
                "Staged" => Boundary::Staged,
                "Published" => Boundary::Published,
                "Activated" => Boundary::Activated,
                _ => anyhow::bail!("invalid test child phase"),
            };
            let fixture = std::env::current_dir()?;
            ensure!(
                fs::read(fixture.join("rit-test-fixture"))? == b"registry-sigkill-v1",
                "not a test fixture"
            );
            let mut h =
                ManagedHost::open_existing(fixture.join("control.db"), fixture.join("repos"))?;
            h.create_with_hook(1, "demo", |at| {
                if at == boundary {
                    let mut ready = fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(fixture.join("ready"))?;
                    ready.write_all(b"ready")?;
                    ready.sync_all()?;
                    // Park forever until the parent sends SIGKILL. No graceful
                    // cleanup/destructors run for this interrupted process.
                    loop {
                        std::thread::park();
                    }
                }
                Ok(())
            })?;
            anyhow::bail!("child unexpectedly passed kill boundary");
        }
        use std::{
            os::unix::process::ExitStatusExt,
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        fn snapshot(path: &Path) -> Result<Vec<(PathBuf, Option<Vec<u8>>)>> {
            fn scan(
                base: &Path,
                p: &Path,
                out: &mut Vec<(PathBuf, Option<Vec<u8>>)>,
            ) -> Result<()> {
                let relative = p.strip_prefix(base)?.to_owned();
                let meta = fs::symlink_metadata(p)?;
                ensure!(!meta.is_symlink(), "unexpected fixture symlink");
                if meta.is_dir() {
                    out.push((relative, None));
                    for entry in fs::read_dir(p)? {
                        scan(base, &entry?.path(), out)?;
                    }
                } else {
                    out.push((relative, Some(fs::read(p)?)));
                }
                Ok(())
            }
            let mut files = vec![];
            scan(path, path, &mut files)?;
            files.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(files)
        }
        fn git(path: &Path, args: &[&str]) -> Result<String> {
            let result = Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()?;
            ensure!(
                result.status.success(),
                "stock Git oracle failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok(String::from_utf8(result.stdout)?.trim().to_owned())
        }
        for phase in ["Reserved", "Staged", "Published", "Activated"] {
            let (t, db, root, org) = setup()?;
            assert_eq!(org, 1);
            drop(ManagedHost::open(&db, &root)?);
            fs::write(t.path().join("rit-test-fixture"), b"registry-sigkill-v1")?;
            let mut child = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "registry::tests::kill_each_boundary_in_real_process",
                    "--nocapture",
                ])
                .current_dir(t.path())
                .env(CHILD_ENV, phase)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()?;
            let start = Instant::now();
            loop {
                if fs::read(t.path().join("ready")).ok().as_deref() == Some(b"ready") {
                    break;
                }
                if let Some(status) = child.try_wait()? {
                    anyhow::bail!("child exited before boundary {phase}: {status}");
                }
                if start.elapsed() >= Duration::from_secs(15) {
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!("child timed out reaching {phase}");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            child.kill()?;
            let status = child.wait()?;
            assert_eq!(status.signal(), Some(9), "not SIGKILL at {phase}");
            let binding = Control::open_current(&db)?
                .managed_binding(root_name(&root)?, 1)?
                .unwrap();
            assert_eq!(binding.active, phase == "Activated");
            let dest = root.join("repo-1.git");
            assert_eq!(dest.exists(), matches!(phase, "Published" | "Activated"));
            let stale = fs::read_dir(&root)?
                .collect::<std::io::Result<Vec<_>>>()?
                .into_iter()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(".rit-managed-create-")
                })
                .map(|e| e.path())
                .collect::<Vec<_>>();
            assert_eq!(stale.len(), usize::from(phase == "Staged"));
            let before = stale
                .iter()
                .map(|path| snapshot(path))
                .collect::<Result<Vec<_>>>()?;
            let mut host = ManagedHost::open_existing(&db, &root)?;
            let health = host.list()?[0].health;
            assert_eq!(
                health,
                match phase {
                    "Reserved" | "Staged" => ManagedHealth::AwaitingPublication,
                    "Published" => ManagedHealth::AwaitingActivation,
                    _ => ManagedHealth::IdentityOk,
                }
            );
            assert_eq!(
                host.recover()?,
                if binding.active { vec![] } else { vec![1] }
            );
            assert!(host.recover()?.is_empty());
            assert_eq!(host.create(org, "demo")?, 1);
            assert_eq!(host.repo_identity(1)?, (dest.clone(), binding.marker));
            assert_eq!(host.list()?[0].health, ManagedHealth::IdentityOk);
            assert_eq!(git(&dest, &["rev-parse", "--is-bare-repository"])?, "true");
            git(&dest, &["fsck", "--strict"])?;
            assert!(super::super::Host::open(&root).is_err());
            for (path, expected) in stale.iter().zip(before) {
                assert_eq!(
                    snapshot(path)?,
                    expected,
                    "stale stage changed after {phase}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn refuse_unmarked_existing_root_and_resume_exact_marker_stage() -> Result<()> {
        let (_t, db, root, _org) = setup()?;
        let foreign = root.join("legacy.git");
        Repository::init(&foreign, true)?;
        let before = fs::read(foreign.join("config"))?;
        assert!(ManagedHost::open(&db, &root).is_err());
        assert!(!root.join(ROOT_MARKER).exists());
        assert_eq!(fs::read(foreign.join("config"))?, before);
        assert!(super::super::Host::open(&root)?.repo_path("legacy").is_ok());
        // Operator explicitly moves the legacy repo elsewhere; simulate the
        // root-setup crash after DB binding and complete staging-marker write.
        fs::rename(&foreign, root.with_file_name("legacy.git"))?;
        let expected = Control::open(&db)?.bind_managed_root(root_name(&root)?)?;
        let leftover = root.join(".rit-root-marker-crash");
        fs::write(&leftover, expected)?;
        assert!(ManagedHost::open_existing(&db, &root).is_err());
        ManagedHost::open(&db, &root)?;
        assert_eq!(marker_at(&root.join(ROOT_MARKER))?, expected);
        assert_eq!(marker_at(&leftover)?, expected); // no stale path deletion
        assert!(ManagedHost::open(root.join("bad.db"), &root).is_err());
        assert!(!root.join("bad.db").exists());
        Ok(())
    }

    #[test]
    fn interrupt_every_create_boundary_and_recover_idempotently() -> Result<()> {
        for boundary in [
            Boundary::Reserved,
            Boundary::Staged,
            Boundary::Published,
            Boundary::Activated,
        ] {
            let (_t, db, root, org) = setup()?;
            let legacy = super::super::Host::open(&root)?;
            let mut h = ManagedHost::open(&db, &root)?;
            assert!(legacy.list().is_err());
            assert!(legacy.create("blocked").is_err());
            assert!(h
                .create_with_hook(org, "demo", |at| {
                    ensure!(at != boundary, "injected interruption");
                    Ok(())
                })
                .is_err());
            drop(h);
            let c = Control::open(&db)?;
            let b = c.managed_binding(root_name(&root)?, 1)?.unwrap();
            assert_eq!(b.active, boundary == Boundary::Activated);
            let dest = root.join("repo-1.git");
            assert_eq!(
                dest.is_dir(),
                matches!(boundary, Boundary::Published | Boundary::Activated)
            );
            drop(c);
            let mut recovered = ManagedHost::open_existing(&db, &root)?;
            if !b.active {
                assert!(recovered.repo_path(1).is_err());
            }
            assert_eq!(
                recovered.recover()?,
                if b.active { vec![] } else { vec![1] }
            );
            assert!(recovered.recover()?.is_empty());
            assert_eq!(recovered.create(org, "demo")?, 1);
            let (path, marker) = recovered.repo_identity(1)?;
            assert_eq!(path, dest);
            assert_eq!(marker, b.marker);
            assert!(Repository::open(path)?.head_tip()?.is_none());
            assert!(super::super::Host::open(&root).is_err());
        }
        Ok(())
    }

    #[test]
    fn concurrent_create_and_recovery_publish_one_identity() -> Result<()> {
        let (_t, db, root, org) = setup()?;
        let mut h = ManagedHost::open(&db, &root)?;
        assert!(h
            .create_with_hook(org, "demo", |at| {
                ensure!(at != Boundary::Reserved, "injected");
                Ok(())
            })
            .is_err());
        drop(h);
        let mut left = ManagedHost::open_existing(&db, &root)?;
        let mut right = ManagedHost::open_existing(&db, &root)?;
        let barrier = std::sync::Barrier::new(2);
        let (l, r) = std::thread::scope(|s| {
            let left = s.spawn(|| {
                barrier.wait();
                left.create(org, "demo")
            });
            let right = s.spawn(|| {
                barrier.wait();
                right.recover()
            });
            (left.join().unwrap(), right.join().unwrap())
        });
        assert_eq!(l?, 1);
        assert!(r?.iter().all(|id| *id == 1));
        let mut h = ManagedHost::open_existing(&db, &root)?;
        assert_eq!(h.create(org, "demo")?, 1);
        assert!(h.recover()?.is_empty());
        assert_eq!(
            fs::read_dir(&root)?
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".git"))
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn foreign_repo_and_stale_stage_never_adopted_or_removed() -> Result<()> {
        let (_t, db, root, org) = setup()?;
        let mut h = ManagedHost::open(&db, &root)?;
        let foreign = root.join("repo-1.git");
        Repository::init(&foreign, true)?;
        fs::write(foreign.join("sentinel"), b"preserve")?;
        let stale = root.join(".rit-managed-create-foreign");
        fs::create_dir(&stale)?;
        fs::write(stale.join("sentinel"), b"preserve")?;
        let original = fs::read(foreign.join("config"))?;
        assert!(h.create(org, "demo").is_err());
        assert!(h.recover().is_err());
        assert!(h.repo_identity(1).is_err());
        assert_eq!(fs::read(foreign.join("sentinel"))?, b"preserve");
        assert_eq!(fs::read(foreign.join("config"))?, original);
        assert_eq!(fs::read(stale.join("sentinel"))?, b"preserve");
        let otherdb = db.with_file_name("other.db");
        assert!(ManagedHost::open(&otherdb, &root).is_err()); // cannot claim marker from another DB
        Ok(())
    }

    #[test]
    fn active_identity_and_policy_fail_closed_on_tampering() -> Result<()> {
        let (t, db, root, org) = setup()?;
        let mut h = ManagedHost::open(&db, &root)?;
        assert!(h.create(org, "../bad").is_err());
        let id = h.create(org, "demo")?;
        let (dest, marker) = h.repo_identity(id)?;
        fs::write(dest.join(REPO_MARKER), [0; 32])?;
        assert!(h.repo_identity(id).is_err());
        fs::write(dest.join(REPO_MARKER), marker)?;
        fs::create_dir(dest.join(".git"))?;
        assert!(h.repo_identity(id).is_err());
        fs::remove_dir(dest.join(".git"))?;
        let head = dest.join("HEAD");
        let head_saved = dest.join("head.saved");
        fs::rename(&head, &head_saved)?;
        std::os::unix::fs::symlink(&head_saved, &head)?;
        assert!(h.repo_identity(id).is_err());
        fs::remove_file(&head)?;
        fs::rename(&head_saved, &head)?;
        let mut c = Control::open(&db)?;
        let user = c.create_user("user")?;
        c.add_member(org, user)?;
        c.grant_user(org, id, user, Access::Read)?;
        let token = c.issue_token(user, id, Access::Read, 1, 100)?;
        assert_eq!(
            h.authorize_repo_identity(&token.secret, id, Access::Read, 2)?,
            Some((dest.clone(), marker))
        );
        assert!(h
            .authorize_repo_identity(&token.secret, id, Access::Write, 2)?
            .is_none());
        c.revoke_token(token.id)?;
        assert!(h
            .authorize_repo_identity(&token.secret, id, Access::Read, 2)?
            .is_none());
        let legacy = t.path().join("legacy");
        fs::create_dir(&legacy)?;
        let other = legacy.join("moved.git");
        fs::rename(&dest, &other)?;
        std::os::unix::fs::symlink(&other, &dest)?;
        assert!(h.repo_path(id).is_err());
        assert!(h.recover()?.is_empty());
        assert!(super::super::Host::open(&legacy)?
            .repo_path("moved")
            .is_err());
        assert_eq!(marker_at(&other.join(REPO_MARKER))?, marker);
        Ok(())
    }
}

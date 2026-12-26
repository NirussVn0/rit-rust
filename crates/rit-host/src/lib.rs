//! Local-only repository management. Host root must be an operator-owned directory
//! not writable by untrusted users. Optional HTTP serving is a bounded bearer-
//! gated loopback snapshot, not a production multi-user deployment.
pub mod http;
pub mod http_client;
pub mod registry;
pub mod transport;
use anyhow::{bail, ensure, Result};
use rit_core::Repository;
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

/// Check the entire existing path, not just its last component. The operator must
/// prevent concurrent untrusted directory renames while using this local host.
fn real_directory(path: impl AsRef<Path>) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut root = PathBuf::new();
    for part in path.components() {
        ensure!(part != Component::ParentDir, "directory cannot contain ..");
        root.push(part);
        ensure!(
            fs::symlink_metadata(&root)?.is_dir(),
            "directory or ancestor not a real directory"
        );
    }
    Ok(root)
}
pub struct Host {
    root: PathBuf,
}
fn check_legacy_root(root: &Path) -> Result<()> {
    real_directory(root)?;
    match fs::symlink_metadata(root.join(registry::ROOT_MARKER)) {
        Ok(_) => bail!("legacy Host cannot open a managed registry root"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
impl Host {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let root = real_directory(path)?;
        check_legacy_root(&root)?;
        Ok(Self { root })
    }
    fn target(&self, name: &str) -> Result<PathBuf> {
        check_legacy_root(&self.root)?;
        ensure!(
            !name.is_empty()
                && name.len() <= 100
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "invalid repository name"
        );
        Ok(self.root.join(format!("{name}.git")))
    }
    pub fn create(&self, name: &str) -> Result<PathBuf> {
        let dest = self.target(name)?;
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{renameat_with, RenameFlags, CWD};
            let staging = tempfile::Builder::new()
                .prefix(".rit-create-")
                .tempdir_in(&self.root)?;
            Repository::init(staging.path(), true)?;
            renameat_with(CWD, staging.path(), CWD, &dest, RenameFlags::NOREPLACE)?;
            fs::File::open(&self.root)?.sync_all()?;
            Ok(dest)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = dest;
            bail!("atomic repository creation unsupported on this platform");
        }
    }
    /// Import only the supported HEAD branch and its reachable objects into a new
    /// managed bare repository. This is not a complete repository backup.
    pub fn import_branch(&self, name: &str, source: &Path) -> Result<PathBuf> {
        let dest = self.target(name)?;
        real_directory(&self.root)?;
        let source = real_directory(source)?;
        transport::clone_bare_local(&source, &dest)?;
        Ok(dest)
    }

    /// Export only the supported HEAD branch to a fresh bare destination outside
    /// the managed host root. No config, hooks, other refs or unreachable objects
    /// are copied. Existing destinations are never overwritten.
    pub fn export_branch(&self, name: &str, destination: &Path) -> Result<()> {
        let source = self.repo_path(name)?;
        let dest = std::path::absolute(destination)?;
        let parent = dest
            .parent()
            .ok_or_else(|| anyhow::anyhow!("destination parent required"))?;
        let parent = real_directory(parent)?;
        ensure!(
            !parent.starts_with(&self.root),
            "export destination must be outside host root"
        );
        let leaf = dest
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("destination must name a directory"))?;
        transport::clone_bare_local(&source, &parent.join(leaf))
    }

    pub fn repo_path(&self, name: &str) -> Result<PathBuf> {
        let dest = self.target(name)?;
        ensure!(
            fs::symlink_metadata(&dest)?.is_dir(),
            "not a real repository directory"
        );
        match fs::symlink_metadata(dest.join(registry::REPO_MARKER)) {
            Ok(_) => bail!("legacy Host cannot open a managed repository"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        for entry in ["HEAD", "objects", "refs", "config"] {
            ensure!(
                !fs::symlink_metadata(dest.join(entry))?.is_symlink(),
                "symlinked repository metadata"
            );
        }
        let repo = Repository::open(&dest)?;
        if repo.work_dir.is_some() {
            bail!("not a bare repository");
        }
        Ok(dest)
    }
    pub fn list(&self) -> Result<Vec<String>> {
        check_legacy_root(&self.root)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if let Some(n) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.strip_suffix(".git"))
            {
                if self.repo_path(n).is_ok() {
                    names.push(n.to_owned());
                }
            }
        }
        names.sort();
        Ok(names)
    }
    pub fn inspect(&self, name: &str) -> Result<(String, Option<String>)> {
        let r = Repository::open(self.repo_path(name)?)?;
        Ok((r.head_ref()?, r.head_tip()?))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lifecycle() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let h = Host::open(tmp.path())?;
        for n in ["..", "a/b", "x.git", "", "-bad"] {
            assert!(h.create(n).is_err());
        }
        h.create("demo")?;
        assert!(h.create("demo").is_err());
        assert_eq!(h.list()?, vec!["demo"]);
        assert!(h.inspect("demo")?.1.is_none());
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn refuses_link() -> Result<()> {
        let t = tempfile::tempdir()?;
        let h = Host::open(t.path())?;
        std::os::unix::fs::symlink(t.path(), t.path().join("link.git"))?;
        assert!(h.repo_path("link").is_err());
        assert!(h.create("link").is_err());
        Ok(())
    }
}

pub mod receive;

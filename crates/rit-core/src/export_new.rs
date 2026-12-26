//! Absent-only publication in an explicit, trusted output directory.
use std::{io, path::Path};

#[cfg(target_os = "linux")]
pub fn export_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish(path, bytes, || ())
}

#[cfg(target_os = "linux")]
fn publish(path: &Path, bytes: &[u8], before_link: impl FnOnce()) -> io::Result<()> {
    use rustix::fs::{linkat, open, openat, statat, AtFlags, Mode, OFlags, CWD};
    use std::{fs::File, io::Write, os::fd::AsRawFd};
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected absolute ordinary path outside repositories",
        )
    };
    let raw = path
        .to_str()
        .and_then(|p| p.strip_prefix('/'))
        .ok_or_else(bad)?;
    let mut parts = raw.split('/').peekable();
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = open("/", flags, Mode::empty())?;
    loop {
        let part = parts.next().ok_or_else(bad)?;
        if part.is_empty() || part.starts_with('.') || part.chars().any(char::is_control) {
            return Err(bad());
        }
        // Refuse ordinary worktrees and bare Git metadata. Never follow marker links.
        for marker in [".git", "HEAD"] {
            match statat(&dir, marker, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) => return Err(bad()),
                Err(rustix::io::Errno::NOENT) => (),
                Err(e) => return Err(e.into()),
            }
        }
        if parts.peek().is_some() {
            dir = openat(&dir, part, flags, Mode::empty())?;
            continue;
        }
        let tmp = openat(
            &dir,
            ".",
            OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        let mut file = File::from(tmp);
        file.write_all(bytes)?;
        file.sync_all()?;
        before_link();
        let source = format!("/proc/self/fd/{}", file.as_raw_fd());
        linkat(CWD, source.as_str(), &dir, part, AtFlags::SYMLINK_FOLLOW)?;
        return File::from(dir)
            .sync_all()
            .map_err(|e| io::Error::other(format!("published file; directory sync failed: {e}")));
    }
}

#[cfg(not(target_os = "linux"))]
pub fn export_new(_: &Path, _: &[u8]) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic export requires Linux",
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn exit_after_sync_leaves_no_name() {
        const KEY: &str = "RIT_EXPORT_NEW_TEST_EXIT_PATH";
        if let Some(p) = std::env::var_os(KEY) {
            publish(Path::new(&p), b"fully written but not published", || {
                std::process::exit(74)
            })
            .unwrap();
            panic!("expected child exit");
        }
        let dir = tempfile::Builder::new()
            .prefix("rit-export-crash-")
            .tempdir_in("/dev/shm")
            .unwrap();
        let dest = dir.path().join("out");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "export_new::tests::exit_after_sync_leaves_no_name",
            ])
            .env(KEY, &dest)
            .status()
            .unwrap();
        assert_eq!(child.code(), Some(74));
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
}

//! Linked slot metadata only. Never resolve its external checkout pointer.
use crate::Repository;
use std::io;
impl Repository {
    #[cfg(target_os = "linux")]
    pub fn linked_worktrees(&self) -> io::Result<Vec<(String, String, bool)>> {
        use rustix::fs::{open, openat, Dir, Mode, OFlags};
        use std::{fs::File, io::Read};
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "unsupported worktree metadata");
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let base = open(&self.git_dir, flags, Mode::empty())?;
        let slots = match openat(&base, "worktrees", flags, Mode::empty()) {
            Ok(d) => d,
            Err(rustix::io::Errno::NOENT) => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in Dir::read_from(&slots)? {
            let entry = entry?;
            let id = entry.file_name().to_str().map_err(|_| bad())?;
            if matches!(id, "." | "..") {
                continue;
            }
            if out.len() >= 256
                || id.starts_with('.')
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                return Err(bad());
            }
            let dir = openat(&slots, id, flags, Mode::empty())?;
            let read = |name: &str| -> io::Result<String> {
                let f = File::from(openat(
                    &dir,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )?);
                if !f.metadata()?.is_file() {
                    return Err(bad());
                }
                let mut s = String::new();
                f.take(4097).read_to_string(&mut s)?;
                if s.len() > 4096 {
                    return Err(bad());
                }
                Ok(s)
            };
            if read("commondir")? != "../..\n" {
                return Err(bad());
            }
            let hp = read("HEAD")?;
            let h = hp.strip_suffix('\n').ok_or_else(bad)?;
            let value = if let Some(r) = h.strip_prefix("ref: refs/heads/") {
                if r.is_empty()
                    || r.split('/')
                        .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with(".lock"))
                    || r.ends_with('.')
                    || r.contains("..")
                    || !r
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
                {
                    return Err(bad());
                }
                format!("refs/heads/{r}")
            } else if h.len() == 40
                && h.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                h.to_owned()
            } else {
                return Err(bad());
            };
            let loc = read("gitdir")?;
            let loc = loc.strip_suffix('\n').ok_or_else(bad)?;
            if !loc.starts_with('/') || !loc.ends_with("/.git") || loc.chars().any(char::is_control)
            {
                return Err(bad());
            }
            let locked = match read("locked") {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => return Err(e),
            };
            out.push((id.to_owned(), value, locked));
        }
        out.sort();
        Ok(out)
    }
    #[cfg(not(target_os = "linux"))]
    pub fn linked_worktrees(&self) -> io::Result<Vec<(String, String, bool)>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "requires Linux"))
    }
}

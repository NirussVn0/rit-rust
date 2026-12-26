//! Bounded fixed-path HEAD and stash transition inventory; identities are not proofs of object availability.
use super::{invalid, Repository, Result};
use rustix::fs::{open, openat, Mode, OFlags};
use std::{fs::File, io::Read};
fn valid_ident(header: &[u8]) -> bool {
    let mut parts = header.rsplitn(3, |b| *b == b' ');
    let (Some(zone), Some(epoch), Some(identity)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    zone.len() == 5
        && matches!(zone[0], b'+' | b'-')
        && zone[1..].iter().all(u8::is_ascii_digit)
        && zone[1..3] <= b"23"[..]
        && zone[3..5] <= b"59"[..]
        && !epoch.is_empty()
        && epoch.len() <= 20
        && epoch.iter().all(u8::is_ascii_digit)
        && std::str::from_utf8(epoch).is_ok_and(|s| s.parse::<u64>().is_ok())
        && identity.ends_with(b">")
        && identity.windows(2).any(|w| w == b" <")
        && !identity.iter().any(|b| b.is_ascii_control())
}

impl Repository {
    pub fn head_reflog(&self, limit: usize) -> Result<Vec<(String, String)>> {
        self.fixed_reflog(limit, false)?
            .ok_or_else(|| invalid("missing HEAD log"))
    }

    /// None means a missing stash log; Some(empty) means an existing empty log.
    pub fn stash_reflog(&self, limit: usize) -> Result<Option<Vec<(String, String)>>> {
        self.fixed_reflog(limit, true)
    }

    /// Verify role commits and immediate tree objects; role names describe Git's
    /// stash parent layout, not the authorship or availability of every blob.
    pub fn inspect_stash(&self, oid: &str) -> Result<Vec<(&'static str, String, String)>> {
        super::oid_bytes(oid)?;
        if !self
            .stash_reflog(256)?
            .unwrap_or_default()
            .iter()
            .any(|(_, n)| n == oid)
        {
            return Err(invalid("exact commit absent from newest 256 stash records"));
        }
        let load = |id: &str| -> Result<(String, Vec<String>)> {
            let object = self.read_verified(id)?;
            if object.kind != "commit" {
                return Err(invalid("stash role is not a commit"));
            }
            let (tree, parents, _, _) = super::decode_commit(&object.data)?;
            let root = self.read_verified(&tree)?;
            if root.kind != "tree" {
                return Err(invalid("stash role tree type"));
            }
            Ok((tree, parents))
        };
        let (tree, parents) = load(oid)?;
        if !(2..=3).contains(&parents.len()) {
            return Err(invalid("expected 2 or 3 stash parents"));
        }
        let mut roles = vec![("worktree", oid.to_owned(), tree)];
        for (i, parent) in parents.iter().enumerate() {
            let (tree, ancestry) = load(parent)?;
            if (i == 1 && ancestry.as_slice() != &parents[..1]) || (i == 2 && !ancestry.is_empty())
            {
                return Err(invalid("invalid stash parent topology"));
            }
            roles.push((["base", "index", "untracked"][i], parent.clone(), tree));
        }
        Ok(roles)
    }

    fn fixed_reflog(&self, limit: usize, stash: bool) -> Result<Option<Vec<(String, String)>>> {
        if !(1..=256).contains(&limit) {
            return Err(invalid("limit must be 1..256"));
        }
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let root = open(&self.git_dir, flags | OFlags::DIRECTORY, Mode::empty())
            .map_err(std::io::Error::from)?;
        let file = (|| {
            let logs = openat(root, "logs", flags | OFlags::DIRECTORY, Mode::empty())?;
            if stash {
                let refs = openat(logs, "refs", flags | OFlags::DIRECTORY, Mode::empty())?;
                openat(refs, "stash", flags, Mode::empty())
            } else {
                openat(logs, "HEAD", flags, Mode::empty())
            }
        })();
        let f = match file {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(e) => return Err(std::io::Error::from(e)),
        };
        if !f.metadata()?.is_file() {
            return Err(invalid("expected regular reflog"));
        }
        let mut b = Vec::new();
        f.take(1048577).read_to_end(&mut b)?;
        if b.len() > 1048576 || (!b.is_empty() && !b.ends_with(b"\n")) {
            return Err(invalid("oversized or incomplete reflog"));
        }
        let mut out = Vec::new();
        for l in b.split_inclusive(|c| *c == b'\n').rev() {
            let oid = |s: &[u8]| {
                s.iter()
                    .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(v))
            };
            if l.len() < 85
                || l.len() > 16384
                || l[40] != b' '
                || l[81] != b' '
                || !oid(&l[..40])
                || !oid(&l[41..81])
                || !valid_ident(
                    l[82..l.len() - 1]
                        .split(|b| *b == b'\t')
                        .next()
                        .unwrap_or_default(),
                )
                || l.contains(&0)
            {
                return Err(invalid("invalid reflog record"));
            }
            if out.len() < limit {
                out.push((
                    String::from_utf8_lossy(&l[..40]).into_owned(),
                    String::from_utf8_lossy(&l[41..81]).into_owned(),
                ));
            }
        }
        Ok(Some(out))
    }
}

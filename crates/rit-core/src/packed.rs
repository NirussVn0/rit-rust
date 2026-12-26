//! Bounded, operation-scoped SHA-1 pack snapshots. No subprocesses, mmap, alternates,
//! replace objects, thin packs, or multi-pack-index discovery.
use crate::{invalid, oid_bytes, GitObject, Result, MAX_OBJECT};
use gix_pack::{cache, data, index};
use rustix::fs::{self as rx, AtFlags, Dir, Mode, OFlags};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
    os::fd::{AsFd, OwnedFd},
    path::{Component, Path, PathBuf},
};

const MAX_PACK_BYTES: usize = 256 * 1024 * 1024;
const MAX_PACKS: usize = 64;
const MAX_PACK_OBJECTS: u32 = 1_000_000;
const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Immutable owned pack snapshots; use one per bounded operation, not a global cache.
/// A new operation opens a fresh reader if another process may have repacked the repository.
pub(crate) struct PackedReader {
    pairs: Vec<Pair>,
}
impl std::fmt::Debug for PackedReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackedReader")
            .field("pairs", &self.pairs.len())
            .finish()
    }
}
struct Pair {
    pack: data::File<Vec<u8>>,
    index: index::File<Vec<u8>>,
}
fn external_error(e: impl std::fmt::Display) -> io::Error {
    invalid(format!("invalid packed object: {e}"))
}
fn open_dir(path: &Path) -> Result<OwnedFd> {
    let mut fd = rx::open(
        if path.is_absolute() {
            Path::new("/")
        } else {
            Path::new(".")
        },
        DIR_FLAGS,
        Mode::empty(),
    )?;
    for part in path.components() {
        match part {
            Component::RootDir | Component::CurDir => (),
            Component::Normal(name) => fd = rx::openat(&fd, name, DIR_FLAGS, Mode::empty())?,
            _ => return Err(invalid("unsupported object directory path")),
        }
    }
    Ok(fd)
}
fn reject_alternates(objects: &OwnedFd) -> Result<()> {
    let info = match rx::openat(objects, "info", DIR_FLAGS, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) if e == rustix::io::Errno::NOENT => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for name in ["alternates", "http-alternates"] {
        match rx::statat(&info, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => return Err(invalid("alternate object stores unsupported")),
            Err(e) if e == rustix::io::Errno::NOENT => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn read_file(dir: impl AsFd, name: &str, limit: usize) -> Result<Vec<u8>> {
    let fd = rx::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let stat = rx::fstat(&fd)?;
    if rx::FileType::from_raw_mode(stat.st_mode) != rx::FileType::RegularFile
        || stat.st_size < 0
        || stat.st_size as u64 > limit as u64
    {
        return Err(invalid("unsupported pack file type or size"));
    }
    let mut bytes = Vec::new();
    (&File::from(fd))
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit || bytes.len() as u64 != stat.st_size as u64 {
        return Err(invalid("pack file changed or exceeds size limit"));
    }
    Ok(bytes)
}
fn checksum(input: &[u8]) -> Result<[u8; 20]> {
    if input.len() < 20 {
        return Err(invalid("truncated pack checksum"));
    }
    let at = input.len() - 20;
    let computed: [u8; 20] = Sha1::digest(&input[..at]).into();
    if computed.as_slice() != &input[at..] {
        return Err(invalid("pack/index checksum mismatch"));
    }
    Ok(computed)
}
impl PackedReader {
    pub(crate) fn open(objects_dir: &Path) -> Result<Self> {
        let objects = open_dir(objects_dir)?;
        reject_alternates(&objects)?;
        let packdir = match rx::openat(&objects, "pack", DIR_FLAGS, Mode::empty()) {
            Ok(fd) => fd,
            Err(e) if e == rustix::io::Errno::NOENT => return Ok(Self { pairs: vec![] }),
            Err(e) => return Err(e.into()),
        };
        let mut names = BTreeMap::<String, u8>::new();
        let mut directory = Dir::read_from(&packdir)?;
        while let Some(entry) = directory.read() {
            let entry = entry?;
            let name = entry
                .file_name()
                .to_str()
                .map_err(|_| invalid("invalid pack filename"))?;
            if name == "." || name == ".." {
                continue;
            }
            let stat = rx::statat(&packdir, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if rx::FileType::from_raw_mode(stat.st_mode) != rx::FileType::RegularFile {
                return Err(invalid("nonregular pack directory entry"));
            }
            let (stem, ext) = name
                .rsplit_once('.')
                .ok_or_else(|| invalid("unsupported pack directory entry"))?;
            let id = stem
                .strip_prefix("pack-")
                .ok_or_else(|| invalid("unsupported pack directory entry"))?;
            oid_bytes(id)?;
            let flag = match ext {
                "pack" => 1,
                "idx" => 2,
                // Auxiliary files not read, and only accepted if they belong to a known pair.
                "rev" | "bitmap" | "keep" => 4,
                _ => return Err(invalid("unsupported pack directory entry")),
            };
            *names.entry(id.into()).or_default() |= flag;
            if names.len() > MAX_PACKS {
                return Err(invalid("too many packs"));
            }
        }
        let mut remaining = MAX_PACK_BYTES;
        let mut pairs = Vec::new();
        for (name, flags) in names {
            if flags & 3 != 3 {
                return Err(invalid("unmatched pack/index"));
            }
            let packname = format!("pack-{name}.pack");
            let idxname = format!("pack-{name}.idx");
            let packbytes = read_file(&packdir, &packname, remaining)?;
            remaining -= packbytes.len();
            let idxbytes = read_file(&packdir, &idxname, remaining)?;
            remaining -= idxbytes.len();
            let pack_hash = checksum(&packbytes)?;
            checksum(&idxbytes)?;
            if pack_hash.as_slice() != oid_bytes(&name)?
                || idxbytes.len() < 40
                || pack_hash.as_slice() != &idxbytes[idxbytes.len() - 40..idxbytes.len() - 20]
            {
                return Err(invalid("pack/index pair identity mismatch"));
            }
            // Bound and explicitly reject v1, >2GB offsets and malformed offset tables
            // before any access to Gitoxide's index offset helpers.
            if idxbytes.len() < 8 + 1024 + 40 || &idxbytes[..8] != b"\xfftOc\0\0\0\x02" {
                return Err(invalid("only pack index v2 supported"));
            }
            let count = u32::from_be_bytes(idxbytes[1028..1032].try_into().unwrap());
            if count > MAX_PACK_OBJECTS || idxbytes.len() != 1032 + count as usize * 28 + 40 {
                return Err(invalid("unsupported pack index count or large offsets"));
            }
            let offsets = 1032 + count as usize * 24;
            let pack_end = packbytes
                .len()
                .checked_sub(20)
                .ok_or_else(|| invalid("truncated pack"))?;
            let mut seen = BTreeSet::new();
            for raw in idxbytes[offsets..offsets + count as usize * 4]
                .as_chunks::<4>()
                .0
            {
                let offset = u32::from_be_bytes(*raw) as usize;
                if offset < 12 || offset >= pack_end || !seen.insert(offset) {
                    return Err(invalid("invalid or duplicate pack entry offset"));
                }
            }
            let hash = gix_hash::Kind::Sha1;
            let index = index::File::from_data(idxbytes, PathBuf::from(idxname), hash)
                .map_err(external_error)?;
            let pack = data::File::from_data(packbytes, PathBuf::from(packname), hash)
                .map_err(external_error)?
                .with_alloc_limit_bytes(Some(MAX_OBJECT));
            if pack.num_objects() != count || index.num_objects() != count {
                return Err(invalid("pack object count differs from index"));
            }
            for i in 0..count {
                let id = index.oid_at_index(i);
                if (i > 0 && index.oid_at_index(i - 1) >= id) || index.lookup(id) != Some(i) {
                    return Err(invalid("invalid pack index order/fanout"));
                }
            }
            pairs.push(Pair { pack, index });
        }
        Ok(Self { pairs })
    }
    pub(crate) fn read(&self, oid: &str) -> Result<GitObject> {
        oid_bytes(oid)?;
        let id = gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(external_error)?;
        for Pair { pack, index } in &self.pairs {
            let Some(position) = index.lookup(id) else {
                continue;
            };
            let mut data = Vec::new();
            let result = pack
                .decode_entry(
                    pack.entry(index.pack_offset_at_index(position))
                        .map_err(external_error)?,
                    &mut data,
                    &mut gix_zlib::Inflate::default(),
                    &|base, _| {
                        index
                            .lookup(base)
                            .map(|n| {
                                pack.entry(index.pack_offset_at_index(n))
                                    .map(data::decode::entry::ResolvedBase::InPack)
                            })
                            .transpose()
                    },
                    &mut cache::Never,
                )
                .map_err(external_error)?;
            let kind = result.kind.to_string();
            if data.len() > MAX_OBJECT {
                return Err(invalid("packed object exceeds limit"));
            }
            let mut hash = Sha1::new();
            hash.update(format!("{kind} {}\0", data.len()).as_bytes());
            hash.update(&data);
            if format!("{:x}", hash.finalize()) != oid {
                return Err(invalid("packed object hash mismatch"));
            }
            return Ok(GitObject { kind, data });
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "packed object not found",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
        let o = Command::new("git")
            .current_dir(repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Probe")
            .env("GIT_AUTHOR_EMAIL", "probe@example.invalid")
            .env("GIT_COMMITTER_NAME", "Probe")
            .env("GIT_COMMITTER_EMAIL", "probe@example.invalid")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        o.stdout
    }
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        let mut data = (0..5000)
            .map(|i| format!("{i:05} common payload for delta chains\n"))
            .collect::<String>()
            .into_bytes();
        for i in 0..40 {
            let offset = i * 401;
            let changed = format!("revision {i:02} changed text");
            data[offset..offset + changed.len()].copy_from_slice(changed.as_bytes());
            fs::write(p.join("data"), &data).unwrap();
            git(p, &["add", "data"]);
            git(p, &["commit", "-qm", "change"]);
        }
        git(
            p,
            &[
                "repack",
                "-a",
                "-d",
                "--no-write-bitmap-index",
                "--window=30",
                "--depth=50",
            ],
        );
        git(p, &["prune-packed"]);
        dir
    }
    #[test]
    fn packed_delta_objects_match_git() {
        let dir = fixture();
        let p = dir.path();
        let objects = p.join(".git/objects");
        let idx = fs::read_dir(objects.join("pack"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|x| x == "idx"))
            .unwrap();
        let stats =
            String::from_utf8(git(p, &["verify-pack", "-v", idx.to_str().unwrap()])).unwrap();
        assert!(
            stats.lines().any(|line| {
                let fields = line.split_whitespace().collect::<Vec<_>>();
                fields.len() == 7 && fields[5].parse::<u32>().is_ok_and(|n| n > 1)
            }),
            "fixture must exercise multilevel deltas"
        );
        let reader = PackedReader::open(&objects).unwrap();
        let refs = String::from_utf8(git(p, &["rev-list", "--objects", "--all"])).unwrap();
        let mut count = 0;
        for line in refs.lines() {
            let oid = line.split_whitespace().next().unwrap();
            let got = reader.read(oid).unwrap();
            let kind = String::from_utf8(git(p, &["cat-file", "-t", oid])).unwrap();
            assert_eq!(got.kind, kind.trim());
            assert_eq!(got.data, git(p, &["cat-file", kind.trim(), oid]));
            count += 1;
        }
        assert_eq!(count, 120);
        assert_eq!(
            reader.read(&"0".repeat(40)).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
    #[test]
    fn packed_reader_refuses_corruption_and_symlinks() {
        let dir = fixture();
        let p = dir.path();
        let objects = p.join(".git/objects");
        let pack = fs::read_dir(objects.join("pack"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|x| x == "pack"))
            .unwrap();
        let raw = fs::read(&pack).unwrap();
        // Git pack files are read-only. Replace only this disposable fixture.
        fs::remove_file(&pack).unwrap();
        fs::write(&pack, &raw[..raw.len() / 2]).unwrap();
        assert!(PackedReader::open(&objects).is_err());
        fs::write(&pack, &raw).unwrap();
        let idx = pack.with_extension("idx");
        let mut data = fs::read(&idx).unwrap();
        fs::remove_file(&idx).unwrap();
        let trailer = data.len() - 40;
        data[trailer] ^= 1;
        let index_hash: [u8; 20] = Sha1::digest(&data[..trailer + 20]).into();
        data[trailer + 20..].copy_from_slice(&index_hash);
        fs::write(&idx, &data).unwrap();
        assert!(
            PackedReader::open(&objects).is_err(),
            "valid index hash but wrong pack identity"
        );
        fs::remove_file(&idx).unwrap();
        std::os::unix::fs::symlink(&pack, &idx).unwrap();
        assert!(PackedReader::open(&objects).is_err());
    }
    #[test]
    fn packed_reader_refuses_alternates_and_midx() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("pack")).unwrap();
        fs::create_dir(dir.path().join("info")).unwrap();
        fs::write(dir.path().join("info/alternates"), "/untrusted/path").unwrap();
        assert!(PackedReader::open(dir.path()).is_err());
        fs::remove_file(dir.path().join("info/alternates")).unwrap();
        fs::write(dir.path().join("pack/multi-pack-index"), b"none").unwrap();
        assert!(PackedReader::open(dir.path()).is_err());
    }
}

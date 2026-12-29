//! Native, deliberately bounded SHA-1 Git repository implementation.
mod branch_preview;
pub use branch_preview::{MergePreview, MergePreviewChange, MergeRelation};
mod browse;
pub use browse::{BrowseRef, BrowseTreeEntry, HistoricalBlob};
mod diff_snapshot;
pub use diff_snapshot::{
    DiffChangeId, DiffContent, DiffHunk, DiffLine, DiffLineKind, DiffSnapshot, DiffUnsupported,
    DiffVersion, HunkSet,
};
mod export_new;
pub use export_new::export_new;
mod file_mode;
use file_mode::FileModePolicy;
mod ignore_rules;
mod index_transactions;
mod packed;
mod packed_refs;
mod preview;
mod reflog;
mod switch_preview;
mod tracking_refs;
mod worktrees;
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
pub use switch_preview::SwitchPreview;
pub type Result<T> = io::Result<T>;
fn invalid(s: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.into())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn oid_bytes(s: &str) -> Result<Vec<u8>> {
    if s.len() != 40
        || !s
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(invalid("invalid SHA-1"));
    }
    (0..40)
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| invalid("invalid SHA-1")))
        .collect()
}
fn digest(input: &[u8]) -> String {
    hex(&Sha1::digest(input))
}
fn read_small(path: &Path, limit: usize) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("not a regular file"));
    }
    let file = File::open(path)?;
    let mut out = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut out)?;
    if out.len() > limit {
        return Err(invalid("file exceeds supported limit"));
    }
    Ok(out)
}
const MAX_OBJECT: usize = 64 * 1024 * 1024;
#[derive(Debug, Clone)]
pub struct GitObject {
    pub kind: String,
    pub data: Vec<u8>,
}
#[derive(Debug, Clone)]
pub struct Repository {
    pub git_dir: PathBuf,
    pub work_dir: Option<PathBuf>,
    packed: std::sync::Arc<packed::PackedReader>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    pub path: String,
    pub staged: char,
    pub unstaged: char,
}
#[derive(Debug, Clone)]
pub struct CommitEntry {
    pub oid: String,
    pub message: String,
    pub author: String,
    pub parents: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    oid: String,
    mode: u32,
}
fn safe_path(s: &str) -> Result<()> {
    if s.is_empty()
        || s.contains('\\')
        || s.chars().any(char::is_control)
        || s.split('/').any(|c| {
            c.is_empty()
                || c == "."
                || c == ".."
                || c.eq_ignore_ascii_case(".git")
                || c.contains(':')
                || c.ends_with('.')
                || c.ends_with(' ')
        })
        || !Path::new(s)
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
    {
        return Err(invalid("unsafe or unsupported path"));
    }
    Ok(())
}
fn no_symlink(path: &Path) -> Result<()> {
    for p in path.ancestors() {
        match fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_symlink() => return Err(invalid("symlinks are unsupported")),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()
}
struct Lock {
    path: PathBuf,
    file: File,
    active: bool,
}
impl Lock {
    fn new(path: &Path) -> Result<Self> {
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        let path = PathBuf::from(name);
        no_symlink(&path)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            path,
            file,
            active: true,
        })
    }
    fn publish(mut self, dest: &Path, data: &[u8]) -> Result<()> {
        self.file.write_all(data)?;
        self.file.sync_all()?;
        fs::rename(&self.path, dest)?;
        self.active = false;
        sync_dir(dest.parent().ok_or_else(|| invalid("missing parent"))?)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}
impl Repository {
    pub fn init(path: impl AsRef<Path>, bare: bool) -> Result<Self> {
        Self::init_with_branch(path, bare, "refs/heads/main")
    }

    /// Initialize a repository with an explicit full `refs/heads/...` name.
    /// Invalid or unsupported branch names are rejected before touching the path.
    pub fn init_with_branch(path: impl AsRef<Path>, bare: bool, head_ref: &str) -> Result<Self> {
        check_ref(head_ref)?;
        let short_name = head_ref.strip_prefix("refs/heads/").expect("validated");
        if short_name == "HEAD"
            || short_name.starts_with('-')
            || head_ref.len() > 4000
            || short_name.split('/').any(|part| part.len() > 255)
        {
            return Err(invalid("invalid or unsupported initial branch name"));
        }
        let path = path.as_ref();
        no_symlink(path)?;
        if !path.exists() {
            fs::create_dir_all(path)?
        }
        let gd = if bare {
            path.to_path_buf()
        } else {
            path.join(".git")
        };
        no_symlink(&gd)?;
        if gd.exists() && fs::read_dir(&gd)?.next().is_some() {
            return Err(invalid("repository not empty"));
        }
        fs::create_dir_all(gd.join("objects/info"))?;
        fs::create_dir_all(gd.join("objects/pack"))?;
        fs::create_dir_all(gd.join("refs/heads"))?;
        fs::create_dir_all(gd.join("refs/tags"))?;
        fs::create_dir_all(gd.join("info"))?;
        fs::write(gd.join("HEAD"), format!("ref: {head_ref}\n"))?;
        fs::write(gd.join("config"),format!("[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = {bare}\n\tlogallrefupdates = false\n"))?;
        Self::open(path)
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        no_symlink(path)?;
        let path = fs::canonicalize(path)?;
        let (gd, wd) = if path.join(".git").is_dir() {
            (path.join(".git"), Some(path))
        } else if path.join("HEAD").is_file() && path.join("objects").is_dir() {
            (path, None)
        } else {
            return Err(invalid("repository not found or unsupported .git file"));
        };
        no_symlink(&gd)?;
        let packed = std::sync::Arc::new(packed::PackedReader::open(&gd.join("objects"))?);
        let repo = Self {
            git_dir: gd,
            work_dir: wd,
            packed,
        };
        repo.validate_layout()?;
        Ok(repo)
    }
    fn validate_layout(&self) -> Result<()> {
        self.validate_layout_inner(true).map(|_| ())
    }
    // Index transactions read the index exactly once under the index lock.
    fn validate_layout_inner(&self, validate_index: bool) -> Result<FileModePolicy> {
        for p in [
            "commondir",
            "refs/replace",
            "shallow",
            "objects/info/alternates",
            "objects/info/http-alternates",
            "info/sparse-checkout",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-merge",
            "rebase-apply",
        ] {
            let p = self.git_dir.join(p);
            if fs::symlink_metadata(p).is_ok() {
                return Err(invalid("unsupported repository feature"));
            }
        }
        for p in ["objects", "refs", "refs/heads", "HEAD", "config"] {
            no_symlink(&self.git_dir.join(p))?;
        }
        if packed_refs::read_packed_refs(&self.git_dir)?
            .keys()
            .any(|r| r.starts_with("refs/replace/"))
        {
            return Err(invalid("replacement objects unsupported"));
        }
        let pack = self.git_dir.join("objects/pack");
        no_symlink(&pack)?;
        let mode_policy = self.local_file_mode_policy()?;
        let hooks = self.git_dir.join("hooks");
        no_symlink(&hooks)?;
        if hooks.is_dir() {
            for h in fs::read_dir(hooks)? {
                let h = h?;
                if !h.file_name().to_string_lossy().ends_with(".sample") {
                    return Err(invalid("custom hooks unsupported"));
                }
            }
        }
        if validate_index && self.work_dir.is_some() {
            self.read_index()?;
        }
        self.head_ref()?;
        Ok(mode_policy)
    }
    fn local_file_mode_policy(&self) -> Result<FileModePolicy> {
        no_symlink(&self.git_dir.join("config"))?;
        let cfg = String::from_utf8(read_small(&self.git_dir.join("config"), 1 << 20)?)
            .map_err(|_| invalid("config encoding"))?;
        let cfg = cfg.strip_prefix('\u{feff}').unwrap_or(&cfg);
        let lc = cfg.to_lowercase();
        for line in lc.lines().map(str::trim) {
            if line.starts_with("[extensions")
                || line.starts_with("[filter")
                || line.starts_with("[include")
                || line.starts_with("[merge")
                || line.starts_with("hookspath")
                || line.starts_with("worktree")
                || line.starts_with("sparsecheckout")
                || line.starts_with("autocrlf")
                || line.starts_with("ignorecase")
                || line.starts_with("precomposeunicode")
                || line.starts_with("symlinks")
            {
                return Err(invalid("unsupported Git configuration"));
            }
            if line.starts_with("repositoryformatversion")
                && line.split_once('=').map(|(_, v)| v.trim()) != Some("0")
            {
                return Err(invalid("unsupported repository format"));
            }
        }
        FileModePolicy::from_config(cfg)
    }
    /// Conservative local-receive profile: plain core-only config, one explicit
    /// bare=true declaration, and no registered linked worktrees.
    pub fn confirm_bare_receive_target(&self) -> Result<()> {
        self.confirm_bare_target(false)
    }

    /// Default local push additionally accepts the single inert origin URL
    /// written by stock Git's ordinary bare clone. No remote is contacted.
    pub fn confirm_default_bare_receive_target(&self) -> Result<()> {
        self.confirm_bare_target(true)
    }

    fn confirm_bare_target(&self, allow_stock_origin: bool) -> Result<()> {
        if self.work_dir.is_some() || self.git_dir.file_name().is_some_and(|n| n == ".git") {
            return Err(invalid("expected a bare repository"));
        }
        match fs::symlink_metadata(self.git_dir.join("worktrees")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(invalid("worktree registry unsupported")),
        }
        let cfg = String::from_utf8(read_small(&self.git_dir.join("config"), 1 << 20)?)
            .map_err(|_| invalid("config encoding"))?;
        let mut core = false;
        let mut bare = false;
        let mut origin = false;
        let mut origin_url = false;
        for line in cfg.lines().map(str::trim) {
            if line.ends_with('\\') {
                return Err(invalid("bare config continuation unsupported"));
            }
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.eq_ignore_ascii_case("[core]") && !core && !origin {
                core = true;
                continue;
            }
            if allow_stock_origin && core && !origin && line == "[remote \"origin\"]" {
                origin = true;
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| invalid("unsupported bare config"))?;
            if origin {
                // The URL is inert here, but disallow continuation or quoting
                // that could change the interpretation of subsequent lines.
                if !origin_url
                    && key.trim().eq_ignore_ascii_case("url")
                    && !value.trim().is_empty()
                    && !value
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '\\' | '"'))
                {
                    origin_url = true;
                    continue;
                }
                return Err(invalid("unsupported bare clone origin config"));
            }
            match (
                core,
                key.trim().to_ascii_lowercase().as_str(),
                value.trim().to_ascii_lowercase().as_str(),
            ) {
                (true, "bare", "true") if !bare => bare = true,
                (true, "repositoryformatversion", "0")
                | (true, "filemode" | "logallrefupdates", "true" | "false") => (),
                _ => return Err(invalid("unsupported bare config")),
            }
        }
        if !bare || (origin && !origin_url) {
            return Err(invalid("bare=true and complete origin config required"));
        }
        Ok(())
    }
    pub fn read_verified(&self, oid: &str) -> Result<GitObject> {
        oid_bytes(oid)?;
        let p = self.git_dir.join("objects").join(&oid[..2]).join(&oid[2..]);
        no_symlink(&p)?;
        let compressed = match read_small(&p, MAX_OBJECT + 1024 * 1024) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return self.packed.read(oid),
            Err(e) => return Err(e),
        };
        let mut decoder = ZlibDecoder::new(compressed.as_slice());
        let mut buf = Vec::new();
        (&mut decoder)
            .take((MAX_OBJECT + 128) as u64)
            .read_to_end(&mut buf)?;
        if buf.len() >= MAX_OBJECT + 128
            || decoder.total_in() != compressed.len() as u64
            || digest(&buf) != oid
        {
            return Err(invalid("object integrity mismatch"));
        }
        let n = buf
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| invalid("invalid object header"))?;
        let hdr = std::str::from_utf8(&buf[..n]).map_err(|_| invalid("invalid object header"))?;
        let (kind, size) = hdr
            .split_once(' ')
            .ok_or_else(|| invalid("invalid object header"))?;
        if !matches!(kind, "blob" | "tree" | "commit" | "tag")
            || size.parse::<usize>().ok() != Some(buf.len() - n - 1)
            || size != (buf.len() - n - 1).to_string()
        {
            return Err(invalid("object header mismatch"));
        }
        Ok(GitObject {
            kind: kind.into(),
            data: buf[n + 1..].to_vec(),
        })
    }
    pub fn insert(&self, kind: &str, data: &[u8]) -> Result<String> {
        if !matches!(kind, "blob" | "tree" | "commit" | "tag") || data.len() > MAX_OBJECT {
            return Err(invalid("unsupported object"));
        }
        let mut bytes = format!("{kind} {}\0", data.len()).into_bytes();
        bytes.extend(data);
        let oid = digest(&bytes);
        let dir = self.git_dir.join("objects").join(&oid[..2]);
        no_symlink(&dir)?;
        fs::create_dir_all(&dir)?;
        sync_dir(dir.parent().unwrap())?;
        let dest = dir.join(&oid[2..]);
        if dest.exists() {
            self.read_verified(&oid)?;
            return Ok(oid);
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        let mut enc = ZlibEncoder::new(tmp.as_file_mut(), Compression::default());
        enc.write_all(&bytes)?;
        enc.finish()?.sync_all()?;
        match tmp.persist_noclobber(&dest) {
            Ok(_) => sync_dir(&dir)?,
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                self.read_verified(&oid)?;
            }
            Err(e) => return Err(e.error),
        }
        Ok(oid)
    }
    pub fn head_ref(&self) -> Result<String> {
        let p = self.git_dir.join("HEAD");
        no_symlink(&p)?;
        let s = String::from_utf8(read_small(&p, 4096)?).map_err(|_| invalid("invalid HEAD"))?;
        let name = s
            .trim_end()
            .strip_prefix("ref: ")
            .ok_or_else(|| invalid("detached HEAD unsupported"))?;
        check_ref(name)?;
        Ok(name.into())
    }
    pub fn head_tip(&self) -> Result<Option<String>> {
        self.read_ref(&self.head_ref()?)
    }
    pub fn read_ref(&self, name: &str) -> Result<Option<String>> {
        check_ref(name)?;
        self.read_named_commit_ref(name)
    }
    pub fn cas_ref(&self, name: &str, expected: Option<&str>, new: &str) -> Result<()> {
        check_ref(name)?;
        self.cas_named_commit_ref(name, expected, new, false)
    }
    pub fn reachable(&self, tip: &str) -> Result<Vec<String>> {
        self.reachable_bounded(tip, 1_000_000, usize::MAX)
    }

    /// Verify typed object closure while limiting distinct objects and the
    /// cumulative decoded payload bytes. Each object remains subject to the
    /// per-object reader limit; the cumulative cap is checked before parsing
    /// or accumulating its edges.
    pub fn reachable_bounded(
        &self,
        tip: &str,
        max_objects: usize,
        max_decoded_bytes: usize,
    ) -> Result<Vec<String>> {
        let mut todo = vec![(tip.to_string(), "commit")];
        let mut seen = BTreeMap::new();
        let mut total_bytes = 0usize;
        while let Some((oid, expected)) = todo.pop() {
            if let Some(previous) = seen.get(&oid) {
                if *previous != expected {
                    return Err(invalid("conflicting object edge types"));
                }
                continue;
            }
            if seen.len() >= max_objects {
                return Err(invalid("object closure count exceeds limit"));
            }
            let o = self.read_verified(&oid)?;
            total_bytes = total_bytes
                .checked_add(o.data.len())
                .filter(|&size| size <= max_decoded_bytes)
                .ok_or_else(|| invalid("object closure decoded bytes exceed limit"))?;
            if o.kind != expected {
                return Err(invalid("wrong object kind in closure"));
            }
            seen.insert(oid, expected);
            match expected {
                "blob" => {}
                "tree" => {
                    for (_, e) in decode_tree(&o.data)? {
                        todo.push((e.oid, if e.mode == 0o40000 { "tree" } else { "blob" }));
                    }
                }
                "commit" => {
                    let (tree, parents, _, _) = decode_commit(&o.data)?;
                    todo.push((tree, "tree"));
                    todo.extend(parents.into_iter().map(|p| (p, "commit")));
                }
                _ => return Err(invalid("unsupported reachable object")),
            }
        }
        Ok(seen.into_keys().collect())
    }
    pub fn is_ancestor(&self, ancestor: &str, tip: &str) -> Result<bool> {
        oid_bytes(ancestor)?;
        let mut todo = vec![tip.to_owned()];
        let mut seen = BTreeSet::new();
        while let Some(oid) = todo.pop() {
            if !seen.insert(oid.clone()) {
                continue;
            }
            if oid == ancestor {
                return Ok(true);
            }
            let o = self.read_verified(&oid)?;
            if o.kind != "commit" {
                return Err(invalid("noncommit ancestry"));
            }
            let (_, parents, _, _) = decode_commit(&o.data)?;
            todo.extend(parents);
        }
        Ok(false)
    }
    fn read_index_file(&self) -> Result<Option<Vec<u8>>> {
        let p = self.git_dir.join("index");
        no_symlink(&p)?;
        match read_small(&p, MAX_OBJECT) {
            Ok(d) => Ok(Some(d)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Fingerprint the exact bounded index bytes, including stat/cache data.
    /// None means absent; this is a stale-selection token, not authentication.
    pub fn index_fingerprint(&self) -> Result<Option<String>> {
        Ok(self.read_index_file()?.as_deref().map(digest))
    }

    fn read_index(&self) -> Result<BTreeMap<String, Entry>> {
        match self.read_index_file()? {
            Some(data) => Self::parse_index(&data),
            None => Ok(BTreeMap::new()),
        }
    }

    fn read_index_snapshot(&self) -> Result<(BTreeMap<String, Entry>, Option<String>)> {
        let Some(data) = self.read_index_file()? else {
            return Ok((BTreeMap::new(), None));
        };
        let fingerprint = digest(&data);
        Ok((Self::parse_index(&data)?, Some(fingerprint)))
    }

    fn parse_index(data: &[u8]) -> Result<BTreeMap<String, Entry>> {
        if data.len() < 32
            || &data[..4] != b"DIRC"
            || u32::from_be_bytes(data[4..8].try_into().unwrap()) != 2
            || Sha1::digest(&data[..data.len() - 20]).as_slice() != &data[data.len() - 20..]
        {
            return Err(invalid("invalid or unsupported index"));
        }
        let count = u32::from_be_bytes(data[8..12].try_into().unwrap()) as usize;
        let end = data.len() - 20;
        let mut pos = 12;
        let mut entries = BTreeMap::new();
        let mut last = String::new();
        for _ in 0..count {
            let start = pos;
            if pos + 62 >= end {
                return Err(invalid("truncated index"));
            }
            let mode = u32::from_be_bytes(data[pos + 24..pos + 28].try_into().unwrap());
            if !matches!(mode, 0o100644 | 0o100755) {
                return Err(invalid("unsupported index mode"));
            }
            let oid = hex(&data[pos + 40..pos + 60]);
            let flags = u16::from_be_bytes(data[pos + 60..pos + 62].try_into().unwrap());
            if flags & 0xf000 != 0 {
                return Err(invalid("unmerged or unsupported index flags"));
            }
            pos += 62;
            let len = data[pos..end]
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| invalid("invalid index path"))?;
            let name = std::str::from_utf8(&data[pos..pos + len])
                .map_err(|_| invalid("unsupported path encoding"))?
                .to_owned();
            if flags as usize != len.min(4095) {
                return Err(invalid("index name length mismatch"));
            }
            safe_path(&name)?;
            if name <= last {
                return Err(invalid("unsorted index"));
            }
            last = name.clone();
            entries.insert(name, Entry { mode, oid });
            pos += len + 1;
            let padded = start + (pos - start).div_ceil(8) * 8;
            if padded > end || data[pos..padded].iter().any(|&b| b != 0) {
                return Err(invalid("invalid index padding"));
            }
            pos = padded;
        }
        while pos < end {
            if end - pos < 8 {
                return Err(invalid("invalid index extension"));
            }
            let n = u32::from_be_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if &data[pos..pos + 4] != b"TREE" || n > end - pos - 8 {
                return Err(invalid("unsupported index extension"));
            }
            pos += 8 + n;
        }
        Ok(entries)
    }
    fn write_index_locked(&self, lock: Lock, entries: &BTreeMap<String, Entry>) -> Result<()> {
        let mut out = b"DIRC".to_vec();
        out.extend(2u32.to_be_bytes());
        out.extend((entries.len() as u32).to_be_bytes());
        for (name, e) in entries {
            let start = out.len();
            out.extend([0u8; 24]);
            out.extend(e.mode.to_be_bytes());
            out.extend([0u8; 12]);
            out.extend(oid_bytes(&e.oid)?);
            out.extend((name.len().min(4095) as u16).to_be_bytes());
            out.extend(name.as_bytes());
            out.push(0);
            out.resize(start + (out.len() - start).div_ceil(8) * 8, 0);
        }
        let checksum = Sha1::digest(&out);
        out.extend(checksum);
        lock.publish(&self.git_dir.join("index"), &out)
    }
    fn worktree(&self) -> Result<&Path> {
        self.work_dir
            .as_deref()
            .ok_or_else(|| invalid("operation requires worktree"))
    }
    fn reject_attributes(&self) -> Result<()> {
        if self.git_dir.join("info/attributes").exists() {
            return Err(invalid("attributes unsupported"));
        }
        let wd = self.worktree()?;
        let mut todo = vec![wd.to_path_buf()];
        while let Some(dir) = todo.pop() {
            for item in fs::read_dir(dir)? {
                let item = item?;
                let name = item.file_name();
                if name == ".git" {
                    continue;
                }
                if name == ".gitattributes" || name == ".gitmodules" {
                    return Err(invalid("attributes/submodules unsupported"));
                }
                if item.file_type()?.is_dir() {
                    todo.push(item.path())
                }
            }
        }
        Ok(())
    }
    pub fn commit(&self, message: &str, name: &str, email: &str) -> Result<String> {
        self.validate_layout()?;
        self.worktree()?;
        self.reject_attributes()?;
        if message.trim().is_empty()
            || [name, email].iter().any(|s| {
                s.is_empty() || s.chars().any(|c| c.is_control() || matches!(c, '<' | '>'))
            })
        {
            return Err(invalid("invalid commit identity/message"));
        }
        let _index_lock = Lock::new(&self.git_dir.join("index"))?;
        let index = self.read_index()?;
        let branch = self.head_ref()?;
        let parent = self.read_ref(&branch)?;
        if index == self.entries_at(parent.as_deref())? {
            return Err(invalid("nothing to commit"));
        }
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid("clock"))?
            .as_secs();
        valid_identity(&format!("{name} <{email}> {secs} +0000"))?;
        if message.contains('\0') {
            return Err(invalid("commit message contains NUL"));
        }
        let tree = self.make_tree(&index)?;
        let mut data = format!("tree {tree}\n");
        if let Some(p) = &parent {
            data.push_str(&format!("parent {p}\n"))
        }
        data.push_str(&format!("author {name} <{email}> {secs} +0000\ncommitter {name} <{email}> {secs} +0000\n\n{message}\n"));
        let oid = self.insert("commit", data.as_bytes())?;
        if self.head_ref()? != branch {
            return Err(invalid("HEAD changed during commit"));
        }
        self.cas_ref(&branch, parent.as_deref(), &oid)?;
        Ok(oid)
    }
    fn make_tree(&self, index: &BTreeMap<String, Entry>) -> Result<String> {
        let mut sub: BTreeMap<&str, BTreeMap<String, Entry>> = BTreeMap::new();
        let mut direct = Vec::new();
        for (name, e) in index {
            if let Some((a, b)) = name.split_once('/') {
                sub.entry(a).or_default().insert(b.into(), e.clone());
            } else {
                if self.read_verified(&e.oid)?.kind != "blob" {
                    return Err(invalid("index nonblob"));
                }
                direct.push((name.clone(), e.clone()))
            }
        }
        for (name, entries) in sub {
            if direct.iter().any(|(n, _)| n == name) {
                return Err(invalid("tree path collision"));
            }
            let oid = self.make_tree(&entries)?;
            direct.push((name.into(), Entry { mode: 0o40000, oid }));
        }
        direct.sort_by_key(|(name, e)| {
            if e.mode == 0o40000 {
                format!("{name}/")
            } else {
                name.clone()
            }
        });
        let mut bytes = Vec::new();
        for (name, e) in direct {
            bytes.extend(format!("{:o} {name}\0", e.mode).as_bytes());
            bytes.extend(oid_bytes(&e.oid)?);
        }
        self.insert("tree", &bytes)
    }
    fn head_entries(&self) -> Result<BTreeMap<String, Entry>> {
        self.entries_at(self.head_tip()?.as_deref())
    }
    fn entries_at(&self, tip: Option<&str>) -> Result<BTreeMap<String, Entry>> {
        let mut out = BTreeMap::new();
        if let Some(tip) = tip {
            let o = self.read_verified(tip)?;
            if o.kind != "commit" {
                return Err(invalid("head noncommit"));
            }
            let (tree, _, _, _) = decode_commit(&o.data)?;
            self.flatten_tree(&tree, "", &mut out, 0)?;
        }
        Ok(out)
    }
    fn flatten_tree(
        &self,
        tree: &str,
        prefix: &str,
        out: &mut BTreeMap<String, Entry>,
        depth: usize,
    ) -> Result<()> {
        if depth > 128 {
            return Err(invalid("tree depth limit"));
        }
        let o = self.read_verified(tree)?;
        if o.kind != "tree" {
            return Err(invalid("invalid tree object"));
        }
        for (name, e) in decode_tree(&o.data)? {
            let name = format!("{prefix}{name}");
            safe_path(&name)?;
            if e.mode == 0o40000 {
                self.flatten_tree(&e.oid, &format!("{name}/"), out, depth + 1)?;
            } else {
                if self.read_verified(&e.oid)?.kind != "blob" {
                    return Err(invalid("tree nonblob"));
                }
                if out.insert(name, e).is_some() {
                    return Err(invalid("duplicate path"));
                }
            }
        }
        Ok(())
    }
    /// Checkout only into an empty, newly initialized worktree, never overwrite files.
    pub fn checkout_head(&self) -> Result<()> {
        self.validate_layout()?;
        let wd = self.worktree()?;
        if fs::read_dir(wd)?.any(|x| !matches!(x,Ok(d) if d.file_name()==".git")) {
            return Err(invalid("checkout destination not empty"));
        }
        let entries = self.head_entries()?;
        for name in entries.keys() {
            if name
                .split('/')
                .any(|c| matches!(c, ".gitattributes" | ".gitmodules"))
            {
                return Err(invalid("unsupported checkout attributes/submodules"));
            }
        }
        let lock = Lock::new(&self.git_dir.join("index"))?;
        for (name, e) in &entries {
            let p = wd.join(name);
            no_symlink(&p)?;
            let o = self.read_verified(&e.oid)?;
            fs::create_dir_all(p.parent().unwrap())?;
            let mut f = OpenOptions::new().create_new(true).write(true).open(&p)?;
            f.write_all(&o.data)?;
            set_mode(&f, e.mode)?;
            f.sync_all()?;
        }
        self.write_index_locked(lock, &entries)
    }
    pub fn status(&self) -> Result<Vec<StatusEntry>> {
        self.status_impl(false)
    }
    pub fn tree_status(&self) -> Result<Vec<StatusEntry>> {
        self.status_impl(true)
    }
    fn status_impl(&self, all: bool) -> Result<Vec<StatusEntry>> {
        let mode_policy = self.local_file_mode_policy()?;
        let wd = self.worktree()?;
        let index = self.read_index()?;
        let head = self.head_entries()?;
        let discovered = ignore_rules::unignored_paths(self)?;
        let paths: BTreeSet<_> = index
            .keys()
            .chain(head.keys())
            .chain(discovered.iter())
            .cloned()
            .collect();
        let mut out = Vec::new();
        for name in paths {
            let i = index.get(&name);
            let h = head.get(&name);
            let staged = match (i, h) {
                (Some(_), None) => 'A',
                (None, Some(_)) => 'D',
                (Some(a), Some(b)) if a != b => 'M',
                _ => ' ',
            };
            let p = wd.join(&name);
            // Do not follow symlinks. An untracked link is a name only;
            // a tracked regular file replaced by a link is a type change.
            no_symlink(p.parent().unwrap())?;
            let unstaged = match (fs::symlink_metadata(&p), i) {
                (Ok(m), Some(e)) if m.is_file() => {
                    #[cfg(unix)]
                    let mut file = {
                        use rustix::fs::{open, Mode, OFlags};
                        File::from(open(
                            &p,
                            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                            Mode::empty(),
                        )?)
                    };
                    #[cfg(not(unix))]
                    let mut file = {
                        if !fs::symlink_metadata(&p)?.is_file() {
                            return Err(invalid("not a regular file"));
                        }
                        File::open(&p)?
                    };
                    let opened = file.metadata()?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if m.dev() != opened.dev() || m.ino() != opened.ino() {
                            return Err(invalid("file changed during status"));
                        }
                    }
                    let size = opened.len();
                    if !opened.is_file() || size > MAX_OBJECT as u64 {
                        return Err(invalid("unsupported status file"));
                    }
                    let mut hash = Sha1::new();
                    hash.update(format!("blob {size}\0").as_bytes());
                    let mut remaining = size;
                    let mut buf = [0u8; 16384];
                    while remaining != 0 {
                        let chunk = remaining.min(buf.len() as u64) as usize;
                        file.read_exact(&mut buf[..chunk])?;
                        hash.update(&buf[..chunk]);
                        remaining -= chunk as u64;
                    }
                    if file.read(&mut buf[..1])? != 0 {
                        return Err(invalid("file changed size during status"));
                    }
                    if hex(&hash.finalize()) != e.oid
                        || e.mode != mode_policy.regular(&opened, Some(e.mode))
                    {
                        'M'
                    } else {
                        ' '
                    }
                }
                (Ok(_), Some(_)) => 'T',
                (Ok(_), None) if discovered.contains(&name) => '?',
                (Ok(_), None) => ' ',
                (Err(e), Some(_)) if e.kind() == io::ErrorKind::NotFound => 'D',
                (Err(e), None) if e.kind() == io::ErrorKind::NotFound => ' ',
                (Err(e), _) => return Err(e),
            };
            if all || staged != ' ' || unstaged != ' ' {
                out.push(StatusEntry {
                    path: name,
                    staged,
                    unstaged,
                })
            }
        }
        Ok(out)
    }
    pub fn log(&self) -> Result<Vec<CommitEntry>> {
        let mut out = Vec::new();
        let mut todo: Vec<_> = self.head_tip()?.into_iter().collect();
        let mut seen = BTreeSet::new();
        while let Some(oid) = todo.pop() {
            if !seen.insert(oid.clone()) {
                continue;
            }
            let o = self.read_verified(&oid)?;
            if o.kind != "commit" {
                return Err(invalid("noncommit history"));
            }
            let (_, parents, author, message) = decode_commit(&o.data)?;
            todo.extend(parents.iter().rev().cloned());
            out.push(CommitEntry {
                oid,
                message,
                author,
                parents,
            });
        }
        Ok(out)
    }
}
fn check_ref(name: &str) -> Result<()> {
    let tail = name
        .strip_prefix("refs/heads/")
        .ok_or_else(|| invalid("only branch refs supported"))?;
    safe_path(tail)?;
    if tail.contains("..")
        || tail.contains("@{")
        || tail
            .chars()
            .any(|c| matches!(c, ' ' | '~' | '^' | '?' | '*' | '['))
        || tail
            .split('/')
            .any(|c| c.starts_with('.') || c.ends_with(".lock"))
    {
        return Err(invalid("invalid ref"));
    }
    Ok(())
}
fn decode_tree(bytes: &[u8]) -> Result<Vec<(String, Entry)>> {
    decode_tree_modes(bytes, false)
}
fn decode_tree_modes(bytes: &[u8], metadata_only: bool) -> Result<Vec<(String, Entry)>> {
    let mut i = 0;
    let mut out = Vec::new();
    let mut names = BTreeSet::new();
    let mut last = String::new();
    while i < bytes.len() {
        let n = bytes[i..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| invalid("invalid tree"))?
            + i;
        let hdr = std::str::from_utf8(&bytes[i..n]).map_err(|_| invalid("tree encoding"))?;
        let (mode, name) = hdr.split_once(' ').ok_or_else(|| invalid("tree header"))?;
        let mode = match mode {
            "40000" => 0o40000,
            "100644" => 0o100644,
            "100755" => 0o100755,
            "120000" if metadata_only => 0o120000,
            "160000" if metadata_only => 0o160000,
            _ => return Err(invalid("unsupported tree mode")),
        };
        safe_path(name)?;
        if name.contains('/') || !names.insert(name) || bytes.len() - n - 1 < 20 {
            return Err(invalid("invalid tree entry"));
        }
        let sort_key = if mode == 0o40000 {
            format!("{name}/")
        } else {
            name.to_owned()
        };
        if sort_key <= last {
            return Err(invalid("unsorted tree entries"));
        }
        last = sort_key;
        out.push((
            name.into(),
            Entry {
                mode,
                oid: hex(&bytes[n + 1..n + 21]),
            },
        ));
        i = n + 21;
    }
    Ok(out)
}
fn valid_identity(s: &str) -> Result<()> {
    // Deliberately accept only canonical, single-line UTF-8 identities.
    if s.chars().any(char::is_control) {
        return Err(invalid("invalid identity controls"));
    }
    let (identity, date) = s
        .rsplit_once("> ")
        .ok_or_else(|| invalid("identity missing date"))?;
    let (name, email) = identity
        .split_once(" <")
        .ok_or_else(|| invalid("identity missing email"))?;
    if name.trim().is_empty()
        || name.trim() != name
        || email.is_empty()
        || email.trim() != email
        || name.contains(['<', '>'])
        || email.contains(['<', '>'])
        || email.chars().any(char::is_whitespace)
    {
        return Err(invalid("invalid author/committer identity"));
    }
    let (seconds, offset) = date
        .split_once(' ')
        .ok_or_else(|| invalid("invalid identity date"))?;
    if seconds.is_empty()
        || !seconds.bytes().all(|b| b.is_ascii_digit())
        || seconds.parse::<u64>().is_err()
    {
        return Err(invalid("invalid identity timestamp"));
    }
    let tz = offset.as_bytes();
    if tz.len() != 5
        || !matches!(tz[0], b'+' | b'-')
        || !tz[1..].iter().all(u8::is_ascii_digit)
        || offset[1..3].parse::<u8>().unwrap_or(99) > 23
        || offset[3..5].parse::<u8>().unwrap_or(99) > 59
    {
        return Err(invalid("invalid identity timezone"));
    }
    Ok(())
}
fn decode_commit(bytes: &[u8]) -> Result<(String, Vec<String>, String, String)> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("commit encoding"))?;
    if text.contains('\0') {
        return Err(invalid("commit contains NUL"));
    }
    let (h, m) = text
        .split_once("\n\n")
        .ok_or_else(|| invalid("commit separator"))?;
    let mut lines = h.split('\n').peekable();
    let tree = lines
        .next()
        .and_then(|s| s.strip_prefix("tree "))
        .ok_or_else(|| invalid("missing initial commit tree"))?;
    oid_bytes(tree)?;
    let mut parents = Vec::new();
    let mut seen = BTreeSet::new();
    while let Some(parent) = lines.peek().and_then(|s| s.strip_prefix("parent ")) {
        oid_bytes(parent)?;
        if !seen.insert(parent) {
            return Err(invalid("duplicate commit parent"));
        }
        parents.push(parent.to_owned());
        lines.next();
    }
    let author = lines
        .next()
        .and_then(|s| s.strip_prefix("author "))
        .ok_or_else(|| invalid("missing or misplaced author"))?;
    valid_identity(author)?;
    let committer = lines
        .next()
        .and_then(|s| s.strip_prefix("committer "))
        .ok_or_else(|| invalid("missing or misplaced committer"))?;
    valid_identity(committer)?;
    // Signed, non-UTF8/encoding-declared, mergetag and extension headers are outside this slice.
    if lines.next().is_some() {
        return Err(invalid("unsupported or duplicate commit header"));
    }
    Ok((tree.to_owned(), parents, author.to_owned(), m.to_owned()))
}
#[cfg(unix)]
fn set_mode(f: &File, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    f.set_permissions(fs::Permissions::from_mode(mode & 0o777))
}
#[cfg(not(unix))]
fn set_mode(_: &File, _: u32) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn alternating_git_native_commits_and_index() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        git(wd, &["init", "-q", "-b", "main"]);
        fs::create_dir(wd.join("sub")).unwrap();
        fs::write(wd.join("sub/file"), "initial\n").unwrap();
        git(wd, &["add", "sub/file"]);
        git(
            wd,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=a@b",
                "commit",
                "-qm",
                "first",
            ],
        );
        let repo = Repository::open(wd).unwrap();
        let first = repo.head_tip().unwrap().unwrap();
        fs::write(wd.join("sub/file"), "native\n").unwrap();
        repo.add(Path::new("sub/file")).unwrap();
        let status = repo.status().unwrap();
        assert_eq!(status[0].staged, 'M');
        assert_eq!(status[0].unstaged, ' ');
        assert_eq!(git(wd, &["show", ":sub/file"]), "native\n");
        let second = repo.commit("second", "Test", "a@b").unwrap();
        assert!(repo.is_ancestor(&first, &second).unwrap());
        assert_eq!(git(wd, &["show", "HEAD:sub/file"]), "native\n");
        git(wd, &["fsck", "--strict"]);
        fs::write(wd.join("sub/file"), "git again\n").unwrap();
        git(wd, &["add", "sub/file"]);
        git(
            wd,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=a@b",
                "commit",
                "-qm",
                "third",
            ],
        );
        assert_eq!(repo.log().unwrap().len(), 3);
        assert!(repo.status().unwrap().is_empty());
        assert_eq!(repo.head_entries().unwrap(), repo.read_index().unwrap());
        git(wd, &["fsck", "--strict"]);
    }

    #[test]
    fn corrupt_index_rejected_and_stale_ref_preserved() {
        let d = tempfile::tempdir().unwrap();
        let repo = Repository::init(d.path(), false).unwrap();
        fs::write(d.path().join("f"), "x").unwrap();
        repo.add(Path::new("f")).unwrap();
        let oid = repo.commit("x", "Test", "a@b").unwrap();
        let r = repo.head_ref().unwrap();
        assert!(repo.cas_ref(&r, None, &oid).is_err());
        assert_eq!(repo.head_tip().unwrap(), Some(oid));
        fs::write(repo.git_dir.join("index"), b"bad").unwrap();
        assert!(repo.add(Path::new("f")).is_err());
        assert_eq!(fs::read(repo.git_dir.join("index")).unwrap(), b"bad");
    }
}

#[cfg(test)]
mod malformed_tests {
    use super::*;
    #[test]
    fn invalid_commit_reachable_edges_rejected_before_ref_write() {
        let d = tempfile::tempdir().unwrap();
        let r = Repository::init(d.path(), true).unwrap();
        let blob = r.insert("blob", b"not a tree").unwrap();
        let commit = r
            .insert(
                "commit",
                format!(
                    "tree {blob}\nauthor Test <a@b> 1 +0000\ncommitter Test <a@b> 1 +0000\n\nx"
                )
                .as_bytes(),
            )
            .unwrap();
        assert!(r.reachable(&commit).is_err());
        assert!(r.cas_ref("refs/heads/main", None, &commit).is_err());
        assert_eq!(r.head_tip().unwrap(), None);
    }
    #[cfg(unix)]
    #[test]
    fn init_rejects_dotgit_symlink() {
        use std::os::unix::fs::symlink;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        symlink(b.path(), a.path().join(".git")).unwrap();
        assert!(Repository::init(a.path(), false).is_err());
        assert_eq!(fs::read_dir(b.path()).unwrap().count(), 0);
    }
}

#[cfg(test)]
mod commit_validation_tests {
    use super::*;
    #[test]
    fn malformed_identity_never_publishes_ref() {
        let d = tempfile::tempdir().unwrap();
        let r = Repository::init(d.path(), true).unwrap();
        let tree = r.insert("tree", b"").unwrap();
        let identity = "Test <a@b> 1 +0000";
        let valid = r
            .insert(
                "commit",
                format!("tree {tree}\nauthor {identity}\ncommitter {identity}\n\nvalid\n")
                    .as_bytes(),
            )
            .unwrap();
        r.cas_ref("refs/heads/main", None, &valid).unwrap();
        let malformed=[
            format!("tree {tree}\nparent {valid}\n\nx"),
            format!("tree {tree}\nparent {valid}\nauthor {identity}\n\nx"),
            format!("tree {tree}\nparent {valid}\ncommitter {identity}\nauthor {identity}\n\nx"),
            format!("tree {tree}\nparent {valid}\nauthor {identity}\nauthor {identity}\ncommitter {identity}\n\nx"),
            format!("tree {tree}\nparent {valid}\nauthor Test <a@b> garbage +0000\ncommitter {identity}\n\nx"),
            format!("tree {tree}\nparent {valid}\nauthor {identity}\ncommitter Test <a@b> 1 +2460\n\nx"),
            format!("tree {tree}\nparent {valid}\nauthor Test <a@b> 1 +0000\ncommitter {identity}\ngpgsig unsupported\n\nx"),
        ];
        for body in malformed {
            let invalid = r.insert("commit", body.as_bytes()).unwrap();
            assert!(r.reachable(&invalid).is_err());
            assert!(r
                .cas_ref("refs/heads/main", Some(&valid), &invalid)
                .is_err());
            assert_eq!(r.head_tip().unwrap().as_deref(), Some(valid.as_str()));
        }
    }
    #[test]
    fn duplicate_path_modes_in_tree_rejected() {
        let d = tempfile::tempdir().unwrap();
        let r = Repository::init(d.path(), true).unwrap();
        let blob = r.insert("blob", b"x").unwrap();
        let tree = r.insert("tree", b"").unwrap();
        let mut dup = b"100644 a\0".to_vec();
        dup.extend(oid_bytes(&blob).unwrap());
        dup.extend(b"40000 a\0");
        dup.extend(oid_bytes(&tree).unwrap());
        let bad = r.insert("tree", &dup).unwrap();
        let c = r
            .insert(
                "commit",
                format!("tree {bad}\nauthor Test <a@b> 1 +0000\ncommitter Test <a@b> 1 +0000\n\nx")
                    .as_bytes(),
            )
            .unwrap();
        assert!(r.cas_ref("refs/heads/main", None, &c).is_err());
        assert_eq!(r.head_tip().unwrap(), None);
    }
}

#[cfg(test)]
mod initial_branch_tests {
    use super::*;
    use std::process::Command;

    fn git(wd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(wd)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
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
    fn initial_branch_default_and_named_native_commits() {
        let d = tempfile::tempdir().unwrap();
        let default = Repository::init(d.path().join("default"), false).unwrap();
        assert_eq!(default.head_ref().unwrap(), "refs/heads/main");
        for (i, branch) in ["master", "feature/foo"].iter().enumerate() {
            let wd = d.path().join(format!("native-{i}"));
            let full = format!("refs/heads/{branch}");
            let r = Repository::init_with_branch(&wd, false, &full).unwrap();
            assert_eq!(r.head_ref().unwrap(), full);
            assert_eq!(r.head_tip().unwrap(), None);
            assert_eq!(git(&wd, &["symbolic-ref", "HEAD"]), full);
            fs::write(wd.join("f"), branch.as_bytes()).unwrap();
            r.add(Path::new("f")).unwrap();
            let tip = r.commit("first", "Test", "a@b").unwrap();
            assert_eq!(git(&wd, &["rev-parse", "HEAD"]), tip);
            assert_eq!(git(&wd, &["show", "HEAD:f"]), *branch);
            git(&wd, &["fsck", "--strict"]);
        }
    }
    #[test]
    fn invalid_initial_branch_is_non_mutating() {
        let d = tempfile::tempdir().unwrap();
        for branch in [
            "",
            "main",
            "refs/tags/v1",
            "refs/heads/",
            "refs/heads/HEAD",
            "refs/heads/-unsafe",
            "refs/heads/../bad",
            "refs/heads/a..b",
            "refs/heads/a/b.lock",
            "refs/heads/a//b",
            "refs/heads/a@{",
            "refs/heads/a/.",
            "refs/heads/a b",
            "refs/heads/.git",
            "refs/heads/a\\b",
            "refs/heads/a\nb",
        ] {
            let absent = d.path().join("absent");
            assert!(
                Repository::init_with_branch(&absent, false, branch).is_err(),
                "accepted {branch:?}"
            );
            assert!(!absent.exists());
        }
        let existing = d.path().join("existing");
        fs::create_dir(&existing).unwrap();
        fs::write(existing.join("keep"), b"sentinel").unwrap();
        assert!(Repository::init_with_branch(&existing, false, "refs/heads/a..b").is_err());
        assert_eq!(fs::read(existing.join("keep")).unwrap(), b"sentinel");
        assert!(!existing.join(".git").exists());
    }
}

#[cfg(test)]
mod closure_budget_tests {
    use super::*;
    #[test]
    fn closure_count_and_decoded_bytes_bounded_exactly() {
        let d = tempfile::tempdir().unwrap();
        let r = Repository::init(d.path(), false).unwrap();
        fs::write(d.path().join("a"), b"same").unwrap();
        r.add(Path::new("a")).unwrap();
        fs::write(d.path().join("b"), b"same").unwrap();
        r.add(Path::new("b")).unwrap();
        let tip = r.commit("first", "Test", "a@b").unwrap();
        let closure = r.reachable(&tip).unwrap();
        assert_eq!(closure.len(), 3); // commit, tree, shared blob
        let bytes: usize = closure
            .iter()
            .map(|id| r.read_verified(id).unwrap().data.len())
            .sum();
        assert_eq!(r.reachable_bounded(&tip, 3, bytes).unwrap(), closure);
        assert!(r.reachable_bounded(&tip, 2, bytes).is_err());
        assert!(r.reachable_bounded(&tip, 3, bytes - 1).is_err());
        assert!(r.reachable_bounded(&tip, 0, bytes).is_err());
        assert!(r.reachable_bounded(&tip, 3, 0).is_err());
        assert_eq!(r.head_tip().unwrap(), Some(tip));
    }
}

#[cfg(all(test, unix))]
mod status_type_change_tests {
    use super::*;
    #[test]
    fn tracked_symlink_and_fifo_do_not_read_or_modify_target() {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir().unwrap();
        let r = Repository::init(d.path(), false).unwrap();
        let target = d.path().join("tracked");
        let sentinel = d.path().join("sentinel");
        fs::write(&target, b"tracked").unwrap();
        fs::write(&sentinel, b"sentinel").unwrap();
        r.add(Path::new("tracked")).unwrap();
        let tip = r.commit("first", "Test", "a@b").unwrap();
        let index = fs::read(d.path().join(".git/index")).unwrap();
        fs::remove_file(&target).unwrap();
        symlink(&sentinel, &target).unwrap();
        assert!(r
            .status()
            .unwrap()
            .iter()
            .any(|e| e.path == "tracked" && e.unstaged == 'T'));
        fs::remove_file(&target).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &target,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR,
            0,
        )
        .unwrap();
        assert!(r
            .status()
            .unwrap()
            .iter()
            .any(|e| e.path == "tracked" && e.unstaged == 'T'));
        assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
        assert_eq!(fs::read(d.path().join(".git/index")).unwrap(), index);
        assert_eq!(r.head_tip().unwrap(), Some(tip));
    }
}

//! Typed exact-byte diff snapshots and selected unstaged-hunk staging.
//! The display data is not an authority token: stage_hunks regenerates the
//! complete snapshot under the index lock and rejects any discrepancy.
use super::*;
use preview::{Content, MAX_LINES, MAX_OUTPUT};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffUnsupported {
    Binary,
    Large,
    TooManyLines,
    ModeOrPresenceChange,
    OutputLimit,
}
impl fmt::Display for DiffUnsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Binary => "binary or non-UTF-8 content",
            Self::Large => "file exceeds bounded content limit",
            Self::TooManyLines => "file exceeds 512-line diff limit",
            Self::ModeOrPresenceChange => "mode or presence change requires full-file action",
            Self::OutputLimit => "complete typed diff exceeds display limit",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffContent {
    Missing,
    Text(Vec<u8>),
    Unsupported(DiffUnsupported),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffVersion {
    pub mode: Option<u32>,
    /// Git blob OID for known content (including bounded binary data);
    /// missing/oversized worktree data may not have an OID.
    pub oid: Option<String>,
    pub content: DiffContent,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Removed,
    Added,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    /// Exact original line bytes, including CR/LF or no final newline.
    pub bytes: Vec<u8>,
}
/// Exact change selector into the regenerated typed unstaged diff. Indices
/// refer to all hunk rows including context; a context row is never a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DiffChangeId {
    pub hunk_id: usize,
    pub line_index: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHunk {
    pub id: usize,
    /// Zero-based line offsets, including context, into both versions.
    pub old_start: usize,
    pub new_start: usize,
    pub old_len: usize,
    pub new_len: usize,
    pub lines: Vec<DiffLine>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HunkSet {
    Complete(Vec<DiffHunk>),
    Unsupported(DiffUnsupported),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffSnapshot {
    pub path: String,
    pub branch: String,
    pub tip: Option<String>,
    pub index_fingerprint: Option<String>,
    pub head: DiffVersion,
    pub index: DiffVersion,
    pub worktree: DiffVersion,
    pub staged: HunkSet,
    pub unstaged: HunkSet,
}

enum PartialSelection<'a> {
    Hunks(&'a BTreeSet<usize>),
    Lines(&'a BTreeSet<DiffChangeId>),
}
impl Repository {
    /// Return the complete bounded typed snapshot, never a truncated usable
    /// hunk list. Any state change while it is being read is rejected.
    pub fn diff_snapshot(&self, path: &str) -> Result<DiffSnapshot> {
        safe_path(path)?;
        let policy = self.validate_layout_inner(false)?;
        let (index, fingerprint) = self.read_index_snapshot()?;
        let snapshot = self.snapshot_from_index(path, &index, fingerprint, policy)?;
        if self.index_fingerprint()? != snapshot.index_fingerprint
            || self.head_ref()? != snapshot.branch
            || self.read_ref(&snapshot.branch)? != snapshot.tip
            || self.worktree_version(path, self.local_file_mode_policy()?, snapshot.index.mode)?
                != snapshot.worktree
        {
            return Err(invalid("diff changed during snapshot"));
        }
        Ok(snapshot)
    }

    fn snapshot_from_index(
        &self,
        path: &str,
        index: &BTreeMap<String, Entry>,
        fingerprint: Option<String>,
        policy: FileModePolicy,
    ) -> Result<DiffSnapshot> {
        safe_path(path)?;
        let branch = self.head_ref()?;
        let tip = self.read_ref(&branch)?;
        let head_entry = self.preview_head_entry_at(tip.as_deref(), path)?;
        let head = self.entry_version(head_entry.as_ref())?;
        let index = self.entry_version(index.get(path))?;
        let worktree = self.worktree_version(path, policy, index.mode)?;
        let staged = compare(&head, &index);
        // An unverified HEAD version disallows partial staging even if the
        // index/worktree happen to be small text.
        let unstaged = match head.content {
            DiffContent::Unsupported(reason) => HunkSet::Unsupported(reason),
            _ => compare(&index, &worktree),
        };
        Ok(DiffSnapshot {
            path: path.into(),
            branch,
            tip,
            index_fingerprint: fingerprint,
            head,
            index,
            worktree,
            staged,
            unstaged,
        })
    }
    fn entry_version(&self, entry: Option<&Entry>) -> Result<DiffVersion> {
        let content = self.preview_blob(entry)?;
        Ok(DiffVersion {
            mode: entry.map(|e| e.mode),
            oid: entry.map(|e| e.oid.clone()),
            content: convert(content),
        })
    }
    fn worktree_version(
        &self,
        path: &str,
        policy: FileModePolicy,
        index_mode: Option<u32>,
    ) -> Result<DiffVersion> {
        let p = self.worktree()?.join(path);
        let (content, mode) = preview::preview_file(&p, policy, index_mode)?;
        let oid = match &content {
            Content::Bytes(data) => {
                let mut encoded = format!("blob {}\0", data.len()).into_bytes();
                encoded.extend(data);
                Some(digest(&encoded))
            }
            _ => None,
        };
        Ok(DiffVersion {
            mode,
            oid,
            content: convert(content),
        })
    }

    /// Stage exactly the selected complete unstaged hunk IDs. This does not
    /// write the worktree, change mode, stage a deletion, or stage binary data.
    /// A single index lock guards validation and publication; concurrent hostile
    /// worktree/ref updates remain unsupported (prepublish recheck is not CAS
    /// over all filesystem state).
    pub fn stage_hunks(&self, snapshot: &DiffSnapshot, ids: &[usize]) -> Result<()> {
        if ids.is_empty() {
            return Err(invalid("no hunk selected"));
        }
        let selected: BTreeSet<_> = ids.iter().copied().collect();
        if selected.len() != ids.len() {
            return Err(invalid("duplicate hunk ID"));
        }
        self.stage_selected(snapshot, PartialSelection::Hunks(&selected))
    }

    /// Stage exact selected change rows from the regenerated complete unstaged
    /// diff. Unselected removals are retained; unselected additions are omitted.
    /// A selection that would join two logical lines without LF is refused.
    pub fn stage_lines(&self, snapshot: &DiffSnapshot, changes: &[DiffChangeId]) -> Result<()> {
        if changes.is_empty() {
            return Err(invalid("no changed line selected"));
        }
        let selected: BTreeSet<_> = changes.iter().copied().collect();
        if selected.len() != changes.len() {
            return Err(invalid("duplicate changed line ID"));
        }
        self.stage_selected(snapshot, PartialSelection::Lines(&selected))
    }

    fn stage_selected(
        &self,
        snapshot: &DiffSnapshot,
        selected: PartialSelection<'_>,
    ) -> Result<()> {
        safe_path(&snapshot.path)?;
        if snapshot
            .path
            .split('/')
            .any(|c| matches!(c, ".gitmodules" | ".gitattributes"))
        {
            return Err(invalid("attribute/submodule editing unsupported"));
        }
        let policy = self.validate_layout_inner(false)?;
        self.worktree()?;
        self.reject_attributes()?;
        let lock = Lock::new(&self.git_dir.join("index"))?;
        let (mut index, fingerprint) = self.read_index_snapshot()?;
        index_transactions::validate_index(&index)?;
        // Fail cheaply on stale index before looking at any object.
        if fingerprint != snapshot.index_fingerprint
            || self.head_ref()? != snapshot.branch
            || self.read_ref(&snapshot.branch)? != snapshot.tip
        {
            return Err(invalid("stale diff selection"));
        }
        let current = self.snapshot_from_index(&snapshot.path, &index, fingerprint, policy)?;
        if current != *snapshot {
            return Err(invalid("stale or altered diff snapshot"));
        }
        let HunkSet::Complete(hunks) = &current.unstaged else {
            return Err(invalid("partial stage requires complete text diff"));
        };
        let (DiffContent::Text(base), DiffContent::Text(working)) =
            (&current.index.content, &current.worktree.content)
        else {
            return Err(invalid(
                "partial stage requires existing text index and worktree file",
            ));
        };
        let old_entry = index
            .get(&current.path)
            .ok_or_else(|| invalid("partial stage requires tracked index entry"))?;
        if current.worktree.mode != Some(old_entry.mode) {
            return Err(invalid("partial stage mode mismatch"));
        }
        let candidate = match selected {
            PartialSelection::Hunks(ids) => {
                if ids.iter().any(|id| *id >= hunks.len()) {
                    return Err(invalid("unknown hunk ID"));
                }
                apply_selected(base, working, hunks, ids)?
            }
            PartialSelection::Lines(ids) => apply_selected_lines(base, hunks, ids)?,
        };
        if candidate.as_slice() == base.as_slice() {
            return Err(invalid("partial stage selection has no effect"));
        }
        if candidate.len() > MAX_OBJECT {
            return Err(invalid("partial-stage result too large"));
        }
        let mode = old_entry.mode;
        let oid = self.insert("blob", &candidate)?;
        index.insert(current.path.clone(), Entry { mode, oid });
        // Recheck exact worktree bytes/mode and the expected ref state immediately
        // before the single atomic index publication. A failed attempt may leave
        // an immutable unreachable blob, but no partial index update.
        if self.head_ref()? != current.branch
            || self.read_ref(&current.branch)? != current.tip
            || self.worktree_version(&current.path, self.local_file_mode_policy()?, Some(mode))?
                != current.worktree
        {
            return Err(invalid("diff changed before staging"));
        }
        self.write_index_locked(lock, &index)
    }
}

fn convert(c: Content) -> DiffContent {
    match c {
        Content::Missing => DiffContent::Missing,
        Content::Large => DiffContent::Unsupported(DiffUnsupported::Large),
        Content::Bytes(data) if data.contains(&0) || std::str::from_utf8(&data).is_err() => {
            DiffContent::Unsupported(DiffUnsupported::Binary)
        }
        Content::Bytes(data) => DiffContent::Text(data),
    }
}

fn lines(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        Vec::new()
    } else {
        bytes.split_inclusive(|b| *b == b'\n').collect()
    }
}

fn compare(old: &DiffVersion, new: &DiffVersion) -> HunkSet {
    if let DiffContent::Unsupported(reason) = old.content {
        return HunkSet::Unsupported(reason);
    }
    if let DiffContent::Unsupported(reason) = new.content {
        return HunkSet::Unsupported(reason);
    }
    if old.mode != new.mode
        || matches!(old.content, DiffContent::Missing)
            != matches!(new.content, DiffContent::Missing)
    {
        return HunkSet::Unsupported(DiffUnsupported::ModeOrPresenceChange);
    }
    let (DiffContent::Text(a), DiffContent::Text(b)) = (&old.content, &new.content) else {
        return HunkSet::Complete(Vec::new());
    };
    if a == b {
        return HunkSet::Complete(Vec::new());
    }
    let a = lines(a);
    let b = lines(b);
    if a.len() > MAX_LINES || b.len() > MAX_LINES {
        return HunkSet::Unsupported(DiffUnsupported::TooManyLines);
    }
    let width = b.len() + 1;
    let mut lcs = vec![0u16; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i * width + j] = if a[i] == b[j] {
                1 + lcs[(i + 1) * width + j + 1]
            } else {
                lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            ops.push((DiffLineKind::Context, a[i]));
            i += 1;
            j += 1;
        } else if i < a.len()
            && (j == b.len() || lcs[(i + 1) * width + j] >= lcs[i * width + j + 1])
        {
            ops.push((DiffLineKind::Removed, a[i]));
            i += 1;
        } else {
            ops.push((DiffLineKind::Added, b[j]));
            j += 1;
        }
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (k, (kind, _)) in ops.iter().enumerate() {
        if *kind == DiffLineKind::Context {
            continue;
        }
        let start = k.saturating_sub(3);
        let end = (k + 4).min(ops.len());
        if let Some(last) = ranges.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        ranges.push((start, end));
    }
    let mut hunks = Vec::new();
    let mut output = 0usize;
    for (id, (start, end)) in ranges.into_iter().enumerate() {
        let old_start = ops[..start]
            .iter()
            .filter(|(k, _)| *k != DiffLineKind::Added)
            .count();
        let new_start = ops[..start]
            .iter()
            .filter(|(k, _)| *k != DiffLineKind::Removed)
            .count();
        let old_len = ops[start..end]
            .iter()
            .filter(|(k, _)| *k != DiffLineKind::Added)
            .count();
        let new_len = ops[start..end]
            .iter()
            .filter(|(k, _)| *k != DiffLineKind::Removed)
            .count();
        // Conservative raw display budget: no silently omitted rows. UI must
        // independently refuse actions for any further presentation truncation.
        output += 64;
        let mut diff_lines = Vec::new();
        for &(kind, bytes) in &ops[start..end] {
            output += bytes.len() + 8;
            if output > MAX_OUTPUT {
                return HunkSet::Unsupported(DiffUnsupported::OutputLimit);
            }
            diff_lines.push(DiffLine {
                kind,
                bytes: bytes.to_vec(),
            });
        }
        hunks.push(DiffHunk {
            id,
            old_start,
            new_start,
            old_len,
            new_len,
            lines: diff_lines,
        });
    }
    HunkSet::Complete(hunks)
}

fn apply_selected(
    base: &[u8],
    working: &[u8],
    hunks: &[DiffHunk],
    selected: &BTreeSet<usize>,
) -> Result<Vec<u8>> {
    let old = lines(base);
    let new = lines(working);
    let mut out = Vec::new();
    let mut cursor = 0;
    for h in hunks.iter().filter(|h| selected.contains(&h.id)) {
        if h.old_start < cursor
            || h.old_start + h.old_len > old.len()
            || h.new_start + h.new_len > new.len()
        {
            return Err(invalid("invalid hunk range"));
        }
        for line in &old[cursor..h.old_start] {
            out.extend_from_slice(line);
        }
        for line in &new[h.new_start..h.new_start + h.new_len] {
            out.extend_from_slice(line);
        }
        cursor = h.old_start + h.old_len;
    }
    for line in &old[cursor..] {
        out.extend_from_slice(line);
    }
    Ok(out)
}

/// Preserve an exact logical line. Unlike Git's edited patch application,
/// never allow a retained unterminated final line to merge with another row.
fn append_logical_line(out: &mut Vec<u8>, line: &[u8]) -> Result<()> {
    if !out.is_empty() && !out.ends_with(b"\n") && !line.is_empty() {
        return Err(invalid(
            "selected lines would merge across a missing final newline",
        ));
    }
    out.extend_from_slice(line);
    Ok(())
}

fn apply_selected_lines(
    base: &[u8],
    hunks: &[DiffHunk],
    selected: &BTreeSet<DiffChangeId>,
) -> Result<Vec<u8>> {
    let old = lines(base);
    // Validate every row before producing any bytes. Only regenerated change
    // rows (not context) are eligible. The caller's snapshot is not trusted.
    let mut touched = BTreeSet::new();
    for id in selected {
        let row = hunks
            .get(id.hunk_id)
            .filter(|h| h.id == id.hunk_id)
            .and_then(|h| h.lines.get(id.line_index))
            .ok_or_else(|| invalid("unknown changed line ID"))?;
        if row.kind == DiffLineKind::Context {
            return Err(invalid("context line is not a stageable change"));
        }
        touched.insert(id.hunk_id);
    }

    let mut out = Vec::new();
    let mut cursor = 0;
    for h in hunks.iter().filter(|h| touched.contains(&h.id)) {
        if h.old_start < cursor || h.old_start + h.old_len > old.len() {
            return Err(invalid("invalid line-stage hunk range"));
        }
        for line in &old[cursor..h.old_start] {
            append_logical_line(&mut out, line)?;
        }
        cursor = h.old_start;
        for (line_index, row) in h.lines.iter().enumerate() {
            let chosen = selected.contains(&DiffChangeId {
                hunk_id: h.id,
                line_index,
            });
            match row.kind {
                DiffLineKind::Context | DiffLineKind::Removed => {
                    if old.get(cursor).copied() != Some(row.bytes.as_slice()) {
                        return Err(invalid("changed line does not match index bytes"));
                    }
                    cursor += 1;
                    if row.kind == DiffLineKind::Context || !chosen {
                        append_logical_line(&mut out, &row.bytes)?;
                    }
                }
                DiffLineKind::Added if chosen => append_logical_line(&mut out, &row.bytes)?,
                DiffLineKind::Added => {}
            }
        }
        if cursor != h.old_start + h.old_len {
            return Err(invalid("line-stage hunk did not consume exact index range"));
        }
    }
    for line in &old[cursor..] {
        append_logical_line(&mut out, line)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn git(wd: &Path, args: &[&str], input: Option<&[u8]>) -> Vec<u8> {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(wd)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "a@b")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "a@b")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().unwrap();
        if let Some(data) = input {
            child.stdin.take().unwrap().write_all(data).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    }
    fn patch(h: &DiffHunk) -> Vec<u8> {
        let start = |offset: usize, len: usize| if len == 0 { offset } else { offset + 1 };
        let mut out = format!(
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -{},{} +{},{} @@\n",
            start(h.old_start, h.old_len),
            h.old_len,
            start(h.new_start, h.new_len),
            h.new_len
        )
        .into_bytes();
        for l in &h.lines {
            out.push(match l.kind {
                DiffLineKind::Context => b' ',
                DiffLineKind::Removed => b'-',
                DiffLineKind::Added => b'+',
            });
            out.extend(&l.bytes);
            if !l.bytes.ends_with(b"\n") {
                out.extend(b"\n\\ No newline at end of file\n");
            }
        }
        out
    }
    fn init_with_file(wd: &Path, data: &[u8]) -> Repository {
        let r = Repository::init(wd, false).unwrap();
        fs::write(wd.join("f"), data).unwrap();
        r.add(Path::new("f")).unwrap();
        r.commit("base", "Test", "a@b").unwrap();
        r
    }
    fn complete(snapshot: &DiffSnapshot) -> &[DiffHunk] {
        match &snapshot.unstaged {
            HunkSet::Complete(h) => h,
            other => panic!("expected complete: {other:?}"),
        }
    }
    #[test]
    fn selected_hunk_matches_git_apply_cached_and_preserves_other_edits() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path().join("native");
        let base = (0..30)
            .map(|i| format!("line {i:02}\r\n"))
            .collect::<String>();
        let r = init_with_file(&wd, base.as_bytes());
        git(d.path(), &["clone", "-q", "native", "oracle"], None);
        let oracle = d.path().join("oracle");
        // Existing staged edit must remain the base for hunk application.
        let index = base.replace("line 12", "staged 12");
        for dir in [&wd, &oracle] {
            fs::write(dir.join("f"), index.as_bytes()).unwrap();
        }
        r.add(Path::new("f")).unwrap();
        git(&oracle, &["add", "f"], None);
        let working = index
            .replace("line 02\r\n", "new first\r\nextra first\r\n")
            .replace("line 24\r\n", "")
            .trim_end_matches("\r\n")
            .to_owned();
        // No-final-newline change grouped with nearby deletion.
        for dir in [&wd, &oracle] {
            fs::write(dir.join("f"), working.as_bytes()).unwrap();
        }
        let snapshot = r.diff_snapshot("f").unwrap();
        let hunks = complete(&snapshot);
        assert_eq!(hunks.len(), 2);
        assert!(hunks[0]
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.bytes.ends_with(b"\r\n")));
        git(
            &oracle,
            &["apply", "--cached", "--whitespace=nowarn", "-"],
            Some(&patch(&hunks[1])),
        );
        r.stage_hunks(&snapshot, &[1]).unwrap();
        let native_index = git(&wd, &["show", ":f"], None);
        assert_eq!(native_index, git(&oracle, &["show", ":f"], None));
        assert!(native_index
            .windows(b"staged 12".len())
            .any(|s| s == b"staged 12"));
        assert!(native_index
            .windows(b"line 02".len())
            .any(|s| s == b"line 02"));
        assert!(!native_index.ends_with(b"\n"));
        assert_eq!(fs::read(wd.join("f")).unwrap(), working.as_bytes());
        let remaining = r.diff_snapshot("f").unwrap();
        assert_eq!(complete(&remaining).len(), 1);
        git(
            &oracle,
            &["apply", "--cached", "--whitespace=nowarn", "-"],
            Some(&patch(&complete(&remaining)[0])),
        );
        r.stage_hunks(&remaining, &[0]).unwrap();
        assert_eq!(git(&wd, &["show", ":f"], None), working.as_bytes());
        assert_eq!(
            git(&wd, &["diff", "--cached"], None),
            git(&oracle, &["diff", "--cached"], None)
        );
        assert_eq!(git(&wd, &["diff"], None), git(&oracle, &["diff"], None));
    }
    #[test]
    fn multiple_nonadjacent_hunks_apply_as_single_index_update() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path().join("native");
        let base = (0..45).map(|n| format!("line{n:02}\n")).collect::<String>();
        let r = init_with_file(&wd, base.as_bytes());
        git(d.path(), &["clone", "-q", "native", "oracle"], None);
        let oracle = d.path().join("oracle");
        let working = base
            .replace("line02", "first")
            .replace("line20", "middle")
            .replace("line40", "last");
        fs::write(wd.join("f"), working.as_bytes()).unwrap();
        fs::write(oracle.join("f"), working.as_bytes()).unwrap();
        let snap = r.diff_snapshot("f").unwrap();
        let hunks = complete(&snap);
        assert_eq!(hunks.len(), 3);
        git(
            &oracle,
            &["apply", "--cached", "-"],
            Some(&patch(&hunks[0])),
        );
        git(
            &oracle,
            &["apply", "--cached", "-"],
            Some(&patch(&hunks[2])),
        );
        r.stage_hunks(&snap, &[2, 0]).unwrap();
        assert_eq!(
            git(&wd, &["show", ":f"], None),
            git(&oracle, &["show", ":f"], None)
        );
        assert_eq!(git(&wd, &["diff"], None), git(&oracle, &["diff"], None));
        assert_eq!(complete(&r.diff_snapshot("f").unwrap()).len(), 1);
        assert_eq!(fs::read(wd.join("f")).unwrap(), working.as_bytes());
    }
    #[test]
    fn stale_invalid_and_locked_hunks_preserve_index_and_worktree() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let r = init_with_file(wd, b"one\ntwo\nthree\n");
        fs::write(wd.join("f"), b"one\nchanged\nthree\n").unwrap();
        let snap = r.diff_snapshot("f").unwrap();
        assert_eq!(complete(&snap).len(), 1);
        let index = fs::read(r.git_dir.join("index")).unwrap();
        let working = fs::read(wd.join("f")).unwrap();
        for ids in [&[][..], &[9][..], &[0, 0][..]] {
            assert!(r.stage_hunks(&snap, ids).is_err());
            assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), index);
        }
        let mut forged = snap.clone();
        if let HunkSet::Complete(ref mut hunks) = forged.unstaged {
            hunks[0].new_start += 1;
        }
        assert!(r.stage_hunks(&forged, &[0]).is_err());
        let lock = r.git_dir.join("index.lock");
        fs::write(&lock, b"foreign").unwrap();
        assert!(r.stage_hunks(&snap, &[0]).is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"foreign");
        fs::remove_file(lock).unwrap();
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), index);
        assert_eq!(fs::read(wd.join("f")).unwrap(), working);
        fs::write(wd.join("f"), b"other").unwrap();
        assert!(r.stage_hunks(&snap, &[0]).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), index);
        assert_eq!(fs::read(wd.join("f")).unwrap(), b"other");
        fs::write(wd.join("f"), &working).unwrap();
        let same_index = r.diff_snapshot("f").unwrap();
        git(wd, &["branch", "other"], None);
        git(wd, &["symbolic-ref", "HEAD", "refs/heads/other"], None);
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), index);
        assert!(r.stage_hunks(&same_index, &[0]).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), index);
        let tip_snap = r.diff_snapshot("f").unwrap();
        let old_tip = tip_snap.tip.as_deref().unwrap();
        let tree = String::from_utf8(git(wd, &["rev-parse", "HEAD^{tree}"], None)).unwrap();
        let newer = String::from_utf8(git(
            wd,
            &["commit-tree", tree.trim(), "-p", old_tip, "-m", "ref only"],
            None,
        ))
        .unwrap();
        git(
            wd,
            &["update-ref", &tip_snap.branch, newer.trim(), old_tip],
            None,
        );
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), index);
        assert!(r.stage_hunks(&tip_snap, &[0]).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), index);
        let snap = r.diff_snapshot("f").unwrap();
        fs::write(wd.join("g"), b"g").unwrap();
        r.add(Path::new("g")).unwrap();
        let changed_index = fs::read(r.git_dir.join("index")).unwrap();
        assert!(r.stage_hunks(&snap, &[0]).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), changed_index);
        assert_eq!(fs::read(wd.join("f")).unwrap(), working);
    }
    #[test]
    fn empty_present_can_stage_but_absent_binary_and_bounds_cannot() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let r = init_with_file(wd, b"");
        fs::write(wd.join("f"), "Tiếng Việt\r\nlast".as_bytes()).unwrap();
        let snap = r.diff_snapshot("f").unwrap();
        assert_eq!(complete(&snap).len(), 1);
        assert_eq!(snap.index.content, DiffContent::Text(Vec::new()));
        r.stage_hunks(&snap, &[0]).unwrap();
        assert_eq!(
            git(wd, &["show", ":f"], None),
            "Tiếng Việt\r\nlast".as_bytes()
        );
        fs::write(wd.join("f"), b"").unwrap();
        let snap = r.diff_snapshot("f").unwrap();
        r.stage_hunks(&snap, &[0]).unwrap();
        assert!(git(wd, &["show", ":f"], None).is_empty());
        let before = fs::read(r.git_dir.join("index")).unwrap();
        fs::remove_file(wd.join("f")).unwrap();
        let absent = r.diff_snapshot("f").unwrap();
        assert_eq!(absent.worktree.content, DiffContent::Missing);
        assert_eq!(
            absent.unstaged,
            HunkSet::Unsupported(DiffUnsupported::ModeOrPresenceChange)
        );
        assert!(r.stage_hunks(&absent, &[0]).is_err());
        for (data, reason) in [
            (vec![0, 1, 2], DiffUnsupported::Binary),
            (vec![b'x'; 128 * 1024 + 1], DiffUnsupported::Large),
            (b"x\n".repeat(513), DiffUnsupported::TooManyLines),
            (vec![b'a'; 32 * 1024], DiffUnsupported::OutputLimit),
        ] {
            fs::write(wd.join("f"), &data).unwrap();
            let s = r.diff_snapshot("f").unwrap();
            assert_eq!(s.unstaged, HunkSet::Unsupported(reason));
            assert!(r.stage_hunks(&s, &[0]).is_err());
            assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), before);
            assert_eq!(fs::read(wd.join("f")).unwrap(), data);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(wd.join("f"), b"changed").unwrap();
            fs::set_permissions(wd.join("f"), fs::Permissions::from_mode(0o755)).unwrap();
            let s = r.diff_snapshot("f").unwrap();
            assert_eq!(
                s.unstaged,
                HunkSet::Unsupported(DiffUnsupported::ModeOrPresenceChange)
            );
            assert!(r.stage_hunks(&s, &[0]).is_err());
        }
    }
    fn change_by_bytes(hunks: &[DiffHunk], kind: DiffLineKind, bytes: &[u8]) -> DiffChangeId {
        let candidates: Vec<_> = hunks
            .iter()
            .flat_map(|h| {
                h.lines
                    .iter()
                    .enumerate()
                    .filter_map(move |(line_index, l)| {
                        if l.kind == kind && l.bytes == bytes {
                            Some(DiffChangeId {
                                hunk_id: h.id,
                                line_index,
                            })
                        } else {
                            None
                        }
                    })
            })
            .collect();
        assert_eq!(
            candidates.len(),
            1,
            "non-unique test change bytes {bytes:?}"
        );
        candidates[0]
    }

    // Rebuild the edited patch independently from the result bytes: unselected
    // '-' rows become context and unselected '+' rows disappear. Update each
    // hunk's new range to account for earlier selected edits.
    fn edited_patch(hunks: &[DiffHunk], selected: &[DiffChangeId]) -> Vec<u8> {
        let selected: BTreeSet<_> = selected.iter().copied().collect();
        let start = |offset: usize, len: usize| if len == 0 { offset } else { offset + 1 };
        let mut out = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n".to_vec();
        let mut delta = 0isize;
        for h in hunks {
            if !selected.iter().any(|id| id.hunk_id == h.id) {
                continue;
            }
            let mut rows = Vec::new();
            let mut new_len = 0;
            for (line_index, l) in h.lines.iter().enumerate() {
                let chosen = selected.contains(&DiffChangeId {
                    hunk_id: h.id,
                    line_index,
                });
                let kind = match l.kind {
                    DiffLineKind::Context => b' ',
                    DiffLineKind::Removed if chosen => b'-',
                    DiffLineKind::Removed => b' ',
                    DiffLineKind::Added if chosen => b'+',
                    DiffLineKind::Added => continue,
                };
                if kind != b'-' {
                    new_len += 1;
                }
                rows.push(kind);
                rows.extend(&l.bytes);
                if !l.bytes.ends_with(b"\n") {
                    rows.extend(b"\n\\ No newline at end of file\n");
                }
            }
            let new_start = h.old_start.checked_add_signed(delta).unwrap();
            out.extend(
                format!(
                    "@@ -{},{} +{},{} @@\n",
                    start(h.old_start, h.old_len),
                    h.old_len,
                    start(new_start, new_len),
                    new_len
                )
                .as_bytes(),
            );
            out.extend(rows);
            delta += new_len as isize - h.old_len as isize;
        }
        out
    }

    #[test]
    fn individual_line_removal_addition_mixed_match_git_edited_patch() {
        let base = b"zero\r\nold1\r\nold2\r\nend\r\n";
        let working = b"zero\r\nnew1\r\nnew2\r\nend\r\n";
        for case in 0..3 {
            let d = tempfile::tempdir().unwrap();
            let wd = d.path().join("native");
            let r = init_with_file(&wd, base);
            git(d.path(), &["clone", "-q", "native", "oracle"], None);
            let oracle = d.path().join("oracle");
            fs::write(wd.join("f"), working).unwrap();
            fs::write(oracle.join("f"), working).unwrap();
            let snapshot = r.diff_snapshot("f").unwrap();
            let hunks = complete(&snapshot);
            let remove = change_by_bytes(
                hunks,
                DiffLineKind::Removed,
                if case == 0 { b"old1\r\n" } else { b"old2\r\n" },
            );
            let add = change_by_bytes(hunks, DiffLineKind::Added, b"new1\r\n");
            let (ids, expected): (_, &[u8]) = match case {
                0 => (vec![remove], b"zero\r\nold2\r\nend\r\n"),
                1 => (vec![add], b"zero\r\nold1\r\nold2\r\nnew1\r\nend\r\n"),
                _ => (vec![remove, add], b"zero\r\nold1\r\nnew1\r\nend\r\n"),
            };
            git(
                &oracle,
                &["apply", "--cached", "--whitespace=nowarn", "-"],
                Some(&edited_patch(hunks, &ids)),
            );
            r.stage_lines(&snapshot, &ids).unwrap();
            assert_eq!(git(&wd, &["show", ":f"], None), expected);
            assert_eq!(
                git(&wd, &["ls-files", "--stage"], None),
                git(&oracle, &["ls-files", "--stage"], None)
            );
            assert_eq!(
                git(&wd, &["diff", "--cached"], None),
                git(&oracle, &["diff", "--cached"], None)
            );
            assert_eq!(git(&wd, &["diff"], None), git(&oracle, &["diff"], None));
            assert_eq!(fs::read(wd.join("f")).unwrap(), working);
        }
    }

    #[test]
    fn sparse_multihunk_line_selection_keeps_existing_staged_and_unselected_rows() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path().join("native");
        let base = (0..45).map(|n| format!("line{n:02}\n")).collect::<String>();
        let r = init_with_file(&wd, base.as_bytes());
        git(d.path(), &["clone", "-q", "native", "oracle"], None);
        let oracle = d.path().join("oracle");
        let staged = base.replace("line12", "staged12");
        for dir in [&wd, &oracle] {
            fs::write(dir.join("f"), staged.as_bytes()).unwrap();
        }
        r.add(Path::new("f")).unwrap();
        git(&oracle, &["add", "f"], None);
        let work = staged
            .replace("line02", "FIRST")
            .replace("line20", "MIDDLE")
            .replace("line40", "LAST");
        for dir in [&wd, &oracle] {
            fs::write(dir.join("f"), work.as_bytes()).unwrap();
        }
        let snap = r.diff_snapshot("f").unwrap();
        let hunks = complete(&snap);
        assert_eq!(hunks.len(), 3);
        let ids = [
            change_by_bytes(hunks, DiffLineKind::Added, b"LAST\n"),
            change_by_bytes(hunks, DiffLineKind::Removed, b"line02\n"),
        ];
        git(
            &oracle,
            &["apply", "--cached", "-"],
            Some(&edited_patch(hunks, &ids)),
        );
        r.stage_lines(&snap, &ids).unwrap();
        let expected = staged
            .replace("line02\n", "")
            .replace("line40\n", "line40\nLAST\n");
        assert_eq!(git(&wd, &["show", ":f"], None), expected.as_bytes());
        assert_eq!(
            git(&wd, &["diff", "--cached"], None),
            git(&oracle, &["diff", "--cached"], None)
        );
        assert_eq!(git(&wd, &["diff"], None), git(&oracle, &["diff"], None));
        assert_eq!(fs::read(wd.join("f")).unwrap(), work.as_bytes());
    }

    #[test]
    fn last_line_boundary_refuses_merge_but_exact_paired_replacement_passes() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path().join("native");
        let r = init_with_file(&wd, "prefix\nTiếng cũ".as_bytes());
        git(d.path(), &["clone", "-q", "native", "oracle"], None);
        let oracle = d.path().join("oracle");
        let working = "prefix\nTiếng mới".as_bytes();
        for dir in [&wd, &oracle] {
            fs::write(dir.join("f"), working).unwrap();
        }
        let snapshot = r.diff_snapshot("f").unwrap();
        let hunks = complete(&snapshot);
        let removed = change_by_bytes(hunks, DiffLineKind::Removed, "Tiếng cũ".as_bytes());
        let added = change_by_bytes(hunks, DiffLineKind::Added, "Tiếng mới".as_bytes());
        let before = fs::read(r.git_dir.join("index")).unwrap();
        assert!(r.stage_lines(&snapshot, &[added]).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), before);
        assert_eq!(fs::read(wd.join("f")).unwrap(), working);
        let ids = [removed, added];
        git(
            &oracle,
            &["apply", "--cached", "-"],
            Some(&edited_patch(hunks, &ids)),
        );
        r.stage_lines(&snapshot, &ids).unwrap();
        assert_eq!(git(&wd, &["show", ":f"], None), working);
        assert_eq!(
            git(&wd, &["diff", "--cached"], None),
            git(&oracle, &["diff", "--cached"], None)
        );
        // Removing the sole unterminated line can stage empty regular file
        // without representing removal of the path itself.
        let d = tempfile::tempdir().unwrap();
        let r = init_with_file(d.path(), b"old");
        fs::write(d.path().join("f"), b"new").unwrap();
        let s = r.diff_snapshot("f").unwrap();
        let removed = change_by_bytes(complete(&s), DiffLineKind::Removed, b"old");
        r.stage_lines(&s, &[removed]).unwrap();
        assert!(git(d.path(), &["show", ":f"], None).is_empty());
        assert_eq!(fs::read(d.path().join("f")).unwrap(), b"new");
    }

    #[test]
    fn invalid_or_stale_line_selectors_are_non_mutating() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let r = init_with_file(wd, b"one\nold\nthree\n");
        fs::write(wd.join("f"), b"one\nnew\nthree\n").unwrap();
        let s = r.diff_snapshot("f").unwrap();
        let hunks = complete(&s);
        let add = change_by_bytes(hunks, DiffLineKind::Added, b"new\n");
        let context = change_by_bytes(hunks, DiffLineKind::Context, b"one\n");
        let before = fs::read(r.git_dir.join("index")).unwrap();
        for ids in [
            &[][..],
            &[context][..],
            &[add, add][..],
            &[DiffChangeId {
                hunk_id: 99,
                line_index: 0,
            }][..],
            &[DiffChangeId {
                hunk_id: 0,
                line_index: 99,
            }][..],
        ] {
            assert!(r.stage_lines(&s, ids).is_err());
            assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), before);
        }
        let mut forged = s.clone();
        if let HunkSet::Complete(ref mut hunks) = forged.unstaged {
            hunks[0].lines[add.line_index].bytes = b"forged".to_vec();
        }
        assert!(r.stage_lines(&forged, &[add]).is_err());
        let lock = r.git_dir.join("index.lock");
        fs::write(&lock, b"other").unwrap();
        assert!(r.stage_lines(&s, &[add]).is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"other");
        fs::remove_file(lock).unwrap();
        fs::write(wd.join("f"), b"changed again").unwrap();
        assert!(r.stage_lines(&s, &[add]).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), before);
        fs::write(wd.join("f"), b"one\nnew\nthree\n").unwrap();
        git(wd, &["branch", "other"], None);
        git(wd, &["symbolic-ref", "HEAD", "refs/heads/other"], None);
        assert!(r.stage_lines(&s, &[add]).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), before);
        let s = r.diff_snapshot("f").unwrap();
        fs::write(wd.join("g"), b"g").unwrap();
        r.add(Path::new("g")).unwrap();
        let changed = fs::read(r.git_dir.join("index")).unwrap();
        assert!(r.stage_lines(&s, &[add]).is_err());
        assert_eq!(fs::read(r.git_dir.join("index")).unwrap(), changed);
        assert_eq!(fs::read(wd.join("f")).unwrap(), b"one\nnew\nthree\n");
    }
}

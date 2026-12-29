//! Read-only selected-file preview. Output is intentionally bounded, not a patch.
use super::*;
use std::fmt::Write as _;

const MAX_BYTES: usize = 128 * 1024;
pub(super) const MAX_LINES: usize = 512;
pub(super) const MAX_OUTPUT: usize = 32 * 1024;
const CONTEXT: usize = 3;
#[derive(PartialEq, Eq)]
pub(super) enum Content {
    Missing,
    Bytes(Vec<u8>),
    Large,
}

impl Repository {
    /// Compare HEAD to index and index to worktree for one validated regular file.
    /// This is a bounded display preview, not a patch or the Git diff wire format.
    pub fn preview(&self, path: &str) -> Result<String> {
        safe_path(path)?;
        let wd = self.worktree()?;
        let file = wd.join(path);
        no_symlink(&file)?;
        let mode_policy = self.validate_layout_inner(true)?;
        let tip = self.head_tip()?;
        let head = self.preview_head_entry_at(tip.as_deref(), path)?;
        let index = self.read_index()?.remove(path);
        let old = self.preview_blob(head.as_ref())?;
        let staged = if head == index {
            // Avoid duplicate decompression for unchanged entries.
            None
        } else {
            Some(self.preview_blob(index.as_ref())?)
        };
        let current = staged.as_ref().unwrap_or(&old);
        let working = preview_file(&file, mode_policy, index.as_ref().map(|e| e.mode))?;
        let mut out = String::new();
        writeln!(out, "STAGED (HEAD → index)").unwrap();
        if head == index {
            out.push_str("No changes.\n");
        } else {
            mode_change(
                &mut out,
                head.as_ref().map(|e| e.mode),
                index.as_ref().map(|e| e.mode),
            );
            render_diff(&mut out, &old, current);
        }
        writeln!(out, "\nUNSTAGED (index → worktree)").unwrap();
        mode_change(&mut out, index.as_ref().map(|e| e.mode), working.1);
        render_diff(&mut out, current, &working.0);
        Ok(out)
    }

    pub(super) fn preview_head_entry_at(
        &self,
        tip: Option<&str>,
        path: &str,
    ) -> Result<Option<Entry>> {
        let Some(tip) = tip else {
            return Ok(None);
        };
        let commit = self.read_verified(tip)?;
        if commit.kind != "commit" {
            return Err(invalid("HEAD is not a commit"));
        }
        let (mut tree, _, _, _) = decode_commit(&commit.data)?;
        let mut components = path.split('/').peekable();
        while let Some(part) = components.next() {
            let obj = self.read_verified(&tree)?;
            if obj.kind != "tree" {
                return Err(invalid("expected tree"));
            }
            let Some((_, entry)) = decode_tree(&obj.data)?.into_iter().find(|(n, _)| n == part)
            else {
                return Ok(None);
            };
            if components.peek().is_none() {
                if entry.mode == 0o40000 {
                    return Err(invalid("preview accepts one regular file"));
                }
                return Ok(Some(entry));
            }
            if entry.mode != 0o40000 {
                return Ok(None);
            }
            tree = entry.oid;
        }
        Ok(None)
    }

    pub(super) fn preview_blob(&self, entry: Option<&Entry>) -> Result<Content> {
        let Some(e) = entry else {
            return Ok(Content::Missing);
        };
        oid_bytes(&e.oid)?;
        let p = self
            .git_dir
            .join("objects")
            .join(&e.oid[..2])
            .join(&e.oid[2..]);
        no_symlink(&p)?;
        match fs::symlink_metadata(&p) {
            Ok(m) if !m.is_file() => return Err(invalid("object not a regular file")),
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let object = self.packed.read(&e.oid)?;
                if object.kind != "blob" {
                    return Err(invalid("expected blob"));
                }
                return Ok(if object.data.len() > MAX_BYTES {
                    Content::Large
                } else {
                    Content::Bytes(object.data)
                });
            }
            Err(err) => return Err(err),
        }
        let file = File::open(p)?;
        if !file.metadata()?.is_file() {
            return Err(invalid("object not a regular file"));
        }
        // An oversized or invalid object is never represented as verified content.
        let compressed_len = file.metadata()?.len();
        if compressed_len > (MAX_BYTES + 4096) as u64 {
            return Ok(Content::Large);
        }
        let mut decoder = ZlibDecoder::new(file);
        let mut buf = Vec::new();
        (&mut decoder)
            .take((MAX_BYTES + 65) as u64)
            .read_to_end(&mut buf)?;
        let n = buf
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| invalid("invalid blob header"))?;
        let header = std::str::from_utf8(&buf[..n]).map_err(|_| invalid("invalid blob header"))?;
        let size = header
            .strip_prefix("blob ")
            .ok_or_else(|| invalid("expected blob"))?
            .parse::<usize>()
            .map_err(|_| invalid("invalid blob size"))?;
        if header != format!("blob {size}") {
            return Err(invalid("noncanonical blob header"));
        }
        if size > MAX_BYTES {
            return Ok(Content::Large);
        }
        if size != buf.len() - n - 1
            || digest(&buf) != e.oid
            || decoder.total_in() != compressed_len
        {
            return Err(invalid("blob preview integrity mismatch"));
        }
        Ok(Content::Bytes(buf.split_off(n + 1)))
    }
}

pub(super) fn preview_file(
    path: &Path,
    policy: FileModePolicy,
    index_mode: Option<u32>,
) -> Result<(Content, Option<u32>)> {
    no_symlink(path)?;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Content::Missing, None)),
        Err(e) => return Err(e),
    };
    if !meta.is_file() {
        return Err(invalid("preview accepts one regular file"));
    }
    let mode = Some(policy.regular(&meta, index_mode));
    if meta.len() > MAX_BYTES as u64 {
        return Ok((Content::Large, mode));
    }
    let mut data = Vec::new();
    File::open(path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > MAX_BYTES {
        return Ok((Content::Large, mode));
    }
    Ok((Content::Bytes(data), mode))
}
fn mode_change(out: &mut String, old: Option<u32>, new: Option<u32>) {
    if let (Some(a), Some(b)) = (old, new) {
        if a != b {
            writeln!(out, "Mode: {a:o} → {b:o}").unwrap();
        }
    }
}

fn render_diff(out: &mut String, old: &Content, new: &Content) {
    if matches!(old, Content::Large) || matches!(new, Content::Large) {
        out.push_str(
            "Large file: preview unavailable above 128 KiB; content comparison not performed.\n",
        );
        return;
    }
    if old == new {
        out.push_str("No content changes.\n");
        return;
    }
    let old_present = !matches!(old, Content::Missing);
    let new_present = !matches!(new, Content::Missing);
    match (old_present, new_present) {
        (false, true) => out.push_str("Added file.\n"),
        (true, false) => out.push_str("Deleted file.\n"),
        _ => {}
    }
    fn as_text(c: &Content) -> Option<&str> {
        match c {
            Content::Missing => Some(""),
            Content::Bytes(b) if !b.contains(&0) => std::str::from_utf8(b).ok(),
            _ => None,
        }
    }
    let (Some(a), Some(b)) = (as_text(old), as_text(new)) else {
        out.push_str("Binary or non-UTF-8 file: text preview unavailable.\n");
        return;
    };
    // Bound both line count and quadratic LCS matrix.
    let a: Vec<_> = a.split_inclusive('\n').take(MAX_LINES + 1).collect();
    let b: Vec<_> = b.split_inclusive('\n').take(MAX_LINES + 1).collect();
    if a.len() > MAX_LINES || b.len() > MAX_LINES {
        out.push_str("Text diff unavailable: exceeds 512 lines per version.\n");
        return;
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
            ops.push((' ', a[i], i + 1, j + 1));
            i += 1;
            j += 1;
        } else if i < a.len()
            && (j == b.len() || lcs[(i + 1) * width + j] >= lcs[i * width + j + 1])
        {
            ops.push(('-', a[i], i + 1, j + 1));
            i += 1;
        } else {
            ops.push(('+', b[j], i + 1, j + 1));
            j += 1;
        }
    }
    let mut show = vec![false; ops.len()];
    for (k, (kind, _, _, _)) in ops.iter().enumerate() {
        if *kind != ' ' {
            let start = k.saturating_sub(CONTEXT);
            let end = (k + CONTEXT + 1).min(show.len());
            show[start..end].fill(true);
        }
    }
    let mut was_visible = false;
    for (k, (kind, line, old_line, new_line)) in ops.into_iter().enumerate() {
        if !show[k] {
            was_visible = false;
            continue;
        }
        let mut row = String::new();
        if !was_visible {
            writeln!(row, "@@ old {old_line}, new {new_line} @@").unwrap();
        }
        was_visible = true;
        row.push(kind);
        let text = line.strip_suffix('\n').unwrap_or(line);
        // Escape terminal controls, including ESC and carriage returns. Never emit
        // raw text containing C0/C1 control bytes.
        for c in text.chars() {
            if c.is_control()
                || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                row.extend(c.escape_default());
            } else {
                row.push(c);
            }
            if row.len() > MAX_OUTPUT {
                break;
            }
        }
        row.push('\n');
        if !line.ends_with('\n') {
            row.push_str("\\ No newline at end of file\n");
        }
        if out.len() + row.len() > MAX_OUTPUT - 512 {
            out.push_str("[Preview truncated at 32 KiB output limit.]\n");
            return;
        }
        out.push_str(&row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(wd: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(wd)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn actual_git_staged_and_unstaged_diffs() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        git(wd, &["init", "-q", "-b", "main"]);
        fs::write(wd.join("f"), "alpha\nold\nomega\n").unwrap();
        git(wd, &["add", "f"]);
        git(
            wd,
            &[
                "-c",
                "user.name=A",
                "-c",
                "user.email=a@b",
                "commit",
                "-qm",
                "init",
            ],
        );
        fs::write(wd.join("f"), "alpha\nstaged\nomega\n").unwrap();
        git(wd, &["add", "f"]);
        fs::write(wd.join("f"), "alpha\nworking\nomega\n").unwrap();
        let repo = Repository::open(wd).unwrap();
        let before = fs::read(repo.git_dir.join("index")).unwrap();
        let preview = repo.preview("f").unwrap();
        let (staged, working) = preview.split_once("UNSTAGED").unwrap();
        assert!(staged.contains("-old\n+staged\n"));
        assert!(working.contains("-staged\n+working\n"));
        assert!(working.contains(" alpha\n"));
        assert_eq!(fs::read(repo.git_dir.join("index")).unwrap(), before);
        fs::remove_file(wd.join("f")).unwrap();
        assert!(repo.preview("f").unwrap().contains("Deleted file."));
        fs::write(wd.join("new"), "hello").unwrap();
        let p = repo.preview("new").unwrap();
        assert!(p.contains("Added file."));
        assert!(p.contains("+hello\n\\ No newline"));
    }

    #[test]
    fn binary_large_and_path_guards() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let repo = Repository::init(wd, false).unwrap();
        fs::write(wd.join("binary"), b"a\0b").unwrap();
        assert!(repo.preview("binary").unwrap().contains("Binary"));
        fs::write(wd.join("large"), vec![b'x'; MAX_BYTES + 1]).unwrap();
        repo.add(Path::new("large")).unwrap();
        repo.commit("large", "Test", "a@b").unwrap();
        fs::write(wd.join("large"), b"short").unwrap();
        assert!(repo.preview("large").unwrap().contains("Large file"));
        assert!(repo.preview("../outside").is_err());
        assert!(repo.preview(".git/config").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(wd.join("binary"), wd.join("symlink")).unwrap();
            assert!(repo.preview("symlink").is_err());
        }
    }

    #[test]
    fn controls_and_diff_caps() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let repo = Repository::init(wd, false).unwrap();
        fs::write(wd.join("controls"), "a\u{1b}[31m\u{202e}\u{85}\rb\n").unwrap();
        let preview = repo.preview("controls").unwrap();
        assert!(!preview.contains(['\u{1b}', '\u{202e}', '\u{85}', '\r']));
        assert!(preview.contains("\\u{1b}")); // escape_default uses Unicode form for ESC
        fs::write(wd.join("lines"), "x\n".repeat(MAX_LINES + 1)).unwrap();
        assert!(repo.preview("lines").unwrap().contains("exceeds 512 lines"));
        fs::write(wd.join("wide"), "x".repeat(MAX_OUTPUT + 1)).unwrap();
        let p = repo.preview("wide").unwrap();
        assert!(p.contains("truncated"));
        assert!(p.len() <= MAX_OUTPUT);
    }
}

//! Read-only inventory and history. Selectors are exact (never DWIM). Each call
//! observes a files-backend view, not a transaction across concurrent Git writes.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowseRef {
    pub name: String,
    pub oid: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowseTreeEntry {
    pub path: String,
    pub mode: u32,
    pub kind: String,
    pub oid: String,
}

/// Verified object identity and terminal-safe preview. Binary/unsafe content has no text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoricalBlob {
    pub oid: String,
    pub size: usize,
    pub text: Option<String>,
    pub truncated: bool,
    pub normalized_crlf: bool,
}

const NS: [&str; 3] = ["refs/heads/", "refs/remotes/", "refs/tags/"];
const MAX_ROWS: usize = 4096;
const MAX_DEPTH: usize = 64;
const MAX_BYTES: usize = 64 << 20;

fn blob_text(bytes: &[u8]) -> (Option<String>, bool, bool) {
    let Ok(s) = std::str::from_utf8(bytes) else {
        return (None, false, false);
    };
    let mut chars = s.chars().peekable();
    let mut normalized_crlf = false;
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            normalized_crlf = true;
            continue;
        }
        if (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
        {
            return (None, false, false);
        }
    }
    let mut end = s.floor_char_boundary(s.len().min(8192));
    if s[..end].ends_with('\r') {
        end -= 1;
    }
    (
        Some(s[..end].replace("\r\n", "\n")),
        end < s.len(),
        normalized_crlf,
    )
}

fn check_limit(limit: usize) -> Result<()> {
    if !(1..=MAX_ROWS).contains(&limit) {
        return Err(invalid("browse limit must be 1..=4096"));
    }
    Ok(())
}

fn name_ok(name: &str) -> Result<()> {
    let tail = NS
        .iter()
        .find_map(|ns| name.strip_prefix(ns))
        .ok_or_else(|| invalid("expected full head, tracking or tag ref"))?;
    if !name.is_ascii() || name.len() > 1024 {
        return Err(invalid("unsupported ref encoding or length"));
    }
    check_ref(&format!("refs/heads/{tail}"))
}

fn object_id(oid: &str) -> Result<()> {
    oid_bytes(oid)?;
    if oid.bytes().all(|b| b == b'0') {
        return Err(invalid("null ref object"));
    }
    Ok(())
}

fn loose(repo: &Repository, name: &str) -> Result<Option<String>> {
    name_ok(name)?;
    let path = repo.git_dir.join(name);
    no_symlink(&path)?;
    let data = match read_small(&path, 256) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let raw = std::str::from_utf8(&data).map_err(|_| invalid("invalid loose ref encoding"))?;
    let oid = raw.strip_suffix('\n').unwrap_or(raw);
    object_id(oid)?; // Includes symbolic refs: do not follow.
    Ok(Some(oid.into()))
}

fn read(repo: &Repository, oid: &str, left: &mut usize) -> Result<GitObject> {
    let obj = repo.read_verified(oid)?;
    *left = left
        .checked_sub(obj.data.len())
        .ok_or_else(|| invalid("browse object byte limit"))?;
    Ok(obj)
}

impl Repository {
    pub(super) fn browse_selector(&self, selector: &str) -> Result<String> {
        if !selector.starts_with("refs/") {
            object_id(selector)?;
            return Ok(selector.into());
        }
        name_ok(selector)?;
        match loose(self, selector)? {
            Some(id) => Ok(id),
            None => packed_refs::read_packed_refs(&self.git_dir)?
                .remove(selector)
                .ok_or_else(|| invalid("unknown exact ref")),
        }
    }

    /// Inspect one regular file in an exact commit without consulting HEAD, index or worktree.
    pub fn historical_blob(&self, commit: &str, path: &str) -> Result<HistoricalBlob> {
        let (oid, data) = self.historical_blob_bytes(commit, path)?;
        let size = data.len();
        let (text, truncated, normalized_crlf) = blob_text(&data);
        Ok(HistoricalBlob {
            oid,
            size,
            text,
            truncated,
            normalized_crlf,
        })
    }

    /// Exact verified regular-file bytes under the historical traversal budget.
    pub fn historical_blob_bytes(&self, commit: &str, path: &str) -> Result<(String, Vec<u8>)> {
        object_id(commit)?;
        safe_path(path)?;
        if path.len() > 4096 || path.split('/').count() > MAX_DEPTH {
            return Err(invalid("historical path limit"));
        }
        let mut left = MAX_BYTES;
        let obj = read(self, commit, &mut left)?;
        if obj.kind != "commit" || obj.data.len() > 1 << 20 {
            return Err(invalid("expected supported commit"));
        }
        let (mut tree, _, _, _) = decode_commit(&obj.data)?;
        let mut parts = path.split('/').peekable();
        while let Some(name) = parts.next() {
            let obj = read(self, &tree, &mut left)?;
            if obj.kind != "tree" || obj.data.len() > 1 << 20 {
                return Err(invalid("expected supported tree"));
            }
            let (_, entry) = decode_tree_modes(&obj.data, true)?
                .into_iter()
                .find(|(n, _)| n == name)
                .ok_or_else(|| invalid("path not in selected commit"))?;
            if parts.peek().is_some() {
                if entry.mode != 0o40000 {
                    return Err(invalid("expected directory"));
                }
                tree = entry.oid;
                continue;
            }
            if !matches!(entry.mode, 0o100644 | 0o100755) {
                return Err(invalid("expected regular historical file"));
            }
            let blob = read(self, &entry.oid, &mut left)?;
            if blob.kind != "blob" {
                return Err(invalid("expected verified blob"));
            }
            return Ok((entry.oid, blob.data));
        }
        Err(invalid("empty historical path"))
    }

    /// Effective ref inventory in bytewise order; no hidden partial results.
    pub fn browse_refs(&self, limit: usize) -> Result<Vec<BrowseRef>> {
        check_limit(limit)?;
        let mut refs = packed_refs::read_packed_refs(&self.git_dir)?;
        refs.retain(|k, _| NS.iter().any(|n| k.starts_with(n)));
        if refs.len() > limit {
            return Err(invalid("ref result limit exceeded"));
        }
        let mut dirs: Vec<_> = NS
            .iter()
            .map(|s| (s.trim_end_matches('/').to_owned(), 0))
            .collect();
        let mut scanned = 0;
        while let Some((name, depth)) = dirs.pop() {
            let path = self.git_dir.join(&name);
            no_symlink(&path)?;
            let entries = match fs::read_dir(path) {
                Ok(v) => v,
                Err(e) if e.kind() == io::ErrorKind::NotFound && depth == 0 => continue,
                Err(e) => return Err(e),
            };
            for entry in entries {
                scanned += 1;
                if scanned > MAX_ROWS * 2 || depth >= MAX_DEPTH {
                    return Err(invalid("ref traversal limit exceeded"));
                }
                let entry = entry?;
                let name = format!(
                    "{name}/{}",
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| invalid("invalid ref encoding"))?
                );
                name_ok(&name)?;
                if entry.file_type()?.is_dir() {
                    if refs.contains_key(&name) {
                        return Err(invalid("ref file/directory conflict"));
                    }
                    dirs.push((name, depth + 1));
                } else {
                    let oid = loose(self, &name)?.ok_or_else(|| invalid("ref disappeared"))?;
                    refs.insert(name, oid);
                    if refs.len() > limit {
                        return Err(invalid("ref result limit exceeded"));
                    }
                }
            }
        }
        let mut left = MAX_BYTES;
        refs.iter()
            .map(|(name, oid)| {
                name_ok(name)?;
                if name
                    .match_indices('/')
                    .any(|(i, _)| refs.contains_key(&name[..i]))
                {
                    return Err(invalid("ref file/directory conflict"));
                }
                let obj = read(self, oid, &mut left)?;
                if !name.starts_with("refs/tags/") && obj.kind != "commit" {
                    return Err(invalid("non-commit branch tip"));
                }
                Ok(BrowseRef {
                    name: name.clone(),
                    oid: oid.clone(),
                    kind: obj.kind,
                })
            })
            .collect()
    }

    /// Deterministic breadth-first prefix, enqueueing parents in commit header
    /// order. IDs on the boundary describe edges, not verified unseen parents.
    /// Annotated tags are inventoried but not implicitly peeled.
    pub fn browse_history(&self, selector: &str, limit: usize) -> Result<Vec<CommitEntry>> {
        self.browse_history_page(selector, limit)
            .map(|(rows, _)| rows)
    }

    /// Same BFS prefix plus a truncation flag: true iff a parent remains unvisited.
    pub fn browse_history_page(
        &self,
        selector: &str,
        limit: usize,
    ) -> Result<(Vec<CommitEntry>, bool)> {
        check_limit(limit)?;
        let id = self.browse_selector(selector)?;
        let mut todo = VecDeque::from([id.clone()]);
        let mut seen = BTreeSet::from([id]);
        let mut out = Vec::new();
        let mut left = MAX_BYTES;
        while let Some(oid) = todo.pop_front() {
            let obj = read(self, &oid, &mut left)?;
            if obj.kind != "commit" || obj.data.len() > 1 << 20 {
                return Err(invalid("expected supported commit"));
            }
            let (_, parents, author, message) = decode_commit(&obj.data)?;
            if parents.len() > 64 {
                return Err(invalid("commit parent limit"));
            }
            for parent in &parents {
                object_id(parent)?;
                if seen.insert(parent.clone()) {
                    if seen.len() > MAX_ROWS * 2 {
                        return Err(invalid("history frontier limit"));
                    }
                    todo.push_back(parent.clone());
                }
            }
            out.push(CommitEntry {
                oid,
                parents,
                author,
                message,
            });
            if out.len() == limit {
                break;
            }
        }
        Ok((out, !todo.is_empty()))
    }

    /// Recursively list verified snapshot metadata including directories.
    /// Does not inspect the index or worktree or return blob contents.
    pub fn browse_tree(&self, selector: &str, limit: usize) -> Result<Vec<BrowseTreeEntry>> {
        self.inventory_tree(selector, limit, false)
    }

    /// Historical browser inventory includes link/gitlink metadata without following either.
    /// Mutation previews retain their stricter unsupported-mode policy.
    pub fn historical_tree(&self, selector: &str, limit: usize) -> Result<Vec<BrowseTreeEntry>> {
        self.inventory_tree(selector, limit, true)
    }

    fn inventory_tree(
        &self,
        selector: &str,
        limit: usize,
        include_links: bool,
    ) -> Result<Vec<BrowseTreeEntry>> {
        check_limit(limit)?;
        let mut left = MAX_BYTES;
        let obj = read(self, &self.browse_selector(selector)?, &mut left)?;
        if obj.kind != "commit" || obj.data.len() > 1 << 20 {
            return Err(invalid("expected supported commit"));
        }
        let (root, _, _, _) = decode_commit(&obj.data)?;
        let mut todo = vec![(root, String::new(), 0)];
        let mut out = Vec::new();
        while let Some((oid, prefix, depth)) = todo.pop() {
            if depth > MAX_DEPTH {
                return Err(invalid("tree depth limit"));
            }
            let obj = read(self, &oid, &mut left)?;
            if obj.kind != "tree" || obj.data.len() > (1 << 20) {
                return Err(invalid("expected supported tree"));
            }
            for (name, e) in decode_tree_modes(&obj.data, include_links)? {
                if out.len() == limit {
                    return Err(invalid("tree result limit exceeded"));
                }
                let path = format!("{prefix}{name}");
                if path.len() > 4096 {
                    return Err(invalid("tree path limit"));
                }
                let kind = if e.mode == 0o40000 {
                    todo.push((e.oid.clone(), format!("{path}/"), depth + 1));
                    "tree"
                } else if e.mode == 0o160000 {
                    "gitlink"
                } else if e.mode == 0o120000 {
                    "symlink"
                } else {
                    if read(self, &e.oid, &mut left)?.kind != "blob" {
                        return Err(invalid("tree blob type mismatch"));
                    }
                    "blob"
                };
                out.push(BrowseTreeEntry {
                    path,
                    mode: e.mode,
                    kind: kind.into(),
                    oid: e.oid,
                });
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }
}

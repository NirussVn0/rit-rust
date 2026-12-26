//! Conservative branch creation and two-tip snapshot comparison, not a merge.
use super::*;

const MAX_CLOSURE: usize = 100_000;
const MAX_DECODED: usize = 256 << 20;
const MAX_ROWS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeRelation {
    AlreadyUpToDate,
    FastForward,
    Diverged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePreviewChange {
    pub path: String,
    pub before: Option<BrowseTreeEntry>,
    pub after: Option<BrowseTreeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePreview {
    pub head: String,
    pub target: String,
    pub relation: MergeRelation,
    /// Unknown for bare repositories or unsupported worktree status.
    pub dirty: Option<bool>,
    /// Two-tip file metadata difference, NOT a merge result/conflict prediction.
    pub changes: Vec<MergePreviewChange>,
}

impl Repository {
    /// Create exactly one new local branch. No HEAD update, checkout or index
    /// modification. The existing native CAS owns locking and re-verification.
    pub fn create_branch(&self, name: &str, selector: &str) -> Result<String> {
        check_ref(name)?;
        let tail = name
            .strip_prefix("refs/heads/")
            .ok_or_else(|| invalid("expected full branch ref"))?;
        if !name.is_ascii()
            || name.len() > 1024
            || tail.starts_with('-')
            || tail
                .split('/')
                .any(|p| p.len() > 255 || p.eq_ignore_ascii_case("HEAD"))
        {
            return Err(invalid("unsupported or reserved branch name"));
        }
        let start = self.browse_selector(selector)?;
        self.reachable_bounded(&start, MAX_CLOSURE, MAX_DECODED)?;
        // Creating the unborn current HEAD would implicitly change its meaning.
        if self.head_ref()? == name {
            return Err(invalid("cannot create current HEAD branch"));
        }
        self.cas_ref(name, None, &start)?;
        Ok(start)
    }

    /// Compare explicit verified target to current HEAD. Both complete closures
    /// are bounded. No merge-base inference, conflict claim or writes.
    pub fn merge_preview(&self, selector: &str, limit: usize) -> Result<MergePreview> {
        if !(1..=MAX_ROWS).contains(&limit) {
            return Err(invalid("merge preview limit must be 1..=4096"));
        }
        let head_name = self.head_ref()?;
        let head = self.browse_selector(&head_name)?;
        let target = self.browse_selector(selector)?;
        let h = self.reachable_bounded(&head, MAX_CLOSURE, MAX_DECODED)?;
        let t = self.reachable_bounded(&target, MAX_CLOSURE, MAX_DECODED)?;
        // Closure contains typed commit/tree/blob edges; exact verified hashes
        // identify one object, so commit membership implies ancestry.
        let relation = if h.binary_search(&target).is_ok() {
            MergeRelation::AlreadyUpToDate
        } else if t.binary_search(&head).is_ok() {
            MergeRelation::FastForward
        } else {
            MergeRelation::Diverged
        };
        let files = |oid: &str| -> Result<BTreeMap<String, BrowseTreeEntry>> {
            Ok(self
                .browse_tree(oid, MAX_ROWS)?
                .into_iter()
                .filter(|e| e.kind == "blob")
                .map(|e| (e.path.clone(), e))
                .collect())
        };
        let before = files(&head)?;
        let after = files(&target)?;
        let paths: BTreeSet<_> = before.keys().chain(after.keys()).collect();
        let mut changes = Vec::new();
        for path in paths {
            if before.get(path) != after.get(path) {
                if changes.len() == limit {
                    return Err(invalid("merge preview row limit exceeded"));
                }
                changes.push(MergePreviewChange {
                    path: path.clone(),
                    before: before.get(path).cloned(),
                    after: after.get(path).cloned(),
                });
            }
        }
        let dirty = self.status().ok().map(|v| !v.is_empty());
        // Never silently report a status derived from a different HEAD.
        if self.head_ref()? != head_name
            || self.browse_selector(&head_name)? != head
            || self.browse_selector(selector)? != target
        {
            return Err(invalid("ref changed during preview"));
        }
        Ok(MergePreview {
            head,
            target,
            relation,
            dirty,
            changes,
        })
    }
}

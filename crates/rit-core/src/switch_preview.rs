//! Read-only conservative checkout inspection. Never authorizes mutation.
use super::*;

#[derive(Debug, Clone)]
pub struct SwitchPreview {
    pub source_ref: String,
    pub target_ref: String,
    pub source_oid: String,
    pub target_oid: String,
    pub changed_paths: Vec<String>,
    pub blockers: Vec<String>,
}

impl Repository {
    pub fn switch_preview(&self, target: &str) -> Result<SwitchPreview> {
        let wd = self.worktree()?;
        let index_before = self.index_fingerprint()?;
        let source_ref = self.head_ref()?;
        for name in [&source_ref[..], target] {
            check_ref(name)?;
            if !name.starts_with("refs/heads/") {
                return Err(invalid("switch preview requires exact local branch refs"));
            }
        }
        let source_oid = self.browse_selector(&source_ref)?;
        let target_oid = self.browse_selector(target)?;
        let before = self.browse_tree(&source_oid, 4096)?;
        let after = self.browse_tree(&target_oid, 4096)?;
        let files = |rows: Vec<BrowseTreeEntry>| {
            rows.into_iter()
                .filter(|r| r.kind == "blob")
                .map(|r| (r.path.clone(), r))
                .collect::<BTreeMap<_, _>>()
        };
        let mut blockers = BTreeSet::new();
        let mut folds = BTreeMap::new();
        for e in before.iter().chain(&after) {
            if !e.path.is_ascii() || !matches!(e.mode, 0o40000 | 0o100644 | 0o100755) {
                blockers.insert(format!("unsupported path or mode: {}", e.path));
            }
            if folds
                .insert(e.path.to_ascii_lowercase(), &e.path)
                .is_some_and(|v| v != &e.path)
            {
                blockers.insert(format!("case alias: {}", e.path));
            }
        }
        let before = files(before);
        let after = files(after);
        let paths: BTreeSet<_> = before.keys().chain(after.keys()).cloned().collect();
        let changed_paths: Vec<_> = paths
            .into_iter()
            .filter(|p| before.get(p) != after.get(p))
            .collect();
        // Even ignored files must not be overwritten. Inspect each component
        // without following a symlink. Directory/file transitions are held.
        let mut seen_dirs = BTreeMap::new();
        let mut budget = 65536usize;
        for p in changed_paths.iter().filter(|p| after.contains_key(*p)) {
            let mut dir = wd.to_path_buf();
            for part in p.split('/') {
                if !seen_dirs.contains_key(&dir) {
                    let mut names: BTreeMap<String, Vec<std::ffi::OsString>> = BTreeMap::new();
                    for entry in fs::read_dir(&dir)? {
                        budget = budget
                            .checked_sub(1)
                            .ok_or_else(|| invalid("directory inspection budget exceeded"))?;
                        let name = entry?.file_name();
                        names
                            .entry(name.to_string_lossy().to_ascii_lowercase())
                            .or_default()
                            .push(name);
                    }
                    seen_dirs.insert(dir.clone(), names);
                }
                if seen_dirs[&dir]
                    .get(&part.to_ascii_lowercase())
                    .is_some_and(|v| v.iter().any(|s| s != part))
                {
                    blockers.insert(format!("worktree case alias: {p}"));
                    break;
                }
                dir.push(part);
                let m = match fs::symlink_metadata(&dir) {
                    Ok(v) => v,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                    Err(e) => return Err(e),
                };
                if m.is_symlink()
                    || (dir == wd.join(p) && (!before.contains_key(p) || !m.is_file()))
                    || (dir != wd.join(p) && !m.is_dir())
                {
                    blockers.insert(format!("occupied destination: {p}"));
                    break;
                }
            }
        }
        for s in self.status()? {
            blockers.insert(format!("local change: {}", s.path));
        }
        if self.index_fingerprint()? != index_before
            || self.head_ref()? != source_ref
            || self.browse_selector(&source_ref)? != source_oid
            || self.browse_selector(target)? != target_oid
        {
            return Err(invalid("index or branch changed during inspection"));
        }
        Ok(SwitchPreview {
            source_ref,
            target_ref: target.to_string(),
            source_oid,
            target_oid,
            changed_paths,
            blockers: blockers.into_iter().collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    #[test]
    fn exact_preview_refuses_collisions_and_preserves_index_and_head() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .current_dir(wd)
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid"
                ])
                .args(args)
                .output()
                .unwrap()
                .status
                .success())
        };
        git(&["init", "-b", "main"]);
        fs::write(wd.join("base"), "base").unwrap();
        fs::write(wd.join(".gitignore"), "Other\n").unwrap();
        git(&["add", "base", ".gitignore"]);
        git(&["commit", "-m", "base"]);
        git(&["switch", "-c", "other"]);
        fs::write(wd.join("Other"), "new").unwrap();
        git(&["add", "-f", "Other"]);
        git(&["commit", "-m", "target"]);
        git(&["switch", "main"]);
        let r = Repository::open(wd).unwrap();
        let target = "refs/heads/other";
        assert!(r.switch_preview("other").is_err());
        assert!(r.switch_preview(target).unwrap().blockers.is_empty());
        fs::write(wd.join("Other"), "keep").unwrap();
        fs::write(wd.join("base"), "mine").unwrap();
        git(&["add", "base"]);
        let index = r.index_fingerprint().unwrap();
        let tip = r.head_tip().unwrap();
        let p = r.switch_preview(target).unwrap();
        assert!(p
            .blockers
            .iter()
            .any(|s| s == "occupied destination: Other"));
        assert!(p.blockers.iter().any(|s| s == "local change: base"));
        assert_eq!(r.index_fingerprint().unwrap(), index);
        assert_eq!(r.head_tip().unwrap(), tip);
        assert_eq!(fs::read(wd.join("Other")).unwrap(), b"keep");
        fs::rename(wd.join("Other"), wd.join("other")).unwrap();
        assert!(r
            .switch_preview(target)
            .unwrap()
            .blockers
            .iter()
            .any(|s| s.contains("worktree case alias")));
        #[cfg(unix)]
        {
            fs::remove_file(wd.join("other")).unwrap();
            std::os::unix::fs::symlink(wd.join("base"), wd.join("Other")).unwrap();
            assert!(!r.switch_preview(target).unwrap().blockers.is_empty());
            assert_eq!(fs::read(wd.join("base")).unwrap(), b"mine");
        }
    }
}

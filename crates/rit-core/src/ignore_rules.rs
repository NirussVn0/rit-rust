//! Project-local ignore rules only. Use a maintained Git-style glob parser;
//! own directory traversal so ignored parents are never scanned or re-included
//! by a descendant pattern. No global/user excludes, no symlink traversal.
use super::*;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

const MAX_RULE_FILE: usize = 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 128;

fn read_rules(base: &Path, file: &Path) -> Result<Option<Gitignore>> {
    let m = match fs::symlink_metadata(file) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // Git does not read a worktree symlink as a .gitignore file. Also never
    // read a linked local exclude file.
    if m.file_type().is_symlink() {
        return Ok(None);
    }
    if !m.is_file() {
        return Err(invalid("ignore rules must be a regular file"));
    }
    no_symlink(file)?;
    let bytes = read_small(file, MAX_RULE_FILE)?;
    let text =
        std::str::from_utf8(&bytes).map_err(|_| invalid("unsupported non-UTF-8 ignore rules"))?;
    let mut builder = GitignoreBuilder::new(base);
    for line in text.strip_prefix('\u{feff}').unwrap_or(text).lines() {
        builder
            .add_line(Some(file.to_path_buf()), line)
            .map_err(|e| invalid(format!("invalid ignore rule: {e}")))?;
    }
    let rules = builder
        .build()
        .map_err(|e| invalid(format!("cannot compile ignore rules: {e}")))?;
    Ok(Some(rules))
}

fn push_rules(layers: &mut Vec<Gitignore>, base: &Path, file: &Path) -> Result<()> {
    if let Some(rules) = read_rules(base, file)? {
        if !rules.is_empty() {
            layers.push(rules);
        }
    }
    Ok(())
}

fn ignored(layers: &[Gitignore], path: &Path, is_dir: bool) -> bool {
    for rules in layers.iter().rev() {
        let matched = rules.matched(path, is_dir);
        if matched.is_ignore() {
            return true;
        }
        if matched.is_whitelist() {
            return false;
        }
    }
    false
}

fn root_layers(repo: &Repository) -> Result<Vec<Gitignore>> {
    let wd = repo.worktree()?;
    let mut layers = Vec::new();
    let exclude = repo.git_dir.join("info/exclude");
    no_symlink(exclude.parent().unwrap())?;
    push_rules(&mut layers, wd, &exclude)?;
    push_rules(&mut layers, wd, &wd.join(".gitignore"))?;
    Ok(layers)
}

/// Check an explicit untracked file for project-local exclusions without
/// walking sibling directories. Parent ignores take precedence over a later
/// negation of a child file, as in Git.
pub(super) fn ignored_untracked(repo: &Repository, name: &str) -> Result<bool> {
    safe_path(name)?;
    let wd = repo.worktree()?;
    let mut layers = root_layers(repo)?;
    let mut path = wd.to_owned();
    let mut parts = name.split('/').peekable();
    let mut depth = 0;
    while let Some(part) = parts.next() {
        path.push(part);
        let dir = parts.peek().is_some();
        if ignored(&layers, &path, dir) {
            return Ok(true);
        }
        if dir {
            depth += 1;
            if depth > MAX_SCAN_DEPTH {
                return Err(invalid("ignore directory depth limit"));
            }
            no_symlink(&path)?;
            push_rules(&mut layers, &path, &path.join(".gitignore"))?;
        }
    }
    Ok(false)
}

/// Unignored regular entries and symlinks (as names only). Tracked entries are
/// unioned separately by the caller so ignore rules never hide tracked changes.
pub(super) fn unignored_paths(repo: &Repository) -> Result<BTreeSet<String>> {
    let wd = repo.worktree()?;
    let mut out = BTreeSet::new();
    let mut layers = root_layers(repo)?;
    scan(wd, wd, &mut layers, &mut out, 0)?;
    Ok(out)
}
fn scan(
    root: &Path,
    dir: &Path,
    layers: &mut Vec<Gitignore>,
    out: &mut BTreeSet<String>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_SCAN_DEPTH {
        return Err(invalid("ignore directory depth limit"));
    }
    no_symlink(dir)?;
    for child in fs::read_dir(dir)? {
        let child = child?;
        let path = child.path();
        if child
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(".git")
        {
            continue;
        }
        let ty = child.file_type()?;
        if ignored(layers, &path, ty.is_dir()) {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| invalid("path outside worktree"))?
            .to_str()
            .ok_or_else(|| invalid("unsupported path encoding"))?;
        safe_path(relative)?;
        if ty.is_dir() {
            let saved = layers.len();
            push_rules(layers, &path, &path.join(".gitignore"))?;
            let result = scan(root, &path, layers, out, depth + 1);
            layers.truncate(saved);
            result?;
        } else {
            out.insert(relative.to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    fn git(wd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(wd)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "a@b")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "a@b")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
    fn write(wd: &Path, name: &str, value: &[u8]) {
        let p = wd.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, value).unwrap();
    }
    #[test]
    fn actual_git_porcelain_nesting_negation_and_tracked_ignored() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        git(wd, &["init", "-q", "-b", "main"]);
        write(wd, "build/tracked", b"base");
        write(wd, "build/clean", b"same");
        write(
            wd,
            ".gitignore",
            b"build/\n!build/keep\n*.log\n!visible.log\n/root-only\nfoo/**/junk\n",
        );
        write(wd, "nested/.gitignore", b"!keep.log\n/local-only\n");
        git(
            wd,
            &[
                "add",
                "-f",
                "build/tracked",
                "build/clean",
                ".gitignore",
                "nested/.gitignore",
            ],
        );
        git(wd, &["commit", "-qm", "base"]);
        fs::write(wd.join(".git/info/exclude"), b"/excluded\n").unwrap();
        for p in [
            "build/keep",
            "build/other",
            "hidden.log",
            "visible.log",
            "root-only",
            "nested/root-only",
            "nested/keep.log",
            "nested/hide.log",
            "nested/local-only",
            "excluded",
            "nested/excluded",
            ".hidden",
            "foo/a/b/junk",
            "foo/a/b/good",
        ] {
            write(wd, p, b"x");
        }
        write(wd, "build/tracked", b"edited");
        let repo = Repository::open(wd).unwrap();
        let actual: BTreeSet<_> = repo
            .status()
            .unwrap()
            .into_iter()
            .map(|e| {
                let staged = if e.unstaged == '?' { '?' } else { e.staged };
                format!("{staged}{} {}", e.unstaged, e.path)
            })
            .collect();
        let expected: BTreeSet<_> = git(wd, &["status", "--porcelain", "-uall"])
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(actual, expected);
        let tree = repo.tree_status().unwrap();
        assert!(tree
            .iter()
            .any(|e| e.path == "build/clean" && e.staged == ' ' && e.unstaged == ' '));
        assert!(tree
            .iter()
            .any(|e| e.path == "build/tracked" && e.unstaged == 'M'));
        let before = fs::read(repo.git_dir.join("index")).unwrap();
        for name in [
            "build/keep",
            "hidden.log",
            "nested/local-only",
            "excluded",
            "foo/a/b/junk",
        ] {
            assert!(
                repo.add(Path::new(name)).is_err(),
                "accepted ignored {name}"
            );
            assert_eq!(fs::read(repo.git_dir.join("index")).unwrap(), before);
        }
        repo.add(Path::new("build/tracked")).unwrap();
        repo.add(Path::new("nested/keep.log")).unwrap();
        repo.add(Path::new(".hidden")).unwrap();
        assert_eq!(git(wd, &["show", ":build/tracked"]), "edited");
        assert_eq!(git(wd, &["show", ":nested/keep.log"]), "x");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_rules_and_entries_never_followed() {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo = Repository::init(d.path(), false).unwrap();
        write(outside.path(), "outside-rules", b"visible\n");
        write(outside.path(), "never-scan", b"sensitive");
        symlink(
            outside.path().join("outside-rules"),
            d.path().join(".gitignore"),
        )
        .unwrap();
        symlink(outside.path(), d.path().join("ext")).unwrap();
        write(d.path(), "visible", b"visible");
        let names: BTreeSet<_> = repo.status().unwrap().into_iter().map(|e| e.path).collect();
        assert!(names.contains("visible"));
        assert!(names.contains("ext"));
        assert!(!names.iter().any(|n| n.contains("never-scan")));
        assert!(repo.add(Path::new("ext/never-scan")).is_err());
    }
    #[test]
    fn parent_pruning_does_not_read_nested_rules() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        let repo = Repository::init(wd, false).unwrap();
        write(wd, ".gitignore", b"ignored/\n!ignored/keep\n");
        write(wd, "ignored/.gitignore", b"!keep\n");
        write(wd, "ignored/keep", b"no");
        assert!(!unignored_paths(&repo).unwrap().contains("ignored/keep"));
        assert!(ignored_untracked(&repo, "ignored/keep").unwrap());
    }
}

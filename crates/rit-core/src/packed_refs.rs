//! Read-only parser for Git's SHA-1 files-backend packed-refs snapshot.
//! Loose ref lookup and writer locking are owned by Repository.
use super::*;

const MAX_PACKED_REFS: usize = 16 * 1024 * 1024;

pub(super) fn read_packed_refs(git_dir: &Path) -> Result<BTreeMap<String, String>> {
    let path = git_dir.join("packed-refs");
    no_symlink(&path)?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    if !metadata.is_file() {
        return Err(invalid("packed-refs is not a regular file"));
    }
    if metadata.len() > MAX_PACKED_REFS as u64 {
        return Err(invalid("packed-refs exceeds supported 16 MiB limit"));
    }
    parse_packed_refs(&read_small(&path, MAX_PACKED_REFS)?)
}

fn packed_oid(s: &str) -> Result<()> {
    oid_bytes(s)?;
    if s.bytes().all(|b| b == b'0') {
        return Err(invalid("zero OID in packed-refs"));
    }
    Ok(())
}

fn valid_packed_name(name: &str) -> Result<()> {
    if !name.starts_with("refs/") || !name.is_ascii() || name.len() <= 5 {
        return Err(invalid("unsupported packed-ref name"));
    }
    safe_path(name)?;
    if name.contains("..")
        || name.contains("@{")
        || name
            .chars()
            .any(|c| matches!(c, ' ' | '~' | '^' | '?' | '*' | '['))
        || name
            .split('/')
            .any(|c| c.starts_with('.') || c.ends_with(".lock"))
    {
        return Err(invalid("invalid packed-ref name"));
    }
    Ok(())
}

fn parse_packed_refs(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    if !bytes.is_ascii() || (!bytes.is_empty() && !bytes.ends_with(b"\n")) {
        return Err(invalid("unsupported packed-refs encoding or missing LF"));
    }
    let contents = std::str::from_utf8(bytes).map_err(|_| invalid("invalid packed-refs"))?;
    let mut refs = BTreeMap::new();
    let mut sorted = false;
    let mut header_seen = false;
    let mut peeled_allowed = false;
    let mut prev_name = "";
    for line in contents.split_terminator('\n') {
        if line.chars().any(char::is_control) {
            return Err(invalid("control character in packed-refs"));
        }
        if let Some(comment) = line.strip_prefix('#') {
            // Only comment/header records are ignored. A peeled record must be
            // immediately adjacent to its unpeeled entry.
            if let Some(traits) = comment.strip_prefix(" pack-refs with:") {
                if header_seen || !refs.is_empty() {
                    return Err(invalid("misplaced or duplicate packed-refs header"));
                }
                header_seen = true;
                for item in traits.split_ascii_whitespace() {
                    match item {
                        "peeled" | "fully-peeled" => {}
                        "sorted" => sorted = true,
                        _ => return Err(invalid("unsupported packed-refs trait")),
                    }
                }
            }
            peeled_allowed = false;
            continue;
        }
        if let Some(oid) = line.strip_prefix('^') {
            if !peeled_allowed {
                return Err(invalid("orphan or duplicate peeled packed-ref"));
            }
            packed_oid(oid)?;
            peeled_allowed = false;
            continue;
        }
        let (oid, name) = line
            .split_once(' ')
            .ok_or_else(|| invalid("malformed packed-ref record"))?;
        packed_oid(oid)?;
        valid_packed_name(name)?;
        if sorted && name <= prev_name {
            return Err(invalid("unsorted packed-refs with sorted trait"));
        }
        prev_name = name;
        if refs.insert(name.to_owned(), oid.to_owned()).is_some() {
            return Err(invalid("duplicate packed-ref name"));
        }
        peeled_allowed = true;
    }
    // Git's files backend cannot hold both a ref file and a directory at the
    // same logical name, even when packed.
    for name in refs.keys() {
        for (i, _) in name.match_indices('/') {
            if refs.contains_key(&name[..i]) {
                return Err(invalid("conflicting packed-ref names"));
            }
        }
    }
    Ok(refs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";

    fn parse(s: &str) -> Result<BTreeMap<String, String>> {
        parse_packed_refs(s.as_bytes())
    }

    #[test]
    fn valid_sorted_peeled_and_legacy_unsorted() {
        let refs = parse(&format!(
            "# pack-refs with: peeled fully-peeled sorted \n{A} refs/heads/main\n{B} refs/tags/v1\n^{A}\n"
        )).unwrap();
        assert_eq!(refs["refs/heads/main"], A);
        assert_eq!(refs["refs/tags/v1"], B);
        assert_eq!(refs.len(), 2);
        let legacy = parse(&format!("{B} refs/tags/v1\n^{A}\n{A} refs/heads/main\n")).unwrap();
        assert_eq!(legacy, refs);
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn malformed_records_fail_closed() {
        let invalid = [
            format!("{A} refs/heads/main"),
            format!("{A} refs/heads/main\r\n"),
            format!("{A} refs/heads/main\n{B} refs/heads/main\n"),
            format!("{A} refs/heads/main\n{B} refs/heads/main/x\n"),
            format!("# pack-refs with: sorted \n{B} refs/tags/t\n{A} refs/heads/main\n"),
            format!("^{A}\n"),
            format!("{B} refs/tags/v1\n^{A}\n^{A}\n"),
            format!("{B} refs/tags/v1\n# comment\n^{A}\n"),
            format!("{A} refs/heads/../x\n"),
            format!("{A} refs/heads/x.lock\n"),
            format!("{A} refs/heads/é\n"),
            format!("{A}  refs/heads/main\n"),
            format!("{A} refs/heads/main \n"),
            format!("{A} refs/heads/main\n# pack-refs with: sorted\n"),
            format!("{} refs/heads/main\n", "0".repeat(40)),
            "# pack-refs with: unknown \n".to_owned(),
            "\n".to_owned(),
        ];
        for input in invalid {
            assert!(parse(&input).is_err(), "unexpected parse: {input:?}");
        }
    }

    #[test]
    fn real_git_packed_branches_annotated_tag_and_missing_file() {
        fn git(dir: &Path, args: &[&str]) -> String {
            let result = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stdout).unwrap()
        }
        let dir = tempfile::tempdir().unwrap();
        let wd = dir.path();
        git(wd, &["init", "-q", "-b", "main"]);
        assert!(read_packed_refs(&wd.join(".git")).unwrap().is_empty());
        fs::write(wd.join("f"), "test").unwrap();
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
                "first",
            ],
        );
        git(wd, &["branch", "feature/x"]);
        git(
            wd,
            &[
                "-c",
                "user.name=A",
                "-c",
                "user.email=a@b",
                "tag",
                "-am",
                "annotated",
                "v1",
            ],
        );
        git(wd, &["tag", "light"]);
        git(wd, &["pack-refs", "--all"]);
        let packed = read_packed_refs(&wd.join(".git")).unwrap();
        assert_eq!(packed.len(), 4);
        assert_eq!(
            packed["refs/heads/main"],
            git(wd, &["rev-parse", "main"]).trim()
        );
        assert_eq!(packed["refs/heads/feature/x"], packed["refs/heads/main"]);
        assert_eq!(packed["refs/tags/light"], packed["refs/heads/main"]);
        assert_eq!(packed["refs/tags/v1"], git(wd, &["rev-parse", "v1"]).trim());
        assert_ne!(packed["refs/tags/v1"], packed["refs/heads/main"]);
        git(wd, &["fsck", "--strict"]);
    }

    #[cfg(unix)]
    #[test]
    fn packed_refs_symlink_and_oversized_refused() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("target");
        fs::write(&target, b"").unwrap();
        let packed = d.path().join("packed-refs");
        std::os::unix::fs::symlink(&target, &packed).unwrap();
        assert!(read_packed_refs(d.path()).is_err());
        fs::remove_file(&packed).unwrap();
        File::create(&packed)
            .unwrap()
            .set_len(MAX_PACKED_REFS as u64 + 1)
            .unwrap();
        assert!(read_packed_refs(d.path()).is_err());
    }
}

#[cfg(test)]
mod repository_tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let result = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    }

    #[test]
    fn stock_packed_refs_then_loose_native_commit() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        git(wd, &["init", "-q", "-b", "main"]);
        fs::write(wd.join("f"), "first\n").unwrap();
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
        git(wd, &["pack-refs", "--all"]);
        let repo = Repository::open(wd).unwrap();
        let old = git(wd, &["rev-parse", "HEAD"]).trim().to_owned();
        assert_eq!(repo.head_tip().unwrap(), Some(old.clone()));
        assert!(!repo.git_dir.join("refs/heads/main").exists());
        let packed = fs::read(repo.git_dir.join("packed-refs")).unwrap();
        fs::write(wd.join("f"), "second\n").unwrap();
        repo.add(Path::new("f")).unwrap();
        // Simulate foreign writer holding the packed-ref lock: commit must fail.
        let lock = repo.git_dir.join("packed-refs.lock");
        fs::write(&lock, "other owner").unwrap();
        assert!(repo.commit("blocked", "A", "a@b").is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"other owner");
        assert_eq!(repo.head_tip().unwrap(), Some(old.clone()));
        fs::remove_file(&lock).unwrap();
        let new = repo.commit("native", "A", "a@b").unwrap();
        assert_ne!(old, new);
        assert_eq!(repo.head_tip().unwrap(), Some(new.clone()));
        assert_eq!(git(wd, &["rev-parse", "HEAD"]).trim(), new);
        assert_eq!(git(wd, &["show", "HEAD:f"]), "second\n");
        assert_eq!(fs::read(repo.git_dir.join("packed-refs")).unwrap(), packed);
        assert_eq!(
            fs::read_to_string(repo.git_dir.join("refs/heads/main")).unwrap(),
            format!("{new}\n")
        );
        assert!(!lock.exists());
        assert!(repo.cas_ref("refs/heads/main/child", None, &new).is_err());
        assert_eq!(repo.head_tip().unwrap(), Some(new));
        git(wd, &["fsck", "--strict"]);
    }
}

//! Isolated single-writer crash proof. Fixed paths and trusted test-owned directory only.
#![cfg(unix)]
use std::{fs, io::Write, path::Path, process::Command};
const PATHS: [&str; 3] = ["file", ".git/index", ".git/HEAD"];
fn sync(p: &Path) {
    fs::File::open(p).unwrap().sync_all().unwrap();
}
fn recover(d: &Path, stop: usize) -> Result<(), &'static str> {
    if fs::read(d.join("intent")).unwrap() != b"fixed-main-to-next-v1" {
        return Err("unknown intent");
    }
    for (i, p) in PATHS.iter().enumerate() {
        if !fs::symlink_metadata(d.join(p)).is_ok_and(|m| m.is_file()) {
            return Err("unknown type");
        }
        let cur = fs::read(d.join(p)).unwrap();
        if cur != fs::read(d.join(format!("old{i}"))).unwrap()
            && cur != fs::read(d.join(format!("new{i}"))).unwrap()
        {
            return Err("unknown bytes");
        }
    }
    for (i, p) in PATHS.iter().enumerate() {
        let dst = d.join(p);
        let new = fs::read(d.join(format!("new{i}"))).unwrap();
        if fs::read(&dst).unwrap() != new {
            let mut tmp = tempfile::NamedTempFile::new_in(dst.parent().unwrap()).unwrap();
            tmp.write_all(&new).unwrap();
            tmp.as_file().sync_all().unwrap();
            tmp.persist(&dst).unwrap();
            sync(dst.parent().unwrap());
        }
        if i == stop {
            std::process::abort()
        }
    }
    Ok(())
}
#[test]
fn worker() {
    if let (Ok(d), Ok(i)) = (
        std::env::var("RIT_TEST_JOURNAL_DIR"),
        std::env::var("RIT_TEST_JOURNAL_STOP"),
    ) {
        assert!(Path::new(&d).join("intent").is_file());
        recover(Path::new(&d), i.parse().unwrap()).unwrap();
    }
}
#[test]
fn restart_at_each_publication() {
    for stop in 0..3 {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=f@example.invalid"
                ])
                .args(args)
                .current_dir(d)
                .output()
                .unwrap()
                .status
                .success())
        };
        git(&["init", "-b", "main"]);
        fs::write(d.join("file"), b"old").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-m", "old"]);
        git(&["switch", "-c", "next"]);
        fs::write(d.join("file"), b"new").unwrap();
        git(&["commit", "-am", "new"]);
        for (i, p) in PATHS.iter().enumerate() {
            fs::copy(d.join(p), d.join(format!("new{i}"))).unwrap();
            sync(&d.join(format!("new{i}")));
        }
        git(&["switch", "main"]);
        for (i, p) in PATHS.iter().enumerate() {
            fs::copy(d.join(p), d.join(format!("old{i}"))).unwrap();
            sync(&d.join(format!("old{i}")));
        }
        fs::write(d.join("intent"), b"fixed-main-to-next-v1").unwrap();
        sync(&d.join("intent"));
        sync(d);
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "worker"])
                .current_dir(d)
                .env("RIT_TEST_JOURNAL_DIR", d)
                .env("RIT_TEST_JOURNAL_STOP", stop.to_string())
                .output()
                .unwrap()
                .status
                .signal(),
            Some(6)
        );
        for (i, p) in PATHS.iter().enumerate() {
            let image = if i <= stop { "new" } else { "old" };
            assert_eq!(
                fs::read(d.join(p)).unwrap(),
                fs::read(d.join(format!("{image}{i}"))).unwrap()
            );
        }
        fs::write(d.join("file"), b"human").unwrap();
        assert_eq!(recover(d, 99), Err("unknown bytes"));
        assert_eq!(fs::read(d.join("file")).unwrap(), b"human");
        fs::write(d.join("file"), b"new").unwrap();
        assert!(Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "worker"])
            .current_dir(d)
            .env("RIT_TEST_JOURNAL_DIR", d)
            .env("RIT_TEST_JOURNAL_STOP", "99")
            .output()
            .unwrap()
            .status
            .success());
        recover(d, 99).unwrap();
        for (i, p) in PATHS.iter().enumerate() {
            assert_eq!(
                fs::read(d.join(p)).unwrap(),
                fs::read(d.join(format!("new{i}"))).unwrap()
            );
        }
        git(&["diff", "--exit-code", "HEAD", "--", "file"]);
        git(&["fsck", "--strict"]);
    }
}

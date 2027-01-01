// First-run setup only. The normal repository and machine-readable CLI paths
// never read or change the user's shell settings.
use anyhow::{bail, Result};
use std::io::{self, IsTerminal};

pub fn maybe_first_launch() -> Result<bool> {
    if std::env::args_os().len() != 1 || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(false);
    }
    #[cfg(target_os = "linux")]
    {
        linux::first_launch()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(false)
    }
}

pub fn run(status: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::run(status)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = status;
        bail!("Git command setup currently supports Linux Bash and Zsh only")
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use anyhow::{ensure, Context};
    use std::{
        env,
        fs::{self, File, Metadata, OpenOptions},
        io::{Read, Write},
        os::fd::AsRawFd,
        os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        path::{Path, PathBuf},
        process::Command,
    };
    use tempfile::NamedTempFile;

    const START: &str = "# >>> RIT managed Git mode v1 >>>";
    const END: &str = "# <<< RIT managed Git mode v1 <<<";
    const LIMIT: u64 = 1024 * 1024;

    fn uid() -> u32 {
        // SAFETY: geteuid takes no pointers and has no side effects.
        unsafe { libc::geteuid() }
    }

    fn safe_dir(path: &Path, create: bool) -> Result<bool> {
        if create {
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e).context("create RIT settings directory"),
            }
        }
        let m = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).context("inspect settings directory"),
        };
        ensure!(
            m.is_dir() && !m.file_type().is_symlink() && m.uid() == uid() && m.mode() & 0o022 == 0,
            "refusing unsafe, symlinked or shared settings directory: {}",
            path.display()
        );
        Ok(true)
    }

    struct ContextPaths {
        home: PathBuf,
        settings: PathBuf,
        state: PathBuf,
    }

    fn paths() -> Result<ContextPaths> {
        ensure!(uid() != 0, "run RIT setup as your regular user, not root");
        let home = PathBuf::from(env::var_os("HOME").context("HOME is not set")?);
        ensure!(
            home.is_absolute() && safe_dir(&home, false)?,
            "HOME must be a safe absolute directory"
        );
        let settings = home.join(".config").join("rit");
        Ok(ContextPaths {
            home,
            state: settings.join("git-mode-v1"),
            settings,
        })
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Snapshot {
        bytes: Vec<u8>,
        dev: u64,
        ino: u64,
        mode: u32,
        mtime: i64,
        mtime_nsec: i64,
        has_xattrs: bool,
    }

    fn check_file(m: &Metadata, private: bool) -> Result<()> {
        ensure!(
            m.is_file()
                && m.uid() == uid()
                && m.nlink() == 1
                && m.mode() & 0o7022 == 0
                && (!private || m.mode() & 0o077 == 0),
            "refusing unsafe file (ownership, permissions, type or hard links)"
        );
        Ok(())
    }

    fn snapshot(path: &Path, private: bool) -> Result<Option<Snapshot>> {
        let f = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("inspect {}", path.display())),
        };
        let m = f.metadata()?;
        check_file(&m, private)?;
        // SAFETY: valid borrowed descriptor; null buffer with zero length
        // requests only the size of the attribute-name list.
        let attrs = unsafe { libc::flistxattr(f.as_raw_fd(), std::ptr::null_mut(), 0) };
        if attrs < 0 {
            let error = io::Error::last_os_error();
            ensure!(
                error.raw_os_error() == Some(libc::ENOTSUP),
                "cannot inspect file metadata"
            );
        }
        let mut bytes = Vec::new();
        f.take(LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= LIMIT, "setup file exceeds size limit");
        Ok(Some(Snapshot {
            bytes,
            dev: m.dev(),
            ino: m.ino(),
            mode: m.mode(),
            mtime: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            has_xattrs: attrs > 0,
        }))
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Choice {
        Enabled,
        Disabled,
    }

    fn state(p: &ContextPaths) -> Result<(Option<Choice>, Option<Snapshot>)> {
        if !safe_dir(&p.home.join(".config"), false)? || !safe_dir(&p.settings, false)? {
            return Ok((None, None));
        }
        let before = snapshot(&p.state, true)?;
        let choice = match before.as_ref().map(|x| x.bytes.as_slice()) {
            None => None,
            Some(b"enabled\n") => Some(Choice::Enabled),
            Some(b"disabled\n") => Some(Choice::Disabled),
            _ => bail!("unknown RIT Git mode settings; refusing to overwrite"),
        };
        Ok((choice, before))
    }

    fn replace(
        path: &Path,
        before: &Option<Snapshot>,
        bytes: &[u8],
        private: bool,
        shell: Option<&str>,
    ) -> Result<()> {
        let parent = path.parent().context("missing parent")?;
        let mut temp = NamedTempFile::new_in(parent)?;
        if let Some(old) = before {
            ensure!(
                !old.has_xattrs,
                "refusing to replace a file with extended attributes or ACLs; use manual setup"
            );
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(old.mode & 0o777))?;
        }
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        if let Some(shell) = shell {
            let output = Command::new(shell)
                .env_clear()
                .args(if shell.ends_with("zsh") {
                    &["-f", "-n"][..]
                } else {
                    &["--noprofile", "--norc", "-n"][..]
                })
                .arg(temp.path())
                .output()?;
            ensure!(
                output.status.success(),
                "generated startup file does not pass shell syntax validation"
            );
        }
        ensure!(
            snapshot(path, private)? == *before,
            "settings changed while setup was open; retry"
        );
        if before.is_some() {
            temp.persist(path).map_err(|e| e.error)?;
        } else {
            temp.persist_noclobber(path).map_err(|e| e.error)?;
        }
        Ok(())
    }

    fn quote(path: &Path) -> Result<String> {
        let s = path.to_str().context("setup requires UTF-8 paths")?;
        ensure!(
            !s.chars().any(char::is_control),
            "unsafe control characters in setup path"
        );
        Ok(format!("'{}'", s.replace('\'', "'\\''")))
    }

    fn helper() -> Result<PathBuf> {
        let exe = env::current_exe()?;
        let prefix = exe
            .parent()
            .and_then(Path::parent)
            .context("not an installed RIT binary")?;
        let h = prefix.join("share/rit/git-mode.sh");
        let m = fs::symlink_metadata(&h)
            .context("Git mode helper missing; use install.sh or the Arch package")?;
        ensure!(
            m.is_file()
                && !m.file_type().is_symlink()
                && (m.uid() == uid() || m.uid() == 0)
                && m.mode() & 0o022 == 0,
            "untrusted Git mode helper"
        );
        Ok(h)
    }

    struct Startup {
        path: PathBuf,
        shell: &'static str,
        block: String,
        before: Option<Snapshot>,
    }

    fn startup(p: &ContextPaths) -> Result<Startup> {
        let shell = env::var_os("SHELL").unwrap_or_default();
        let name = Path::new(&shell)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let (rc, runner) = match name {
            "bash" => (".bashrc", "/usr/bin/bash"),
            "zsh" => {
                ensure!(
                    env::var_os("ZDOTDIR").is_none_or(|d| Path::new(&d) == p.home),
                    "custom ZDOTDIR: use the manual shell helper instead"
                );
                (".zshrc", "/usr/bin/zsh")
            }
            _ => bail!(
                "first-run Git mode supports Bash and Zsh; use SHELL for the intended login shell"
            ),
        };
        let path = p.home.join(rc);
        let state = quote(&p.state)?;
        let helper = quote(&helper()?)?;
        let block = format!(
            "{START}\ncase $- in\n  *i*)\n    if [ -r {state} ] && [ \"$(command cat -- {state})\" = enabled ] && [ -r {helper} ]; then\n      . {helper}\n      rit_git_enable || :\n    fi ;;\nesac\n{END}\n"
        );
        let before = snapshot(&path, false)?;
        if let Some(file) = &before {
            let text = std::str::from_utf8(&file.bytes).context("startup file is not UTF-8")?;
            let marker_count = text.matches(START).count() + text.matches(END).count();
            ensure!(
                marker_count == 0 || (marker_count == 2 && text.contains(&block)),
                "existing RIT startup marker differs; inspect it manually before setup"
            );
        }
        Ok(Startup {
            path,
            shell: runner,
            block,
            before,
        })
    }

    impl Startup {
        fn apply(&self) -> Result<()> {
            let mut bytes = self
                .before
                .as_ref()
                .map_or_else(Vec::new, |s| s.bytes.clone());
            if bytes
                .windows(self.block.len())
                .any(|w| w == self.block.as_bytes())
            {
                ensure!(
                    snapshot(&self.path, false)? == self.before,
                    "startup file changed; retry"
                );
                return Ok(());
            }
            if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(self.block.as_bytes());
            replace(&self.path, &self.before, &bytes, false, Some(self.shell))
        }
    }

    fn lock_settings(p: &ContextPaths) -> Result<File> {
        safe_dir(&p.home.join(".config"), true)?;
        safe_dir(&p.settings, true)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(p.settings.join("git-mode-v1.lock"))?;
        check_file(&lock.metadata()?, true)?;
        // SAFETY: valid borrowed descriptor; kernel releases lock on close.
        ensure!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "another RIT setup is active; retry"
        );
        Ok(lock)
    }

    pub(super) fn first_launch() -> Result<bool> {
        let p = paths()?;
        if state(&p)?.0.is_some() {
            return Ok(false);
        }
        run(false)?;
        Ok(true)
    }

    pub(super) fn run(status: bool) -> Result<()> {
        let p = paths()?;
        let (choice, before) = state(&p)?;
        if status {
            println!(
                "{}",
                match choice {
                    None => "not configured",
                    Some(Choice::Enabled) => "enabled for new configured interactive shells",
                    Some(Choice::Disabled) => "disabled",
                }
            );
            return Ok(());
        }
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "rit setup requires an interactive terminal; use rit setup --status to inspect"
        );
        println!("RIT first-run setup • Experimental Git interoperability");
        println!(
            "Current setting: {}",
            match choice {
                None => "not configured",
                Some(Choice::Enabled) => "enabled",
                Some(Choice::Disabled) => "disabled",
            }
        );
        println!("RIT is not full Git. Unsupported commands do not fall back automatically.");
        println!(
            "The rit command remains available. command git always bypasses the optional mode."
        );
        let startup = startup(&p);
        match &startup {
            Ok(s) => {
                println!(
                    "Yes will append this managed block to {} if absent:",
                    s.path.display()
                );
                print!("{}", s.block);
                println!(
                    "The block checks existing Git aliases/functions instead of overwriting them."
                );
            }
            Err(e) => println!("Enable unavailable: {e}"),
        }
        println!("No saves disabled; any RIT-managed startup block remains inert. Open a new shell to apply.");
        print!("Replace Git command with the RIT core in new interactive shells? [y/N/q] ");
        io::stdout().flush()?;
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer)? == 0 {
            return Ok(());
        }
        let answer = answer.trim().to_ascii_lowercase();
        let requested = match answer.as_str() {
            "y" | "yes" => Choice::Enabled,
            "" | "n" | "no" => Choice::Disabled,
            "q" | "quit" => return Ok(()),
            _ => bail!("invalid selection; no settings changed"),
        };
        if requested == Choice::Enabled && startup.is_err() {
            bail!("cannot enable RIT Git mode; no settings changed");
        }
        let _lock = lock_settings(&p)?;
        ensure!(
            state(&p)?.1 == before,
            "settings changed while setup was open; retry"
        );
        if requested == Choice::Enabled {
            startup?.apply()?;
        }
        let content = if requested == Choice::Enabled {
            b"enabled\n".as_slice()
        } else {
            b"disabled\n".as_slice()
        };
        if before.as_ref().is_none_or(|s| s.bytes != content) {
            replace(&p.state, &before, content, true, None)?;
        }
        println!(
            "Saved {}. Open a new interactive shell; to change this setting, rerun rit setup.",
            if requested == Choice::Enabled {
                "enabled"
            } else {
                "disabled"
            }
        );
        println!(
            "In a shell already using RIT mode, run rit_git_disable to restore stock Git now."
        );
        Ok(())
    }
}

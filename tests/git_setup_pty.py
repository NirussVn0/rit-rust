#!/usr/bin/env python3
"""First-run setting through the actual installed CLI (disposable homes)."""
import os
import pathlib
import pty
import select
import shutil
import subprocess
import sys
import tempfile
import time

binary = pathlib.Path(sys.argv[1]).resolve()
helper = pathlib.Path(sys.argv[2]).resolve()
prompt = b"[y/N/q]"


def run(args, env, *, stdin="", expected=0):
    result = subprocess.run([str(rit), *args], env=env, input=stdin, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=10)
    assert result.returncode == expected, (args, result.returncode, result.stdout)
    return result.stdout


def interact(args, answer, env, *, expected=0):
    master, slave = pty.openpty()
    proc = subprocess.Popen([str(rit), *args], env=env, stdin=slave, stdout=slave, stderr=slave)
    os.close(slave)
    out = b""
    answered = False
    deadline = time.monotonic() + 10
    try:
        while time.monotonic() < deadline:
            if select.select([master], [], [], 0.1)[0]:
                try:
                    chunk = os.read(master, 4096)
                except OSError:
                    break
                if not chunk:
                    break
                out += chunk
                if prompt in out and not answered:
                    assert answer is not None, out
                    os.write(master, answer)
                    answered = True
            elif proc.poll() is not None:
                break
        assert proc.wait(timeout=3) == expected, out
        assert answered == (answer is not None), out
        return out.decode(errors="replace")
    finally:
        os.close(master)
        if proc.poll() is None:
            proc.kill()
            proc.wait()


def configured_shell(shell, home, env):
    if shell == "bash":
        args = ["/usr/bin/bash", "--noprofile", "--rcfile", str(home / ".bashrc"), "-i", "-c"]
    else:
        args = ["/usr/bin/zsh", "-i", "-c"]
    return subprocess.run(
        [*args, 'printf "RESULT=%s\\n" "$(git --version)"; printf "STOCK=%s\\n" "$(command git --version)"'],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        text=True, check=True, timeout=10
    ).stdout


with tempfile.TemporaryDirectory(prefix="rit-setup-") as temporary:
    top = pathlib.Path(temporary)
    prefix = top / "install with ' quote"
    (prefix / "bin").mkdir(parents=True)
    (prefix / "share/rit").mkdir(parents=True)
    rit = prefix / "bin/rit"
    try:
        os.link(binary, rit)
    except OSError:
        shutil.copy2(binary, rit)
    shutil.copyfile(helper, prefix / "share/rit/git-mode.sh")

    def fresh(label, shell="bash"):
        home = top / label
        home.mkdir(mode=0o700)
        env = {
            "HOME": str(home), "SHELL": f"/usr/bin/{shell}",
            "PATH": str(prefix / "bin") + ":" + os.environ["PATH"],
            "TERM": "xterm-256color", "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
        }
        return home, env

    home, env = fresh("no")
    assert run(["setup", "--status"], env).strip() == "not configured"
    assert "interactive terminal" in run(["setup"], env, expected=1)
    run([], env, expected=2)
    assert not list(home.iterdir())
    interact([], b"q\n", env)
    assert not list(home.iterdir())
    # EOF and q are cancellation, no setting is written.
    interact([], b"\x04", env)
    assert not list(home.iterdir())
    interact([], b"\n", env)
    assert run(["setup", "--status"], env).strip() == "disabled"
    assert not (home / ".bashrc").exists()
    interact([], None, env, expected=2)
    assert run(["--version"], env).startswith("rit ")
    assert (home / ".config/rit/git-mode-v1").read_text() == "disabled\n"

    for shell in ("bash", "zsh"):
        if not pathlib.Path(f"/usr/bin/{shell}").exists():
            print(f"SKIP: {shell} unavailable")
            continue
        home, env = fresh(shell, shell)
        rc = home / (".bashrc" if shell == "bash" else ".zshrc")
        original = b"# user settings\nexport RIT_USER_SENTINEL=1"
        rc.write_bytes(original)
        rc.chmod(0o640)
        before = interact([], b"y\n", env)
        assert "Replace Git command" in before and str(rc) in before
        assert rc.read_bytes().startswith(original + b"\n")
        assert rc.stat().st_mode & 0o777 == 0o640
        assert run(["setup", "--status"], env).startswith("enabled")
        first = rc.read_bytes()
        interact(["setup"], b"yes\n", env)
        interact([], None, env, expected=2)
        assert rc.read_bytes() == first
        output = configured_shell(shell, home, env)
        assert "RESULT=rit 0.20.0-alpha.20" in output, output
        assert "STOCK=git version " in output, output
        interact(["setup"], b"no\n", env)
        assert rc.read_bytes() == first  # the immutable owned block is now inert
        assert "RESULT=git version " in configured_shell(shell, home, env)
        assert run(["setup", "--status"], env).strip() == "disabled"
        # A preexisting alias remains user-owned; the installed hook refuses it.
        home, env = fresh(f"{shell}-alias", shell)
        rc = home / (".bashrc" if shell == "bash" else ".zshrc")
        rc.write_text("alias git='printf CUSTOM'\n")
        interact([], b"y\n", env)
        assert "RESULT=CUSTOM" in configured_shell(shell, home, env)
        print(f"PASS: {shell} first-run opt-in, persistent mode, disable and alias preservation")

    home, env = fresh("symlink")
    outsider = top / "do-not-touch"
    outsider.write_text("unchanged")
    (home / ".bashrc").symlink_to(outsider)
    interact([], b"y\n", env, expected=1)
    assert outsider.read_text() == "unchanged"
    assert not (home / ".config").exists()
    home, env = fresh("broken-marker")
    (home / ".bashrc").write_text("# >>> RIT managed Git mode v1 >>>\nunchanged\n")
    interact([], b"yes\n", env, expected=1)
    assert (home / ".bashrc").read_text() == "# >>> RIT managed Git mode v1 >>>\nunchanged\n"
    assert not (home / ".config").exists()

    home, env = fresh("bad-syntax")
    rc = home / ".bashrc"
    rc.write_text("if true; then\n")
    interact([], b"yes\n", env, expected=1)
    assert rc.read_text() == "if true; then\n"
    assert not (home / ".config/rit/git-mode-v1").exists()
    home, env = fresh("xattr")
    rc = home / ".bashrc"
    rc.write_text("# user settings\n")
    try:
        os.setxattr(rc, "user.rit_setup_test", b"preserve")
    except OSError as error:
        import errno
        if error.errno not in (errno.ENOTSUP, errno.EOPNOTSUPP):
            raise
        print("SKIP: filesystem has no extended attributes")
    else:
        interact([], b"yes\n", env, expected=1)
        assert rc.read_text() == "# user settings\n"
        assert os.getxattr(rc, "user.rit_setup_test") == b"preserve"
        assert not (home / ".config/rit/git-mode-v1").exists()
    print("PASS: default No, q/EOF, noninteractive, symlink, marker, syntax and metadata fail-closed")

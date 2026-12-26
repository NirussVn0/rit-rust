"""POSIX actual CLI: reject a terminal sink; reject oversized input on a pipe."""
import errno
import os
import pathlib
import pty
import subprocess
import sys
import tempfile

rit = pathlib.Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as wd:
    def git(*args):
        return subprocess.check_output(["git", "-c", "user.name=Test", "-c",
                                        "user.email=test@example.invalid", *args], cwd=wd)
    git("init", "-q")
    pathlib.Path(wd, "body").write_bytes(b"secret-marker\x1b[2J")
    with pathlib.Path(wd, "large").open("wb") as f:
        f.truncate(64 << 20)
    git("add", ".")
    git("commit", "-qm", "test")
    rev = git("rev-parse", "HEAD").decode().strip()
    cmd = [str(rit), "show-file", "--raw", rev]
    master, slave = pty.openpty()
    try:
        out = subprocess.run(cmd + ["body"], cwd=wd, stdout=slave, stderr=subprocess.PIPE)
        os.close(slave)
        try:
            seen = os.read(master, 4096)
        except OSError as ex:
            if ex.errno != errno.EIO:
                raise
            seen = b""
        assert out.returncode and b"redirected stdout" in out.stderr and not seen
    finally:
        os.close(master)
    out = subprocess.run(cmd + ["large"], cwd=wd, capture_output=True)
    assert out.returncode and not out.stdout, (out.returncode, out.stderr)
print("PASS raw terminal refusal and oversized pipe refusal, zero bytes emitted")

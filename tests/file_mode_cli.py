"""Compare actual native CLI staging and status to stock Git filemode policy."""
import os
import subprocess
import sys
import tempfile
from pathlib import Path

rit = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    env = dict(os.environ, HOME=tmp, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null",
               GIT_AUTHOR_NAME="Oracle", GIT_COMMITTER_NAME="Oracle",
               GIT_AUTHOR_EMAIL="a@example.invalid", GIT_COMMITTER_EMAIL="a@example.invalid")

    def run(*args, ok=True):
        p = subprocess.run(args, cwd=root, env=env, capture_output=True, timeout=30)
        if (p.returncode == 0) != ok:
            raise AssertionError((args, p.returncode, p.stderr))
        return p.stdout.strip()

    run("git", "init", "-qb", "main", root)
    def git(*args):
        return run("git", *args)

    def native(*args, ok=True):
        return run(rit, "-C", root, *args, ok=ok)

    def index_mode(path):
        return git("ls-files", "--stage", "--", path).split()[0]

    for name in ["native", "stock"]:
        (root / name).write_bytes(b"start\n")
        (root / name).chmod(0o755)
    git("add", "native", "stock")
    git("commit", "-qm", "base")
    git("config", "core.filemode", "false")
    for name in ["native", "stock"]:
        (root / name).chmod(0o644)
    before = (root / ".git/index").read_bytes()
    assert native("status") == b""
    assert b"Mode:" not in native("diff", "native")
    native("add", "native")
    assert (root / ".git/index").read_bytes() == before
    assert git("status", "--porcelain") == b""

    for name in ["native", "stock"]:
        (root / name).write_bytes(b"edited\n")
    native("add", "native")
    git("add", "stock")
    assert index_mode("native") == index_mode("stock") == b"100755"

    for name in ["n-new", "s-new"]:
        (root / name).write_bytes(b"new\n")
        (root / name).chmod(0o755)
    native("add", "n-new")
    git("add", "s-new")
    assert index_mode("n-new") == index_mode("s-new") == b"100644"

    git("config", "core.filemode", "true")
    for bits in [0o645, 0o654, 0o744, 0o755]:
        for name in ["n-new", "s-new"]:
            (root / name).chmod(bits)
        native("add", "n-new")
        git("add", "s-new")
        assert index_mode("n-new") == index_mode("s-new"), bits

    git("config", "core.filemode", "unrecognized")
    before = (root / ".git/index").read_bytes()
    native("add", "native", ok=False)
    assert (root / ".git/index").read_bytes() == before
    git("config", "core.filemode", "true")
    git("fsck", "--strict")
    print("PASS native CLI filemode: owner execute, false preserves index, new file 644, unsupported policy rejected")

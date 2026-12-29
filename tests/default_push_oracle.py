"""Default push must prove a distinct bare target before transferring objects."""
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

    def git(repo, *args):
        return run("git", "-C", repo, *args)

    def snapshot(directory):
        return {str(p.relative_to(directory)): p.read_bytes()
                for p in directory.rglob("*") if p.is_file()}

    run("git", "init", "-qb", "main", "src")
    src = root / "src"
    (src / "value").write_bytes(b"old\n")
    git(src, "add", "value")
    git(src, "commit", "-qm", "base")
    old = git(src, "rev-parse", "HEAD")
    run("git", "clone", "-q", src, root / "working")
    working = root / "working"
    run("git", "init", "-q", "--bare", "-b", "main", root / "bare")
    bare = root / "bare"
    run(rit, "-C", src, "push", bare)
    assert git(bare, "rev-parse", "HEAD") == old
    (src / "value").write_bytes(b"new\n")
    git(src, "commit", "-qam", "new")
    new = git(src, "rev-parse", "HEAD")

    baseline = snapshot(working)
    for target in [working / ".git", working]:
        run(rit, "-C", src, "push", target, ok=False)
        assert snapshot(working) == baseline
    assert git(working, "rev-parse", "HEAD") == old
    assert git(working, "status", "--short") == b""

    src_before = snapshot(src)
    run(rit, "-C", src, "push", src, ok=False)
    assert snapshot(src) == src_before
    nested = src / "nested.git"
    run("git", "init", "-q", "--bare", "-b", "main", nested)
    nested_before = snapshot(nested)
    run(rit, "-C", src, "push", nested, ok=False)
    assert snapshot(nested) == nested_before

    link = root / "link"
    link.symlink_to(bare)
    before = snapshot(bare)
    run(rit, "-C", src, "push", link, ok=False)
    assert snapshot(bare) == before
    fake = root / "fake"
    run("git", "init", "-q", "--bare", "-b", "main", fake)
    git(fake, "config", "core.bare", "false")
    fake_before = snapshot(fake)
    run(rit, "-C", src, "push", fake, ok=False)
    assert snapshot(fake) == fake_before

    stock_bare = root / "stock-bare"
    run("git", "clone", "-q", "--bare", working, stock_bare)
    run(rit, "-C", src, "push", stock_bare)
    assert git(stock_bare, "rev-parse", "HEAD") == new
    git(stock_bare, "config", "remote.origin.pushurl", "unused")
    stock_before = snapshot(stock_bare)
    run(rit, "-C", src, "push", stock_bare, ok=False)
    assert snapshot(stock_bare) == stock_before
    run(rit, "-C", src, "push", bare)
    assert git(bare, "rev-parse", "HEAD") == new
    run("git", "-C", bare, "fsck", "--strict", "--full")
    run(rit, "-C", working, "push", bare, ok=False)
    assert git(bare, "rev-parse", "HEAD") == new
    run("git", "-C", bare, "worktree", "add", "-q", "--detach", root / "linked", new)
    before = snapshot(bare)
    run(rit, "-C", src, "push", bare, ok=False)
    assert snapshot(bare) == before
    print("PASS default push: exact bare FF/unborn, checked-out gitdir/non-bare/linked/nested/symlink refused")

"""Selected local fetch Git oracle: exact source, explicit tracking ref, untouched worktree."""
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

    run("git", "init", "-qb", "main", "seed")
    src = root / "seed"
    def git(*args):
        return run("git", "-C", src, *args)

    (src / "value").write_bytes(b"main\n")
    git("add", "value")
    git("commit", "-qm", "base")
    git("switch", "-qc", "topic")
    (src / "value").write_bytes(b"topic\n")
    git("commit", "-qam", "topic")
    topic = git("rev-parse", "HEAD")
    git("switch", "-q", "main")
    run("git", "clone", "-q", "--bare", "seed", "origin.git")
    run(rit, "clone", "origin.git", "dst")
    dst = root / "dst"
    (dst / "value").write_bytes(b"dirty\n")
    index = (dst / ".git/index").read_bytes()
    head = run("git", "-C", dst, "rev-parse", "HEAD")
    track = "refs/remotes/demo/review"
    ref = "refs/heads/topic"

    def fetch(branch=ref, tracking=track, ok=True):
        return run(rit, "-C", dst, "fetch", "../origin.git", "--branch", branch,
                   "--tracking-ref", tracking, ok=ok)

    fetch()
    assert run("git", "-C", dst, "rev-parse", track) == topic
    for bad in ["refs/heads/absent", "HEAD", "refs/tags/topic"]:
        fetch(bad, ok=False)
    fetch(tracking="refs/heads/main", ok=False)
    run("git", "-C", "origin.git", "update-ref", ref, head)
    fetch(ok=False)
    assert run("git", "-C", dst, "rev-parse", track) == topic
    assert run("git", "-C", dst, "rev-parse", "HEAD") == head
    assert (dst / ".git/index").read_bytes() == index
    assert (dst / "value").read_bytes() == b"dirty\n"
    run("git", "-C", dst, "fsck", "--full", "--strict")
    print("PASS non-HEAD fetch to distinct tracking name; rewind and invalid refs refused; dirty worktree untouched")

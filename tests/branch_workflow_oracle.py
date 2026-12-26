"""Disposable stock Git oracle: selected local clone, edit, native push and conflict."""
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
    ref = "refs/heads/topic"
    def clone(source, dest, branch=ref, ok=True):
        return run(rit, "clone", "--branch", branch, source, dest, ok=ok)

    clone("origin.git", "missing", "refs/heads/absent", ok=False)
    assert not (root / "missing").exists()
    clone("origin.git", "alice")
    assert run("git", "-C", "alice", "symbolic-ref", "HEAD") == ref.encode()
    assert run("git", "-C", "alice", "rev-parse", "HEAD") == topic
    assert (root / "alice/value").read_bytes() == b"topic\n"
    run("git", "-C", "alice", "fsck", "--strict", "--full")
    clone("origin.git", "bob")
    run("git", "init", "-q", "--bare", "-b", "topic", "target.git")
    for who in ["alice", "bob"]:
        body = who.encode() + b"\n"
        (root / who / "value").write_bytes(body)
        run(rit, "-C", who, "add", "value")
        run(rit, "-C", who, "commit", "-m", who, "--name", who, "--email", "a@example.invalid")
        clone("origin.git", who, ok=False)
        assert (root / who / "value").read_bytes() == body
        run(rit, "-C", who, "push", "../target.git", ok=(who == "alice"))
    clone("target.git", "receiver")
    assert run("git", "-C", "receiver", "rev-parse", "HEAD") == run("git", "-C", "alice", "rev-parse", "HEAD")
    assert (root / "receiver/value").read_bytes() == b"alice\n"
    run("git", "-C", "receiver", "fsck", "--strict", "--full")
    print("PASS non-HEAD clone, missing ref, no-clobber, native local push, divergence and strict Git fsck")

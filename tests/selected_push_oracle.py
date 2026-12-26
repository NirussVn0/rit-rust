"""Verify selected push to an explicitly leased bare ref with stock Git."""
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
    run("git","init","-q","--bare","-b","main","dest.git")
    dst=root/"dest.git"
    target="refs/heads/review"
    def push(expect, source="refs/heads/topic", dest=dst, ok=True):
        return run(rit,"-C",src,"push","--branch",source,"--to",target,"--expect-tip",expect,dest,ok=ok)
    def tip():
        return run("git","-C",dst,"rev-parse",target)
    before=git("rev-parse","HEAD")
    index=(src/".git/index").read_bytes()
    (src/"value").write_bytes(b"dirty")
    run("git","-C",dst,"fetch",src,"refs/heads/main:refs/heads/review")
    push(before)
    assert tip()==topic
    run("git","-C",dst,"update-ref","-d",target,topic)
    push("absent")
    assert tip()==topic
    push("absent",ok=False)
    push(topic,"refs/heads/main",ok=False)
    assert tip()==topic
    push(before,ok=False)
    push("absent",dest=src,ok=False)
    push("absent",dest=src/".git",ok=False)
    (root/"link").symlink_to(dst)
    push(topic,dest=root/"link",ok=False)
    assert tip()==topic and git("rev-parse","HEAD")==before
    assert (src/"value").read_bytes()==b"dirty" and (src/".git/index").read_bytes()==index
    run("git","-C",dst,"worktree","add","-q","--detach",root/"linked",topic)
    push(topic,ok=False)
    assert tip()==topic
    run("git","-C",dst,"fsck","--strict","--full")
    print("PASS non-HEAD push to named bare target; explicit lease, stale/rewind refusal, dirty input preserved")

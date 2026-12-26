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

    def plan(ok=True):
        return run(rit, "-C", dst, "pull-plan", "../origin.git", "--branch", ref,
                   "--local", "refs/heads/main", "--tracking", track, ok=ok)
    plan(ok=False) # Missing tracking ref cannot authorize a plan.
    fetch()
    def snapshot():
        return (run("git","-C",dst,"show-ref"),(dst/".git/index").read_bytes(),
                (dst/"value").read_bytes(), run("git","-C","origin.git","show-ref"))
    before=snapshot()
    out=plan()
    assert b"worktree dirty" in out and b"decision blocked" in out and b"relation fast-forward" in out, out
    assert head in out and topic in out and snapshot()==before
    (dst/"value").write_bytes(b"main\n")
    before=snapshot()
    out=plan()
    assert b"worktree clean" in out and b"decision graph-fast-forward" in out, out
    assert snapshot()==before
    run("git","-C","origin.git","update-ref",ref,head)
    before=snapshot()
    plan(ok=False)
    assert snapshot()==before
    run("git","-C","origin.git","update-ref",ref,topic)
    (dst/"value").write_bytes(b"fork\n")
    run("git","-C",dst,"commit","-qam","independent")
    before=snapshot()
    out=plan()
    assert b"relation neither-ancestor" in out and b"decision blocked" in out, out
    assert snapshot()==before
    run("git","-C","origin.git","update-ref",ref,head)
    run("git","-C",dst,"update-ref",track,head)
    before=snapshot()
    assert b"relation local-ahead" in plan() and snapshot()==before
    run("git","-C",dst,"reset","--hard",head)
    before=snapshot()
    assert b"relation equal" in plan() and snapshot()==before
    (dst/"extra").write_bytes(b"untracked")
    assert b"worktree dirty" in plan()
    run("git","-C",dst,"add","extra")
    before=snapshot()
    assert b"worktree dirty" in plan() and snapshot()==before
    run("git","-C",dst,"fsck","--full","--strict")
    print("PASS pull-plan dirty/clean FF, missing/stale tracking, diverged; state preserved")

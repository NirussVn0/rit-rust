"""Read-only Git worktree registration oracle; location pointers are never followed."""
from pathlib import Path
import os, subprocess as sp, sys, tempfile
rit = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as t:
    repo=Path(t)/"main"; side=Path(t)/"topic"; detached=Path(t)/"detached"
    def git(*args): return sp.check_output(["git","-C",repo,"-c","user.name=Test","-c","user.email=test@example.invalid",*args])
    def query(): return sp.run([rit,"-C",repo,"worktrees"],capture_output=True)
    sp.run(["git","init","-q",repo],check=True)
    git("commit","--allow-empty","-qm","base")
    assert query().returncode==0
    git("worktree","add","-qb","feature",side)
    git("worktree","add","--detach","-q",detached)
    git("worktree","lock","--reason","private-reason",side)
    oracle=git("worktree","list","--porcelain")
    tip=git("rev-parse","HEAD").strip()
    assert tip in oracle and b"branch refs/heads/feature" in oracle and b"locked private-reason" in oracle
    r=query();assert r.returncode==0,(r.stdout,r.stderr)
    assert all(x in r.stdout for x in [tip,b"refs/heads/feature",b"topic",b"detached"])
    assert b"private-reason" not in r.stdout and str(side).encode() not in r.stdout
    detached.rename(Path(t)/"moved")
    assert query().stdout==r.stdout
    head=repo/".git/worktrees/topic/HEAD"; original=head.read_bytes()
    for data in [b"",b"ref: refs/heads/bad\x1b\n",b"0"*4097]:
        head.write_bytes(data); q=query(); assert q.returncode and not q.stdout
    head.unlink(); assert query().returncode
    head.symlink_to(repo/".git/HEAD");assert query().returncode
    head.unlink();head.write_bytes(original);assert query().stdout==r.stdout
print("PASS linked slot inventory, detached/locked/stale metadata and malformed/missing/symlink refusal")

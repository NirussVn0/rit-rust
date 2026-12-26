#!/usr/bin/env python3
"""Small repeatable local clone benchmark; Git is an oracle/baseline only."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

def run(cwd, *args):
    started = time.perf_counter_ns()
    subprocess.run(args, cwd=cwd, check=True, capture_output=True, env={
        **os.environ, "GIT_CONFIG_NOSYSTEM":"1", "GIT_CONFIG_GLOBAL":"/dev/null",
        "GIT_AUTHOR_NAME":"Benchmark", "GIT_AUTHOR_EMAIL":"bench@example.invalid",
        "GIT_COMMITTER_NAME":"Benchmark", "GIT_COMMITTER_EMAIL":"bench@example.invalid",
    })
    return (time.perf_counter_ns()-started)/1e6

def digest_tree(repo):
    return {str(p.relative_to(repo)):hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(repo.rglob("*.txt")) if ".git" not in p.relative_to(repo).parts}

def main():
    p = argparse.ArgumentParser()
    p.add_argument("--rit", required=True, type=Path)
    p.add_argument("--files", type=int, default=100)
    p.add_argument("--runs", type=int, default=5)
    args=p.parse_args()
    if not 1<=args.files<=10000 or not 1<=args.runs<=100:
        p.error("files:1..10000, runs:1..100")
    exe=str(args.rit.resolve())
    with tempfile.TemporaryDirectory(prefix="rit-bench-") as t:
        root=Path(t)
        run(root,"git","init","-b","main","source")
        source=root/"source"
        for i in range(args.files):
            d=source/f"dir-{i//20}";d.mkdir(exist_ok=True)
            (d/f"{i}.txt").write_text(f"fixture {i}\n"*64)
        run(source,"git","add",".")
        run(source,"git","commit","-m","fixture")
        expected=digest_tree(source)
        data={"files":args.files,"runs":args.runs,"worktree_bytes":sum(p.stat().st_size for p in source.rglob("*.txt")),"git_ms":[],"rit_ms":[]}
        for i in range(args.runs):
            for label in (("git","rit") if i%2==0 else ("rit","git")):
                target=root/f"{label}-{i}"
                command=("git","clone","--no-hardlinks","source",str(target)) if label=="git" else (exe,"clone","source",str(target))
                data[f"{label}_ms"].append(round(run(root,*command),3))
                assert digest_tree(target)==expected
                run(target,"git","fsck","--full","--strict")
        print(json.dumps(data,indent=2))
if __name__=="__main__": main()

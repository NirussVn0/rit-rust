#!/usr/bin/env python3
"""Paired warm-cache CLI latency/RSS on one disposable linear repo (Linux)."""
import argparse
import json
import math
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
from resources import execute

def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--rit", required=True, type=Path)
    ap.add_argument("--runs", type=int, default=21)
    args = ap.parse_args()
    if not 3 <= args.runs <= 100:
        ap.error("choose 3..100 measured runs")
    rit = str(args.rit.resolve(strict=True))
    git = shutil.which("git")
    with tempfile.TemporaryDirectory() as name:
        root = Path(name)
        os.environ.update(HOME=name, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
        execute(root,[git,"init","-b","main","."])
        for i in range(200):
            (root / f"f{i:03}").write_text(f"{i}\n")
        for i in range(16):
            (root/"version").write_text(str(i))
            execute(root,[git,"add","."])
            execute(root,[git,"commit","-m",str(i)])
        (root/"f013").write_text("modified\n")
        (root/"untracked-new").touch()
        arms={"status":{"git":[git,"status","--porcelain=v1"],"rit":[rit,"status"]},
              "history":{"git":[git,"log","-16","--format=%H %P %s"],"rit":[rit,"history","--limit","16"]}}
        for kind, commands in arms.items():
            outputs=[subprocess.check_output(c,cwd=root,text=True) for c in commands.values()]
            if kind=="history":
                if [s.split()[0] for s in outputs[0].splitlines()] != [s.split()[0] for s in outputs[1].splitlines()]:
                    raise RuntimeError("history differs")
            elif not all(all(f in s for f in ("f013","untracked-new")) for s in outputs):
                raise RuntimeError("expected changed paths absent")
            rows={label:[] for label in commands}
            for i in range(args.runs):
                for label in list(commands)[::1 if i%2==0 else -1]:
                    rows[label].append(execute(root,commands[label]))
            for label,samples in rows.items():
                times=sorted(v["wall_ms"] for v in samples)
                print(json.dumps(dict(workload=kind,arm=label,n=len(times),median_ms=statistics.median(times),
                    p95_ms=times[math.ceil(.95*len(times))-1],observed_hwm_kib=statistics.median(v["observed_proc_hwm_kib"] for v in samples),
                    samples=samples)))
if __name__=="__main__":
    main()

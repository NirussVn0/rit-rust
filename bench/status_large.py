#!/usr/bin/env python3
"""Actual paired Git/baseline/candidate CLI; prewarmed 16 MiB tracked file."""
import hashlib
import itertools
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile

from resources import execute

def main():
    old, new = (str(Path(p).resolve(strict=True)) for p in sys.argv[1:])
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        def git(*args):
            return subprocess.check_output(["git", *args], cwd=root)
        os.environ.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null",
                          GIT_AUTHOR_NAME="Bench", GIT_COMMITTER_NAME="Bench",
                          GIT_AUTHOR_EMAIL="bench@example.invalid",
                          GIT_COMMITTER_EMAIL="bench@example.invalid")
        git("init", "-qb", "main")
        p = root / "large"
        p.write_bytes(b"a" * (16 << 20))
        git("add", "large")
        git("commit", "-qm", "seed")
        git("gc", "--quiet")
        (root / "nested").mkdir()
        (root / "nested/.gitignore").write_text("ignored\n")
        (root / "nested/ignored").touch()
        (root / "staged").write_text("added")
        git("add", "staged", "nested/.gitignore")
        st = p.stat()
        with p.open("r+b") as stream:
            stream.write(b"b")
        os.utime(p, ns=(st.st_atime_ns, st.st_mtime_ns))
        arms = {"git":["git","status","--porcelain"],"baseline":[old,"status"],"candidate":[new,"status"]}
        outputs = {k:subprocess.check_output(v,cwd=root) for k,v in arms.items()}
        assert outputs["baseline"] == outputs["candidate"]
        for out in outputs.values():
            assert b"M large" in out and b"staged" in out and b"nested/ignored" not in out, out
        rows = {k:[] for k in arms}
        for order in list(itertools.permutations(arms))*2:
            for k in order:
                rows[k].append(execute(root, arms[k]))
        print(json.dumps({"versions":{k:subprocess.check_output([v[0],"--version"],text=True).strip() for k,v in arms.items()},"binary_sha256":{k:hashlib.sha256(Path(exe).read_bytes()).hexdigest() for k,exe in (("baseline",old),("candidate",new))},"fixture_bytes":st.st_size,"raw":rows,"medians":{
            k:{s:statistics.median(r[s] for r in samples) for s in samples[0]}
            for k,samples in rows.items()}}))
if __name__ == "__main__":
    main()

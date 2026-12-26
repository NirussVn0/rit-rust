#!/usr/bin/env python3
"""Linux process wall/CPU/peak RSS/disk benchmark, disposable verified fixture."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

def execute(cwd, args):
    env={**os.environ,"GIT_CONFIG_NOSYSTEM":"1","GIT_CONFIG_GLOBAL":"/dev/null",
         "GIT_AUTHOR_NAME":"Bench","GIT_AUTHOR_EMAIL":"bench@example.invalid",
         "GIT_COMMITTER_NAME":"Bench","GIT_COMMITTER_EMAIL":"bench@example.invalid"}
    prior=os.getcwd()
    os.chdir(cwd)
    try:
        t=time.perf_counter_ns()
        pid=os.posix_spawnp(args[0],args,env,file_actions=[
            (os.POSIX_SPAWN_OPEN,1,"/dev/null",os.O_WRONLY,0),
            (os.POSIX_SPAWN_OPEN,2,"/dev/null",os.O_WRONLY,0)])
    finally:
        os.chdir(prior)
    peak_observed=0
    while True:
        try:
            for line in Path(f"/proc/{pid}/status").read_text().splitlines():
                if line.startswith("VmHWM:"):peak_observed=max(peak_observed,int(line.split()[1]))
        except (FileNotFoundError, ProcessLookupError):pass
        got,st,r=os.wait4(pid,os.WNOHANG)
        if got:break
        time.sleep(0.0005)
    assert os.waitstatus_to_exitcode(st)==0, f"failed {args[0]}"
    return {"wall_ms":(time.perf_counter_ns()-t)/1e6,
            "cpu_ms":(r.ru_utime+r.ru_stime)*1000,"wait4_peak_rss_kib":r.ru_maxrss,"observed_proc_hwm_kib":peak_observed}

def data_hash(repo):
    return {str(p.relative_to(repo)):hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(repo.rglob("*.bin")) if ".git" not in p.relative_to(repo).parts}
def disk(root):
    return sum(p.stat().st_blocks*512 for p in root.rglob("*") if p.is_file())
def summarize(samples):
    return {key:round(statistics.median(x[key] for x in samples),3) for key in samples[0]}

def main():
    p=argparse.ArgumentParser()
    p.add_argument("--rit",type=Path,required=True)
    p.add_argument("--rithost",type=Path,required=True)
    p.add_argument("--files",type=int,default=100)
    p.add_argument("--runs",type=int,default=5)
    args=p.parse_args()
    if not 1<=args.files<=10000 or not 1<=args.runs<=100:p.error("out of bounds")
    rit,host=str(args.rit.resolve()),str(args.rithost.resolve())
    with tempfile.TemporaryDirectory(prefix="rit-resources-") as t:
        root=Path(t)
        execute(root,["git","init","-b","main","source"])
        source=root/"source"
        for i in range(args.files):
            d=source/f"dir-{i//20}";d.mkdir(exist_ok=True)
            (d/f"{i}.bin").write_bytes(hashlib.sha256(str(i).encode()).digest()*128)
        execute(source,["git","add","."]);execute(source,["git","commit","-m","fixture"])
        expected=data_hash(source)
        rows={"git_start":[],"rit_start":[],"rithost_start":[],"git_clone":[],"rit_clone":[]}
        sizes={"git":[],"rit":[]}
        for i in range(args.runs):
            for label,exe in (("git","git"),("rit",rit),("rithost",host)):
                rows[label+"_start"].append(execute(root,[exe,"--version"]))
            for label in (("git","rit") if i%2==0 else ("rit","git")):
                dest=root/f"{label}-{i}"
                cmd=["git","clone","--no-hardlinks","source",str(dest)] if label=="git" else [rit,"clone","source",str(dest)]
                rows[label+"_clone"].append(execute(root,cmd))
                sizes[label].append(disk(dest))
                assert data_hash(dest)==expected
                execute(dest,["git","fsck","--full","--strict"])
        print(json.dumps({"files":args.files,"worktree_bytes":args.files*4096,"runs":args.runs,
            "median_process":{k:summarize(v) for k,v in rows.items()},
            "median_disk_allocated_bytes":{k:statistics.median(v) for k,v in sizes.items()},
            "raw":rows},indent=2))
if __name__=="__main__":main()

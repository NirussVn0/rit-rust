"""Run: python3 bench/historical_export.py /path/to/alpha13/rit /path/to/candidate/rit

Warm tmpfs filesystem (/dev/shm), fresh subprocess per observation; JSON contains all samples. fsync on tmpfs is not power-loss durability.
Git show + Python named stage/fsync/link/unlink/directory fsync vs RIT anonymous stage and path validation; trusted disposable directory, not identical semantics; not a general Git performance comparison.
"""
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

old, new = (str(Path(p).resolve(strict=True)) for p in sys.argv[1:])
with tempfile.TemporaryDirectory(dir='/dev/shm') as tmp:
    output = Path(tmp)/'outputs'; output.mkdir(mode=0o700)
    dest = output/'out'
    root = Path(tmp)/'repo'; root.mkdir(mode=0o700)
    assert os.stat(output).st_dev == os.stat(root).st_dev
    env = {**{k:v for k,v in os.environ.items() if not k.startswith('GIT_')},
           'GIT_AUTHOR_DATE': '2024-01-01T00:00:00+00:00',
           'GIT_COMMITTER_DATE': '2024-01-01T00:00:00+00:00',
           'GIT_OPTIONAL_LOCKS': '0', 'GIT_CONFIG_GLOBAL': os.devnull,
           'GIT_CONFIG_NOSYSTEM': '1', 'LC_ALL': 'C'}
    def run(*argv, check=True):
        return subprocess.run(argv, cwd=root, env=env, capture_output=True, check=check)
    def git(*argv):
        return run('git', '-c', 'user.name=bench', '-c', 'user.email=b@example.invalid',
                   '-c', 'commit.gpgsign=false', *argv).stdout
    git('init','-qb','main')
    path = 'src/data.txt'
    (root/'src').mkdir()
    payload = bytes(range(256))*16 + b'\r\n'
    for i in range(200):
        (root/f'src/file{i}').write_text(f'{i}\n')
    (root/path).write_bytes(payload)
    git('add','.'); git('commit','-qm','base')
    rev = git('rev-parse','HEAD').decode().strip()
    oid = git('rev-parse',f'{rev}:{path}').decode().strip()
    (root/path).write_bytes(b'new current\n')
    git('commit','-qam','new head')
    git('gc','--prune=now')
    (root/path).write_bytes(b'working copy\n')
    idx = (root/'.git/index').read_bytes()
    head = git('rev-parse','HEAD')
    args = ['show-file','--export-new',str(dest),rev,path]
    legacy = run(old,*args,check=False)
    if legacy.returncode == 0:
        raise RuntimeError(f'Unexpected baseline response: {legacy.stderr!r}')
    def pair(a,b,validate):
        samples = [[],[]]
        for i in range(42):
            for j in ((0,1) if i%2==0 else (1,0)):
                start = time.perf_counter_ns()
                data = run(*(a,b)[j]).stdout
                if validate is export:
                    if j == 0:
                        # Trusted temporary directory, same-filesystem link with exclusive publication.
                        tmpfile=dest.with_suffix('.stage')
                        with os.fdopen(os.open(tmpfile, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), 'wb') as f:
                            f.write(data); f.flush(); os.fsync(f.fileno())
                        os.link(tmpfile,dest); tmpfile.unlink()
                        fd=os.open(dest.parent,os.O_DIRECTORY); os.fsync(fd); os.close(fd)
                elapsed = (time.perf_counter_ns()-start)/1e6
                validate(j,data)
                if i>=2: samples[j].append(elapsed)
        return [dict(median_ms=statistics.median(s),p95_nearest_rank_ms=sorted(s)[37],
                     samples_ms=s) for s in samples]
    def same(expected, actual):
        if actual != expected: raise ValueError('oracle mismatch')
    def export(j, data):
        same(payload,dest.read_bytes()); assert not dest.stat().st_mode & 0o077; dest.unlink()
    hist = pair(['git','show',f'{rev}:{path}'], [new,*args],export)
    status = run(old,'status').stdout
    if path.encode() not in status: raise ValueError('status omitted dirty file')
    control = pair([old,'status'],[new,'status'],lambda j,d:same(status,d))
    same(idx,(root/'.git/index').read_bytes()); same(head,git('rev-parse','HEAD'))
    same(b'working copy\n',(root/path).read_bytes())
    print(json.dumps(dict(export_git_python_then_candidate=hist,status_alpha13_then_candidate=control,
        binary_sha256=[hashlib.sha256(Path(p).read_bytes()).hexdigest() for p in (old,new)],
        alpha13_export='unsupported',fixture='201 files, packed history, dirty worktree',
        revision=rev,blob_oid=oid,payload_bytes=len(payload),storage='/dev/shm tmpfs; repo and output sibling directories on same filesystem, fsync not power-loss durability',git=git('--version').decode().strip())))

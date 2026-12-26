"""Usage: python3 bench/status_wall_cpu.py BASE CANDIDATE. Warm Linux tmpfs, fresh processes."""
import resource
import hashlib,json,math,os,statistics,subprocess,sys,tempfile,time
from pathlib import Path
bins=[str(Path(x).resolve(strict=True)) for x in sys.argv[1:]]
assert len(bins)==2
sha=lambda b:hashlib.sha256(b).hexdigest()
results=[]
for size in (4098,16<<20):
 for trial in range(3):
  with tempfile.TemporaryDirectory(dir='/dev/shm') as td:
   root=Path(td)
   env={**{k:v for k,v in os.environ.items() if not k.startswith('GIT_')},'GIT_CONFIG_NOSYSTEM':'1','GIT_CONFIG_GLOBAL':os.devnull,'GIT_OPTIONAL_LOCKS':'0','GIT_AUTHOR_DATE':'2024-01-01T00:00:00Z','GIT_COMMITTER_DATE':'2024-01-01T00:00:00Z','LC_ALL':'C'}
   def run(*args):return subprocess.check_output(args,cwd=root,env=env)
   def git(*args):return run('git','-c','user.name=Bench','-c','user.email=b@example.invalid',*args)
   git('init','-qb','main')
   for i in range(200):(root/f'f{i}').write_text(str(i))
   data=(bytes(range(256))*((size+255)//256))[:size]
   f=root/'data';f.write_bytes(data);git('add','.');git('commit','-qm','base');git('gc','--prune=now')
   f.write_bytes(data[:-1]+b'x'); idx=(root/'.git/index').read_bytes();head=git('rev-parse','HEAD')
   expected=run(bins[0],'status');assert b'data' in expected
   samples=[[],[]]; cpu=[[],[]]
   for i in range(42):
    for arm in ((0,1) if (i+trial)%2==0 else (1,0)):
     before=resource.getrusage(resource.RUSAGE_CHILDREN)
     t=time.perf_counter_ns();out=run(bins[arm],'status');ms=(time.perf_counter_ns()-t)/1e6
     after=resource.getrusage(resource.RUSAGE_CHILDREN)
     child_ms=((after.ru_utime-before.ru_utime)+(after.ru_stime-before.ru_stime))*1000
     assert out==expected
     if i>=2:samples[arm].append(ms);cpu[arm].append(child_ms)
   assert idx==(root/'.git/index').read_bytes() and head==git('rev-parse','HEAD') and f.read_bytes()==data[:-1]+b'x'
   results.append(dict(size=size,trial=trial,commit=head.decode().strip(),dirty_sha256=sha(f.read_bytes()),output_sha256=sha(expected),arms=[dict(median_ms=statistics.median(s),p95_ms=sorted(s)[math.ceil(.95*len(s))-1],samples_ms=s,cpu_samples_ms=c,cpu_median_ms=statistics.median(c),cpu_p95_ms=sorted(c)[math.ceil(.95*len(c))-1]) for s,c in zip(samples,cpu)]))
print(json.dumps(dict(binary_sha256=[sha(Path(x).read_bytes()) for x in bins],fixture='201 files, packed, single dirty same-length blob, tmpfs, warm, 3 independent repo trials; RUSAGE_CHILDREN deltas with exactly one reaped child per observation; no disk/cold-cache claim',results=results)))

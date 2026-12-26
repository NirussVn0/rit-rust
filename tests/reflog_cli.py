"""Real Git HEAD reflog ordinal/ID oracle and read-only error cases."""
import os,sys,subprocess as sp,tempfile
from pathlib import Path
rit=Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as td:
    p=Path(td)
    def g(*a):return sp.check_output(['git','-C',p,'-c','user.name=Fixture','-c','user.email=f@example.invalid',*a])
    def r():return sp.run([rit,'-C',p,'reflog','--limit','2'],capture_output=True,timeout=3)
    g('init','-qb','main');f=p/'file';f.write_text('one');g('add','.');g('commit','-qm','one')
    f.write_text('two');g('commit','-qam','two');g('reset','--soft','HEAD^')
    log=p/'.git/logs/HEAD';saved=log.read_bytes();idx=(p/'.git/index').read_bytes()
    ids=g('reflog','show','--format=%H','HEAD').splitlines()
    q=r();assert q.returncode==0 and q.stdout.splitlines()==[ids[1]+b' '+ids[0],ids[2]+b' '+ids[1]]
    assert log.read_bytes()==saved and (p/'.git/index').read_bytes()==idx
    first,rest=saved.split(b'\n',1)
    head,subject=first.split(b'\t',1)
    prefix,epoch,zone=head.rsplit(b' ',2)
    malformed=[prefix+b' '+e+b' '+z+b'\t'+subject+b'\n'+rest
               for e,z in [(b'18446744073709551616',zone),(epoch,b'+2400'),(epoch,b'-1260')]]
    # Invalid older records must be rejected even outside the output limit.
    for fixture in malformed+[saved[:-1],b'broken\n',b'x'*1048577]:
        log.write_bytes(fixture);q=r();assert q.returncode and not q.stdout
    log.unlink()
    for setup in [lambda:None,lambda:log.symlink_to(f),lambda:os.mkfifo(log)]:
        setup();q=r();assert q.returncode and not q.stdout
        if log.exists():log.unlink()
print('HEAD reflog Git oracle, bounded invalid inputs and no writes PASS')

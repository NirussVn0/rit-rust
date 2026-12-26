"""Actual Linux CLI and stock Git byte oracle for absent-only export."""
import os, pathlib, subprocess as sp, sys, tempfile
rit = pathlib.Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory(dir='/dev/shm') as tmp:
    root = pathlib.Path(tmp)
    repo = root / 'repo'
    sp.run(['git','init','-q',repo], check=True)
    def git(*args):
        return sp.check_output(['git','-C',repo,'-c','user.name=A','-c','user.email=a@example.invalid',*args])
    payload = b'nul\0\r\n\x1bxx\xff'
    (repo/'body').write_bytes(payload)
    git('add','body'); git('commit','-qm','fixture')
    rev = git('rev-parse','HEAD').decode().strip()
    assert git('show',rev+':body') == payload
    (repo/'body').write_bytes(b'dirty')
    index = (repo/'.git/index').read_bytes()
    def cmd(dest):return [rit,'-C',repo,'show-file','--export-new',dest,rev,'body']
    dest = root/'output'
    def refuse(d):
        assert sp.run(cmd(d),capture_output=True).returncode
    jobs=[sp.Popen(cmd(dest),stdout=sp.PIPE,stderr=sp.PIPE) for _ in range(12)]
    for p in jobs:p.communicate()
    assert sum(p.returncode==0 for p in jobs)==1
    assert dest.read_bytes()==payload and not dest.stat().st_mode & 0o077
    dest.write_bytes(b'sentinel'); refuse(dest); assert dest.read_bytes()==b'sentinel'
    (root/'link').symlink_to(dest); refuse(root/'link')
    (root/'dir').mkdir(); refuse(root/'dir'); (root/'alias').symlink_to(root/'dir'); refuse(root/'alias/file')
    refuse(repo/'.git/NEW'); refuse(repo/'NEW'); refuse('relative')
    assert not (root/'dir/file').exists() and not (repo/'NEW').exists()
    assert (repo/'body').read_bytes()==b'dirty' and (repo/'.git/index').read_bytes()==index and git('rev-parse','HEAD').decode().strip()==rev
print('PASS absent-only exact export, private mode, 12 publishers/1 winner, existing destinations preserved')

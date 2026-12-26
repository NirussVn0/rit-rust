"""Compare stash IDs, parent roles and role contents with real stock Git."""
import os, subprocess, tempfile, sys
from pathlib import Path
rit = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as td:
    p = Path(td)
    def git(*args):
        return subprocess.check_output(['git','-C',p,'-c','user.name=Fixture',
                                      '-c','user.email=test@example.invalid',*args])
    def run(*args):
        return subprocess.run([rit,'-C',p,*args],capture_output=True,timeout=5)
    def ok(*args):
        result=run(*args)
        assert result.returncode==0,(args,result.stderr)
        return result.stdout
    git('init','-qb','main')
    assert ok('stash','list')==b'no stash log\n'
    f=p/'tracked'
    f.write_bytes(b'base\n'); git('add','.'); git('commit','-qm','base')
    f.write_bytes(b'index\n');git('add','tracked');f.write_bytes(b'worktree\n')
    (p/'other').write_bytes(b'untracked\n');git('stash','push','-qu')
    tip=git('rev-parse','stash').decode().strip()
    log=p/'.git/logs/refs/stash';saved=log.read_bytes()
    idx=(p/'.git/index').read_bytes()
    assert ok('stash','list')==f'stash@{{0}} {tip}\n'.encode()
    roles=['worktree','base','index','untracked']
    for i,line in enumerate(ok('stash','inspect',tip).decode().splitlines()):
        role,commit,tree=line.split();assert role==roles[i]
        ref='stash'+('^'+str(i) if i else '')
        assert git('rev-parse',ref).decode().strip()==commit
        assert git('rev-parse',ref+'^{tree}').decode().strip()==tree
        path='other' if i==3 else 'tracked'
        assert ok('show-file','--raw',commit,path)==git('show',ref+':'+path)
    assert len(ok('stash','inspect',tip).splitlines())==4
    assert (p/'.git/index').read_bytes()==idx and log.read_bytes()==saved and f.read_bytes()==b'base\n'
    assert run('stash','inspect','HEAD').returncode
    # A recorded ID alone is not proof of a stash. Listing reports the
    # metadata; inspect must refuse an ordinary commit or missing target.
    for bad in (git('rev-parse','HEAD').strip(), b'1'*40):
        log.write_bytes(saved[:41]+bad+saved[81:])
        assert bad in ok('stash','list')
        result=run('stash','inspect',bad.decode())
        assert result.returncode and not result.stdout
    log.write_bytes(saved)
    f.write_bytes(b'tracked-only');git('stash','push','-q')
    two=git('rev-parse','stash').decode().strip()
    assert len(ok('stash','inspect',two).splitlines())==3
    assert len(ok('stash','list').splitlines())==2
    for data in [b'bad\n'+saved,saved[:-1],b'x'*1048577]:
        log.write_bytes(data)
        assert run('stash','list','--limit','1').returncode
    log.write_bytes(b'');assert ok('stash','list')==b'empty stash log\n'
    log.unlink();log.symlink_to(f);assert run('stash','list').returncode
    log.unlink();os.mkfifo(log);assert run('stash','list').returncode
    log.unlink();refs=log.parent;refs.rename(refs.with_name('moved'));refs.symlink_to('moved')
    assert run('stash','list').returncode
print('stock Git stash CLI roles, raw bytes, refusal and no-write oracle PASS')

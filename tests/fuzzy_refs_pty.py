"""Compare alpha10 and candidate using real PTYs, identical 204-ref Git fixtures.
Usage: python3 tests/fuzzy_refs_pty.py /path/to/alpha10/rit /path/to/candidate/rit
"""
import errno,fcntl,os,pty,select,struct,subprocess,sys,tempfile,termios,time
from pathlib import Path
from collections import deque
rit=str(Path(sys.argv[1]).resolve())
def run(rit, filtered):
 with tempfile.TemporaryDirectory(prefix="rit-history-") as t:
    os.environ.update(GIT_AUTHOR_DATE="2024-01-01T00:00:00Z",GIT_COMMITTER_DATE="2024-01-01T00:00:00Z", GIT_CONFIG_GLOBAL=os.devnull,GIT_CONFIG_NOSYSTEM="1")
    root=Path(t)
    def git(*args):return subprocess.check_output(["git","-C",str(root),*args],stderr=subprocess.DEVNULL).decode().strip()
    def native(*args):return subprocess.check_output([rit,"-C",str(root),*args],stderr=subprocess.DEVNULL).decode()
    git("init","-b","main");git("config","user.name","Oracle");git("config","user.email","oracle@example.invalid")
    old=root/"old-file.txt";old.write_text("old fixture");git("add","old-file.txt");git("commit","-m","ancient commit");first=git("rev-parse","HEAD")
    old.unlink();(root/"new-file.txt").write_text("new fixture");git("add","-A");git("commit","-m","new commit");second=git("rev-parse","HEAD")
    git("branch","historical",first);git("update-ref","refs/remotes/demo/main",first);git("pack-refs","--all")
    for n in range(200):git("branch",f"topic{n:03}",first)
    git("branch","topic083-zebra",first)
    refs=native("refs","--limit","1000")
    assert first in refs and second in refs and "refs/heads/historical" in refs
    history=native("history","--limit","2")
    assert first in history and second in history
    tree=native("tree",first);assert "old-file.txt" in tree and "new-file.txt" not in tree
    index=(root/".git/index").read_bytes();tip=git("rev-parse","HEAD")
    master,slave=pty.openpty()
    try:
        fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",22,100,0,0));original=termios.tcgetattr(slave)
        p=subprocess.Popen([rit,"-C",str(root),"history-tui"],stdin=slave,stdout=slave,stderr=slave)
        def wait(key):
            out=bytearray();end=time.monotonic()+5
            while time.monotonic()<end:
                if select.select([master],[],[],.1)[0]:
                    try:out.extend(os.read(master,8192))
                    except OSError as e:
                        if e.errno==errno.EIO:break
                        raise
                    if key in out:return
            raise AssertionError((key,bytes(out)[-1500:]))
        try:
            wait(b"new commit")
            os.write(master,b"\t");wait(b"Refs |")
            # Calculate the shortest route using every navigation key in alpha10.
            names=sorted(["refs/heads/historical","refs/heads/main","refs/heads/topic083-zebra",
                          "refs/remotes/demo/main"]+[f"refs/heads/topic{i:03}" for i in range(200)])
            target=names.index("refs/heads/topic083-zebra");last=len(names)-1
            queue=deque([(0,[])]);seen={0}
            while queue:
                i,route=queue.popleft()
                if i==target:break
                for j,key in [(i+1,b"j"),(i-1,b"k"),(i+19,b"\x1b[6~"),(i-19,b"\x1b[5~"),(0,b"\x1b[H"),(last,b"\x1b[F")]:
                    j=max(0,min(j,last))
                    if j not in seen:seen.add(j);queue.append((j,route+[key]))
            steps=list(bytes([c]) for c in b"/zbr\r") if filtered else route
            for key in steps:os.write(master,key)
            wait(b"> refs/heads/topic083-zebra");os.write(master,b"p");wait(b"no blockers reported")
            print(("candidate" if filtered else "alpha10"),len(steps)+2,"keys including Tab and preview")
            assert git("rev-parse","refs/heads/topic083-zebra")==first
            if filtered:
                os.write(master,b"\x1b");wait(b"refs/heads/historical")
            os.write(master,b"q");wait(b"\x1b[?1049l")
            assert p.wait(timeout=4)==0 and termios.tcgetattr(slave)==original
        finally:
            if p.poll() is None:p.kill();p.wait()
    finally:os.close(master);os.close(slave)
    assert not old.exists() and (root/"new-file.txt").read_text()=="new fixture"
    assert (root/".git/index").read_bytes()==index and git("rev-parse","HEAD")==tip
run(rit,False)
run(str(Path(sys.argv[2]).resolve()),True)
print("Real PTY: same target selected; worktree/index/HEAD preserved")

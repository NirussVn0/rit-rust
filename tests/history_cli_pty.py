"""Actual native refs/history/tree, exact selected historical commit and no checkout."""
import errno,fcntl,os,pty,select,struct,subprocess,sys,tempfile,termios,time
from pathlib import Path
rit=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-history-") as t:
    root=Path(t)
    def git(*args):return subprocess.check_output(["git","-C",str(root),*args],stderr=subprocess.DEVNULL).decode().strip()
    def native(*args):return subprocess.check_output([rit,"-C",str(root),*args],stderr=subprocess.DEVNULL).decode()
    git("init","-b","main");git("config","user.name","Oracle");git("config","user.email","oracle@example.invalid")
    old=root/"old-file.txt";old.write_text("old fixture");git("add","old-file.txt");git("commit","-m","ancient commit");first=git("rev-parse","HEAD")
    old.unlink();(root/"new-file.txt").write_text("new fixture");git("add","-A");git("commit","-m","new commit");second=git("rev-parse","HEAD")
    git("branch","historical",first);git("update-ref","refs/remotes/demo/main",first);git("pack-refs","--all")
    refs=native("refs")
    assert first in refs and second in refs and "refs/heads/historical" in refs
    history=native("history","--limit","2")
    assert first in history and second in history
    tree=native("tree",first);assert "old-file.txt" in tree and "new-file.txt" not in tree
    index=(root/".git/index").read_bytes();tip=git("rev-parse","HEAD")
    (root/"new-file.txt").write_text("dirty worktree")
    for width in (40,60,100):
        master,slave=pty.openpty()
        try:
            fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",22,width,0,0));original=termios.tcgetattr(slave)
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
                os.write(master,b"=");wait(b"view ahead; ahead 1, behind 0")
                os.write(master,b"i");wait(first.encode())
                os.write(master,b"\x1b");wait(b"Refs |")
                os.write(master,b"jj");wait(b"> refs/remotes/demo/main")
                os.write(master,b"=");wait(b"view ahead; ahead 1, behind 0")
                os.write(master,b"\t");wait(b"History |")
                os.write(master,b"j");wait(b"ancient commit")
                os.write(master,b"\r");wait(b"old-file.txt")
                os.write(master,b"\x1b");wait(b"History |")
                os.write(master,b"q");wait(b"\x1b[?1049l")
                assert p.wait(timeout=4)==0 and termios.tcgetattr(slave)==original
            finally:
                if p.poll() is None:p.kill();p.wait()
        finally:os.close(master);os.close(slave)
    assert not old.exists() and (root/"new-file.txt").read_text()=="dirty worktree"
    assert (root/".git/index").read_bytes()==index and git("rev-parse","HEAD")==tip
print("Actual history CLI effective refs, selected historical tree PTY, exact unchanged HEAD/index/worktree PASS")

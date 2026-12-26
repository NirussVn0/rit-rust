"""Actual native refs/history/tree, exact selected historical commit and no checkout."""
import errno,fcntl,os,pty,select,struct,subprocess,sys,tempfile,termios,time
from pathlib import Path
rit=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-history-") as t:
    os.environ.update(GIT_CONFIG_GLOBAL=os.devnull,GIT_CONFIG_NOSYSTEM="1",GIT_TERMINAL_PROMPT="0")
    root=Path(t)
    def git(*args):return subprocess.check_output(["git","-C",str(root),*args],stderr=subprocess.DEVNULL).decode().strip()
    def native(*args):return subprocess.check_output([rit,"-C",str(root),*args],stderr=subprocess.DEVNULL).decode()
    git("init","-b","main");git("config","user.name","Oracle");git("config","user.email","oracle@example.invalid")
    old=root/"a.txt";old.write_text("old decision\n")
    (root/"b.bin").write_bytes(b"\x00\x1b[2J")
    (root/"c.txt").write_text("line\n"*50000)
    (root/"d.txt").write_bytes(b"unchanged\r\n")
    git("add",".");git("commit","-m","saved revision");first=git("rev-parse","HEAD")
    same_oid=git("rev-parse","HEAD:d.txt").encode()
    git("checkout","-qb","side");old.write_text("side decision");git("commit","-qam","side");side=git("rev-parse","HEAD");git("checkout","-q","main")
    old.write_text("changed in commit");git("add",".");git("commit","-m","new commit")
    first=git("rev-parse","HEAD");git("merge","-s","ours","--no-ff","side","-m","merge result");git("branch","-D","side")
    old.write_text("uncommitted worktree")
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
                    if key in out:return bytes(out)
            raise AssertionError((key,bytes(out)[-1500:]))
        try:
            wait(b"merge result")
            os.write(master,b"\r");wait(b"a.txt")
            os.write(master,b"2");frame=wait(b"+ changed in commit")
            assert b"Parent 2: "+side.encode() in frame and tip.encode() in frame and b"- side decision" in frame and b"uncommitted worktree" not in frame
            os.write(master,b"\x1b");wait(b"Tree |")
            os.write(master,b"3");wait(b"No parent 3: commit has 2 parents");os.write(master,b"\x1b");wait(b"Tree |")
            os.write(master,b"jd");wait(b"binary or terminal-unsafe content omitted")
            os.write(master,b"\x1b");wait(b"Tree |")
            os.write(master,b"jd");wait(b"preview truncated")
            os.write(master,b"\x1b");wait(b"Tree |")
            os.write(master,b"jd");frame=wait(b"Preview changes (1 leading, 0 trailing lines omitted)")
            assert b"Parent blob "+same_oid in frame and b"Selected blob "+same_oid in frame
            assert frame.count(b"CRLF displayed as LF")==2
            os.write(master,b"\x1b");wait(b"Tree |")
            os.write(master,b"q");wait(b"\x1b[?1049l")
            assert p.wait(timeout=4)==0 and termios.tcgetattr(slave)==original
        finally:
            if p.poll() is None:p.kill();p.wait()
    finally:os.close(master);os.close(slave)
    assert old.read_text()=="uncommitted worktree"
    assert (root/".git/index").read_bytes()==index and git("rev-parse","HEAD")==tip
print("Historical compare PTY: exact parent/selected, omissions, focus and unchanged repo PASS")

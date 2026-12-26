"""Actual native refs/history/tree, exact selected historical commit and no checkout."""
import errno,fcntl,os,pty,select,struct,subprocess,sys,tempfile,termios,time
from pathlib import Path
rit=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-history-") as t:
    os.environ.update(GIT_CONFIG_GLOBAL=os.devnull,GIT_CONFIG_NOSYSTEM="1",GIT_TERMINAL_PROMPT="0")
    root=Path(t)
    def git(*args):return subprocess.check_output(["git","-C",str(root),*args],stderr=subprocess.DEVNULL).decode().strip()
    git("init","-b","main");git("config","user.name","Oracle");git("config","user.email","oracle@example.invalid")
    old=root/"a.txt";old.write_text("old decision\n")
    (root/"b.bin").write_bytes(b"\x00\x1b[2J")
    (root/"c.txt").write_text("line\n"*50000)
    (root/"d.txt").write_bytes(b"unchanged\r\n")
    git("add",".");git("commit","-m","saved revision");first=git("rev-parse","HEAD")
    old_oid=git("rev-parse","HEAD:a.txt")
    same_oid=git("rev-parse","HEAD:d.txt").encode()
    old.write_text("changed in commit");git("add",".");git("commit","-m","new commit")
    old.write_text("uncommitted worktree")
    index=(root/".git/index").read_bytes();tip=git("rev-parse","HEAD")
    master,slave=pty.openpty()
    try:
        fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",22,100,0,0));original=termios.tcgetattr(slave)
        p=subprocess.Popen([rit,"-C",str(root),"reflog","--tui"],stdin=slave,stdout=slave,stderr=slave)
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
            wait(b"Enter inspect")
            os.write(master,b"j");wait(b"> "+first.encode())
            os.write(master,b"\r");wait(b"v/Enter view")
            os.write(master,b"v");wait(b"old decision")
            os.write(master,b"\x1b");wait(b"v/Enter view")
            # Remove only the disposable historical loose blob: no fallback to dirty bytes.
            object_path=root/".git/objects"/old_oid[:2]/old_oid[2:]
            parked=root/".git"/"parked-historical-blob"
            object_path.rename(parked)
            try:
                os.write(master,b"v");failed=wait(b"Preview unavailable:")
                assert b"uncommitted worktree" not in failed
                os.write(master,b"\x1b");wait(b"v/Enter view")
            finally:
                parked.rename(object_path)
            os.write(master,b"j");wait(b"b.bin")
            os.write(master,b"\r");wait(b"binary or terminal-unsafe content omitted")
            os.write(master,b"\x1b");wait(b"v/Enter view")
            os.write(master,b"j");wait(b"c.txt")
            os.write(master,b"j");wait(b"d.txt")
            os.write(master,b"v");wait(b"CRLF displayed as LF")
            os.write(master,b"\x1b");wait(b"v/Enter view")
            os.write(master,b"v");wait(b"blob "+same_oid)
            os.write(master,b"\x1b");wait(b"v/Enter view")
            os.write(master,b"\x1b");wait(b"> "+first.encode())
            os.write(master,b"q");wait(b"\x1b[?1049l")
            assert p.wait(timeout=4)==0 and termios.tcgetattr(slave)==original
        finally:
            if p.poll() is None:p.kill();p.wait()
    finally:os.close(master);os.close(slave)
    assert old.read_text()=="uncommitted worktree"
    assert (root/".git/index").read_bytes()==index and git("rev-parse","HEAD")==tip
print("PASS reflog file PTY opens historical text, binary omission and CRLF; restores file focus, returns focus and preserves HEAD/index/dirty bytes/termios")

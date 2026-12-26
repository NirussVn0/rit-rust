"""Actual native refs/history/tree, exact selected historical commit and no checkout."""
import errno,fcntl,os,pty,select,struct,subprocess,sys,tempfile,termios,time
from pathlib import Path
rit=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-history-") as t:
    os.environ.update(GIT_CONFIG_GLOBAL=os.devnull,GIT_CONFIG_NOSYSTEM="1",GIT_TERMINAL_PROMPT="0")
    root=Path(t)
    def git(*args):return subprocess.check_output(["git","-C",str(root),*args],stderr=subprocess.DEVNULL).decode().strip()
    git("init","-b","main");git("config","user.name","Oracle");git("config","user.email","oracle@example.invalid")
    f=root/"a";f.write_text("base-role-content")
    git("add","a");git("commit","-m","base")
    f.write_text("index-role-content");git("add","a");f.write_text("worktree-role-content")
    (root/"new").write_text("untracked-role-content")
    git("stash","push","-u");stash=git("rev-parse","refs/stash")
    roles=[git("rev-parse",stash+suffix) for suffix in ("","^1","^2","^3")]
    f.write_text("dirty-after-stash")
    index=(root/".git/index").read_bytes();tip=git("rev-parse","HEAD")
    for width in (40,60,100):
        def row(i,role):
            return b"> "+(role.encode()+b" "+roles[i][:12].encode() if width<72 else roles[i].encode()+b" "+role.encode())
        master,slave=pty.openpty()
        try:
            fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",22,width,0,0));original=termios.tcgetattr(slave)
            p=subprocess.Popen([rit,"-C",str(root),"stash","inspect",stash,"--tui"],stdin=slave,stdout=slave,stderr=slave)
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
                for i,role in enumerate(("worktree","base","index","untracked")):
                    if i:
                        os.write(master,b"j");wait(row(i,role))
                    os.write(master,b"\r");wait(b"v/Enter view")
                    os.write(master,b"v");screen=wait((role+"-role-content").encode())
                    assert b"dirty-after-stash" not in screen
                    os.write(master,b"\x1b");wait(b"v/Enter view")
                    os.write(master,b"\x1b");wait(row(i,role))
                os.write(master,b"q");wait(b"\x1b[?1049l")
                assert p.wait(timeout=4)==0 and termios.tcgetattr(slave)==original
            finally:
                if p.poll() is None:p.kill();p.wait()
        finally:os.close(master);os.close(slave)
    assert f.read_text()=="dirty-after-stash" and git("rev-parse","refs/stash")==stash
    assert (root/".git/index").read_bytes()==index and git("rev-parse","HEAD")==tip
print("PASS exact stash role browse: worktree, base, index, untracked, focus, termios and repository preserved")

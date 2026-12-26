"""Registered host TUI: real PTY, immutable ID and metadata-only health."""
import errno,fcntl,os,pty,select,struct,subprocess,sys,tempfile,termios,time
from pathlib import Path
host=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-managed-tui-") as d:
    root=Path(d);(root/"repos").mkdir()
    def run(*args):
        return subprocess.check_output([host,"--root",str(root/"repos"),*args],cwd=root,stderr=subprocess.DEVNULL).decode().strip()
    org=run("policy","--database","policy.sqlite","org","team")
    run("managed","--database","policy.sqlite","init")
    repo=run("managed","--database","policy.sqlite","create","--org",org,"one")
    before=run("managed","--database","policy.sqlite","list")
    assert repo in before and "team/one" in before
    plain=run("managed","--database","policy.sqlite","tui")
    assert "team/one" in plain and "Pack integrity not scanned" in plain
    master,slave=pty.openpty()
    try:
        fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",24,110,0,0));original=termios.tcgetattr(slave)
        proc=subprocess.Popen([host,"--root",str(root/"repos"),"managed","--database","policy.sqlite","tui"],cwd=root,stdin=slave,stdout=slave,stderr=slave)
        def wait(needle):
            out=bytearray();deadline=time.monotonic()+4
            while time.monotonic()<deadline:
                if select.select([master],[],[],.1)[0]:
                    try:out.extend(os.read(master,8192))
                    except OSError as e:
                        if e.errno==errno.EIO:break
                        raise
                    if needle in out:return
            raise AssertionError((needle,bytes(out)[-1600:]))
        try:
            wait(b"managed registry")
            os.write(master,b"l")
            wait(b"Immutable repository ID")
            os.write(master,b"s")
            os.write(master,b"q")
            wait(b"\x1b[?1049l")
            assert proc.wait(timeout=4)==0
            assert termios.tcgetattr(slave)==original
        finally:
            if proc.poll() is None:proc.kill();proc.wait()
    finally:os.close(master);os.close(slave)
    assert run("managed","--database","policy.sqlite","list")==before
print("Managed registry actual TUI metadata/ID, read-only shortcut and terminal restoration PASS")

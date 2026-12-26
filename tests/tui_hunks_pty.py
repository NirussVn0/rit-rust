"""Actual native hunk TUI: CRLF, missing final newline, cancel, paste, stale worktree."""
import errno,fcntl,os,pty,select,struct,subprocess,sys,tempfile,termios,time
from pathlib import Path
rit=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-hunk-pty-") as d:
    root=Path(d)
    def git(*args):return subprocess.check_output(["git","-C",str(root),*args],stderr=subprocess.DEVNULL)
    git("init","-b","main")
    git("config","user.name","Oracle");git("config","user.email","oracle@example.invalid")
    lines=[f"line-{n:02}".encode() for n in range(1,41)]
    content=lambda entries:b"\r\n".join(entries)
    file=root/"sample.txt";file.write_bytes(content(lines));git("add","sample.txt");git("commit","-m","base")
    edited=lines.copy();edited[1]=b"first-change";edited[35]=b"second-change"
    file.write_bytes(content(edited))
    selected=lines.copy();selected[1]=edited[1]
    master,slave=pty.openpty()
    try:
        fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",26,120,0,0))
        original=termios.tcgetattr(slave)
        proc=subprocess.Popen([rit,"-C",str(root),"tui"],stdin=slave,stdout=slave,stderr=slave)
        def wait(needle):
            out=bytearray();deadline=time.monotonic()+5
            while time.monotonic()<deadline:
                if select.select([master],[],[],0.1)[0]:
                    try:out.extend(os.read(master,8192))
                    except OSError as e:
                        if e.errno==errno.EIO:break
                        raise
                    if needle in out:return
            raise AssertionError((needle,bytes(out)[-1600:]))
        try:
            wait(b"sample.txt")
            os.write(master,b"v");wait(b"Hunk 1/2")
            os.write(master,b"s");wait(b"CONFIRM STAGE SELECTED HUNK")
            os.write(master,b"\x1b[200~\r\x1b[201~")
            time.sleep(.1);assert git("show",":sample.txt")==content(lines)
            os.write(master,b"\x1b");wait(b"Hunk stage canceled")
            assert git("show",":sample.txt")==content(lines)
            os.write(master,b"s");wait(b"CONFIRM STAGE SELECTED HUNK")
            os.write(master,b"\r");wait(b"Stage hunk completed")
            assert git("show",":sample.txt")==content(selected)
            assert file.read_bytes()==content(edited)
            os.write(master,b"v");wait(b"Hunk 1/1")
            os.write(master,b"s");wait(b"CONFIRM STAGE SELECTED HUNK")
            edited[35]=b"stale-change";file.write_bytes(content(edited))
            before=git("show",":sample.txt")
            os.write(master,b"\r");wait(b"stale view")
            assert git("show",":sample.txt")==before
            assert file.read_bytes()==content(edited)
            os.write(master,b"q");wait(b"\x1b[?1049l")
            assert proc.wait(timeout=4)==0
            assert termios.tcgetattr(slave)==original
        finally:
            if proc.poll() is None:proc.kill();proc.wait()
    finally:os.close(master);os.close(slave)
print("Actual hunk PTY split, cancel/paste, one of two exact CRLF hunks, missing-final-newline and stale worktree refusal PASS")

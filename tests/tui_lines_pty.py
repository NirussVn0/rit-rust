"""Actual selected typed-line stage: remove-only then add-only, cancel/paste and stale."""
import errno,fcntl,os,pty,select,struct,subprocess,sys,tempfile,termios,time
from pathlib import Path
rit=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-lines-pty-") as d:
    root=Path(d)
    def git(*args):return subprocess.check_output(["git","-C",str(root),*args],stderr=subprocess.DEVNULL)
    git("init","-b","main");git("config","user.name","Oracle");git("config","user.email","oracle@example.invalid")
    file=root/"sample.txt";base=b"prefix\r\nold\r\nsuffix";changed=b"prefix\r\nnew\r\nsuffix"
    file.write_bytes(base);git("add","sample.txt");git("commit","-m","base");file.write_bytes(changed)
    master,slave=pty.openpty()
    try:
        fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",26,120,0,0));original=termios.tcgetattr(slave)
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
            raise AssertionError((needle,bytes(out)[-2000:]))
        try:
            wait(b"sample.txt")
            os.write(master,b"v");wait(b"Hunk 1/1")
            os.write(master,b"L");wait(b"LINE")
            os.write(master,b" ");wait(b"1 marked")
            os.write(master,b"s");wait(b"CONFIRM STAGE")
            os.write(master,b"\x1b[200~\r\x1b[201~");time.sleep(.1)
            assert git("show",":sample.txt")==base
            os.write(master,b"\x1b");wait(b"Line stage canceled")
            assert git("show",":sample.txt")==base
            os.write(master,b"s");wait(b"CONFIRM STAGE")
            os.write(master,b"\r");wait(b"Line stage completed")
            assert git("show",":sample.txt")==b"prefix\r\nsuffix"
            assert file.read_bytes()==changed
            os.write(master,b"v");wait(b"Hunk 1/1")
            os.write(master,b"L");wait(b"LINE")
            os.write(master,b" ");wait(b"1 marked")
            os.write(master,b"s");wait(b"CONFIRM STAGE")
            os.write(master,b"\r");wait(b"Line stage completed")
            assert git("show",":sample.txt")==changed
            assert file.read_bytes()==changed
            # No mutation while displaying a snapshot; externally edited bytes invalidate it.
            file.write_bytes(b"prefix\r\nlast\r\nsuffix")
            # Reopen view to observe new worktree (read-only expected HEAD/index unchanged).
            os.write(master,b"v");wait(b"Hunk 1/1")
            os.write(master,b"L");wait(b"LINE")
            os.write(master,b" ");wait(b"1 marked")
            os.write(master,b"s");wait(b"CONFIRM STAGE")
            file.write_bytes(b"prefix\r\nchanged again\r\nsuffix")
            os.write(master,b"\r");wait(b"stale view")
            assert git("show",":sample.txt")==changed
            assert file.read_bytes()==b"prefix\r\nchanged again\r\nsuffix"
            os.write(master,b"q");wait(b"\x1b[?1049l");assert proc.wait(timeout=4)==0
            assert termios.tcgetattr(slave)==original
        finally:
            if proc.poll() is None:proc.kill();proc.wait()
    finally:os.close(master);os.close(slave)
print("Actual line PTY remove/add-only CRLF, confirm/cancel/paste, stale worktree refusal PASS")

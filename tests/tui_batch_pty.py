"""Actual CLI batch confirmation/cancel, hidden marks, unstage, stale index gate."""
import errno
import fcntl
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time

rit=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-batch-pty-") as d:
    work=Path(d)/"work"
    subprocess.run([rit,"init",str(work)],check=True,capture_output=True)
    for name in ("aa.txt","bb.txt","cc.txt"):(work/name).write_text(name+"\n")
    def index():
        return subprocess.check_output(["git","-C",str(work),"ls-files","--stage"])
    master,slave=pty.openpty()
    try:
        fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",24,120,0,0))
        original=termios.tcgetattr(slave)
        proc=subprocess.Popen([rit,"-C",str(work),"tui"],stdin=slave,stdout=slave,stderr=slave)
        def wait(needle):
            output=bytearray(); deadline=time.monotonic()+4
            while time.monotonic()<deadline:
                if select.select([master],[],[],0.1)[0]:
                    try:output.extend(os.read(master,8192))
                    except OSError as e:
                        if e.errno==errno.EIO:break
                        raise
                    if needle in output:return
            raise AssertionError((needle,bytes(output)[-1000:]))
        try:
            wait(b"aa.txt")
            os.write(master,b" j ")
            wait(b"2 marked")
            os.write(master,b"/aa\r")
            wait(b"/aa")
            os.write(master,b"S")
            wait(b"1 hidden by filter/tree")
            assert index()==b""
            os.write(master,b"\x1b")
            wait(b"Marked stage canceled")
            assert index()==b""
            os.write(master,b"S")
            wait(b"Confirm stage 2 marked files")
            os.write(master,b"\r")
            wait(b"Stage completed: 2 marked files")
            assert b"aa.txt" in index() and b"bb.txt" in index() and b"cc.txt" not in index()
            os.write(master,b"u")
            wait(b"Unstage completed")
            assert b"aa.txt" not in index() and b"bb.txt" in index()
            assert (work/"aa.txt").read_text()=="aa.txt\n"
            subprocess.run(["git","-C",str(work),"add","cc.txt"],check=True,capture_output=True)
            before=index()
            os.write(master,b"s")
            wait(b"stale")
            assert index()==before and b"aa.txt" not in before
            os.write(master,b"q")
            wait(b"\x1b[?1049l")
            assert proc.wait(timeout=4)==0
            assert termios.tcgetattr(slave)==original
        finally:
            if proc.poll() is None:proc.kill();proc.wait()
    finally:os.close(master);os.close(slave)
print("Actual PTY hidden marks, cancel, atomic batch, unstage and stale-index refusal PASS")

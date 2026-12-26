"""Run the actual binaries with a real pseudo-terminal, not only the example."""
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

def interactive(argv, expect, stage=False):
    master, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))
        original = termios.tcgetattr(slave)
        proc = subprocess.Popen(argv, stdin=slave, stdout=slave, stderr=slave)
        def wait(needle):
            output = bytearray()
            deadline = time.monotonic()+4
            while time.monotonic()<deadline:
                if select.select([master],[],[],0.1)[0]:
                    try: output.extend(os.read(master,8192))
                    except OSError as e:
                        if e.errno==errno.EIO: break
                        raise
                    if needle in output: return
            raise AssertionError((needle,bytes(output)))
        try:
            wait(expect)
            if stage:
                os.write(master,b"l")
                wait(b"UNSTAGED")
                os.write(master,b"s")
                wait(b"Stage completed")
            os.write(master,b"?")
            wait(b"Keyboard commands")
            fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack("HHHH",14,48,0,0))
            os.write(master,b"d")
            os.write(master,b"q")
            wait(b"\x1b[?1049l")
            assert proc.wait(timeout=4)==0
            assert termios.tcgetattr(slave)==original
        finally:
            if proc.poll() is None: proc.kill();proc.wait()
    finally:
        os.close(master);os.close(slave)

rit,host=(str(Path(p).resolve()) for p in sys.argv[1:3])
with tempfile.TemporaryDirectory(prefix="rit-tui-cli-") as t:
    base=Path(t); work=base/"work"; root=base/"host"; root.mkdir()
    subprocess.run([rit,"init",str(work)],check=True,capture_output=True)
    (work/"src").mkdir(); (work/"src"/"hello.rs").write_text("fn main() {}\n")
    subprocess.run([host,"--root",str(root),"create","demo"],check=True,capture_output=True)
    interactive([rit,"-C",str(work),"tui"],b"src",stage=True)
    staged = subprocess.check_output(["git","-C",str(work),"show",":src/hello.rs"])
    assert staged == b"fn main() {}\n"
    interactive([host,"--root",str(root),"tui"],b"demo")
    assert b"hello.rs" in subprocess.check_output([rit,"-C",str(work),"tui"],stdin=subprocess.DEVNULL)
    assert b"demo" in subprocess.check_output([host,"--root",str(root),"tui"],stdin=subprocess.DEVNULL)
print("Actual rit staging/preview and rithost TUI PTY plus plain snapshots PASS")

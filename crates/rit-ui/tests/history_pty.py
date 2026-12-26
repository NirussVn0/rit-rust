"""Run against target/debug/examples/history. Exercises read-only UI through a real PTY."""
import os
import fcntl
import pty
import select
import struct
import subprocess
import sys
import termios
import time

def size(fd, rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

exe = sys.argv[1]
plain = subprocess.check_output([exe], stdin=subprocess.DEVNULL)
assert b"1111111111111111 first commit" in plain and b"\x1b" not in plain
master, slave = pty.openpty()
size(slave, 18, 80)
orig = termios.tcgetattr(slave)
proc = subprocess.Popen([exe], stdin=slave, stdout=slave, stderr=slave)
def expect(marker):
    buf = bytearray()
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        if select.select([master], [], [], .05)[0]:
            buf.extend(os.read(master, 8192))
            if marker in buf:
                return
    raise AssertionError((marker, bytes(buf)))
try:
    expect(b"first commit")
    assert plain.find(b"parents:") >= 0
    os.write(master,b"\t")
    expect(b"Refs |")
    os.write(master,b"\r")
    expect(b"Parents: 1111111111111111 3333333333333333")
    # Parent #2 is shown; the omitted parent is marked as outside this prefix.
    os.write(master,b"j")
    expect(b"> #2 333333333333 retained history | -> root")
    os.write(master,b"\r")
    expect(b"ancient.rs")
    os.write(master,b"l")
    expect(b"mode 100644")
    os.write(master,b"\x1b")
    expect(b"> #2 333333333333 retained history | -> root")
    size(slave, 5, 20)
    os.write(master,b"k")
    expect(b"> 222222222222")
    os.write(master,b"q")
    expect(b"\x1b[?1049l")
    assert proc.wait(timeout=3)==0 and termios.tcgetattr(slave)==orig
finally:
    if proc.poll() is None: proc.kill();proc.wait()
    os.close(master);os.close(slave)
print("PASS refs → exact commit → historical tree → back, compact viewport, terminal restoration")

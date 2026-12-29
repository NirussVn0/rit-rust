"""Run the real terminal: compact layout, marked navigation, and hidden action guards."""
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


def expect(master, *needles):
    screen = bytearray()
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if not select.select([master], [], [], 0.1)[0]:
            continue
        try:
            screen.extend(os.read(master, 65_536))
        except OSError as error:
            if error.errno == errno.EIO:
                break
            raise
        if all(needle in screen for needle in needles):
            return bytes(screen).rsplit(b"\x1b[2J", 1)[-1]
    raise AssertionError((needles, bytes(screen)[-1400:]))


def resize(slave, width, height):
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))


rit = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="rit-marks-pty-") as temp:
    work = Path(temp) / "work"
    subprocess.run([rit, "init", str(work)], check=True, capture_output=True)
    for name in ("aa.txt", "bb.txt", "cc.txt"):
        (work / name).write_text(name + "\n")
    index = work / ".git" / "index"

    def index_bytes():
        return index.read_bytes() if index.exists() else None

    master, slave = pty.openpty()
    try:
        resize(slave, 12, 3)
        original = termios.tcgetattr(slave)
        proc = subprocess.Popen([rit, "-C", str(work), "tui"],
                                stdin=slave, stdout=slave, stderr=slave,
                                env={**os.environ, "NO_COLOR": "1"})
        try:
            expect(master, b"Resize / q")
            initial = index_bytes()
            os.write(master, b"s")
            expect(master, b"Resize / q")
            assert index_bytes() == initial, "stage dispatched with invisible selection"

            # Help is a modal: even in a short terminal its last commands are
            # reachable without changing the selected file, marks, or index.
            resize(slave, 40, 8)
            os.write(master, b".")
            expect(master, b"TREE", b"aa.txt")
            os.write(master, b"?")
            expect(master, b"Keyboard commands")
            os.write(master, b"j\x1b[Bjjjjjjjj")
            expect(master, b"v: typed unstaged diff")
            os.write(master, b"Ssu vm/d\r")
            expect(master, b"Esc/? back")
            assert index_bytes() == initial
            os.write(master, b"k\x1b[Akkkkkkkk")
            expect(master, b"Keyboard commands")
            os.write(master, b"\x1b")
            expect(master, b"TREE", b">[ ]  ? aa.txt", b"0 marked")

            resize(slave, 80, 24)
            os.write(master, b".")
            expect(master, b"TREE", b"DETAIL")
            os.write(master, b"?")
            expect(master, b"Keyboard commands", b"v: typed unstaged diff")
            os.write(master, b"j\x1b[Bs?")
            expect(master, b"TREE", b">[ ]  ? aa.txt", b"0 marked", b"v diff")
            assert index_bytes() == initial

            resize(slave, 40, 12)
            os.write(master, b".")
            expect(master, b"TREE", b"aa.txt", b"m:marks")
            os.write(master, b" jj m")
            frame = expect(master, b"MARKED", b"2 marked", b"cc.txt")
            assert b"aa.txt" in frame and b"bb.txt" not in frame, frame
            assert b">[x]" in frame
            os.write(master, b"n")
            frame = expect(master, b">[x]  ? aa.txt", b"MARKED")
            assert b"bb.txt" not in frame
            os.write(master, b"N")
            expect(master, b">[x]  ? cc.txt", b"MARKED")
            os.write(master, b"\x1b[200~mnNsuS \r\x1b[201~")
            expect(master, b">[x]  ? cc.txt", b"MARKED", b"2 marked")
            assert index_bytes() == initial

            resize(slave, 80, 24)
            os.write(master, b"/aa\r")
            expect(master, b"MARKED", b"/aa", b"DETAIL")
            os.write(master, b"S")
            expect(master, b"Confirm stage 2 marked files", b"1 hidden by filter/tree")
            resize(slave, 12, 3)
            os.write(master, b"\r")
            expect(master, b"Resize / Esc")
            assert index_bytes() == initial, "batch confirmed while invisible"

            resize(slave, 120, 40)
            os.write(master, b".")
            expect(master, b"Confirm stage 2 marked files", b"Enter stage all")
            os.write(master, b"\x1b")
            expect(master, b"Marked stage canceled", b"2 marked")
            assert index_bytes() == initial
            os.write(master, b"S")
            expect(master, b"Confirm stage 2 marked files", b"Enter stage all")
            os.write(master, b"\r")
            expect(master, b"Stage completed: 2 marked files", b"No marked files match")
            staged = subprocess.check_output(["git", "-C", str(work), "ls-files", "--stage"])
            assert b"aa.txt" in staged and b"cc.txt" in staged and b"bb.txt" not in staged

            os.write(master, b"m")
            expect(master, b"TREE", b"aa.txt")
            staged_index = index_bytes()
            resize(slave, 12, 3)
            os.write(master, b"u")
            expect(master, b"Resize / q")
            assert index_bytes() == staged_index, "unstage dispatched with invisible selection"
            resize(slave, 80, 24)
            os.write(master, b".")
            expect(master, b"TREE", b"DETAIL")
            os.write(master, b"?")
            expect(master, b"Keyboard commands")
            os.write(master, b"q")
            expect(master, b"\x1b[?1049l")
            assert proc.wait(timeout=5) == 0
            assert termios.tcgetattr(slave) == original
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    finally:
        os.close(master)
        os.close(slave)
print("Actual modal help/marked navigation, 12/40/80/120-column resize, index guards and terminal restoration PASS")

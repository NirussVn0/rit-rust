"""Linux PTY smoke: cargo build -p rit-ui --example tree
then python3 crates/rit-ui/tests/pty_smoke.py target/debug/examples/tree
"""
import errno
import fcntl
import os
import pty
import select
import struct
import subprocess
import sys
import termios
import time

exe = sys.argv[1]
plain = subprocess.check_output([exe], stdin=subprocess.DEVNULL)
assert b"RIT Tree Demo" in plain and b"M src/main.rs" in plain
assert b"\x1b" not in plain
master, slave = pty.openpty()
try:
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 20, 100, 0, 0))
    original = termios.tcgetattr(slave)
    proc = subprocess.Popen([exe], stdin=slave, stdout=slave, stderr=slave)
    def wait_for(needle, timeout=3):
        data = bytearray()
        until = time.monotonic() + timeout
        while time.monotonic() < until:
            if select.select([master], [], [], 0.1)[0]:
                try:
                    data.extend(os.read(master, 8192))
                except OSError as e:
                    if e.errno == errno.EIO:
                        break
                    raise
                if needle in data:
                    return bytes(data)
        raise AssertionError(f"missing {needle!r}: {bytes(data)!r}")
    try:
        wait_for(b"RIT Tree Demo")
        os.write(master, b"/smain\r")
        wait_for(b"/smain")
        os.write(master, b"l ")
        wait_for(b"1 marked")
        os.write(master, b"s?")
        wait_for(b"Keyboard commands")
        os.write(master, b"q")
        wait_for(b"\x1b[?1049l")
        assert proc.wait(timeout=3) == 0
        assert termios.tcgetattr(slave) == original, "terminal attributes not restored"
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
finally:
    os.close(master)
    os.close(slave)
print("PTY: interactive search, mark, help, quit, terminal restoration PASS")

# An explicitly enabled callback works on only a selected file. The fixture
# simulates the callback result, not an actual Git index mutation.
assert subprocess.check_output([exe, "--actions"], stdin=subprocess.DEVNULL) == plain
master, slave = pty.openpty()
try:
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 20, 100, 0, 0))
    original = termios.tcgetattr(slave)
    proc = subprocess.Popen([exe, "--actions"], stdin=slave, stdout=slave, stderr=slave)
    try:
        entry = wait_for(b"s stage selected")
        assert b"\x1b[?2004h" in entry
        os.write(master, b"/\x1b[200~smain\x1b[201~\r")
        wait_for(b"/smain")
        os.write(master, b"s")
        wait_for(b"Select a file to stage")
        os.write(master, b"l ")
        wait_for(b"Lazy preview of src/main.rs")
        # Enter bracketed paste while no search field is active. The literal
        # s cannot invoke the stage callback. Help redraw retains feedback,
        # so a mistaken action would still be visible in its final footer.
        os.write(master, b"\x1b[200~s\x1b[201~?")
        frame = wait_for(b"Keyboard commands")
        # Help has its own footer; wait for the complete modal frame.
        frame += wait_for(b"Esc/? back") if b"Esc/? back" not in frame.split(b"Keyboard commands")[-1] else b""
        assert b"Stage action completed" not in frame
        assert b"Stage action error" not in frame
        os.write(master, b"?s")
        wait_for(b"Stage action completed: src/main.rs")
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"/slib\rls")
        wait_for(b"Stage action error: fixture refuses src/lib.rs")
        os.write(master, b"q")
        exit_frame = wait_for(b"\x1b[?1049l")
        assert b"\x1b[?2004l" in exit_frame
        assert proc.wait(timeout=3) == 0
        assert termios.tcgetattr(slave) == original
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
finally:
    os.close(master)
    os.close(slave)
print("PTY: paste guards, folder rejection, single-file callback, refresh, error display, non-TTY unchanged PASS")

# Typed alpha3 actions: batch confirmation includes marks hidden by the filter.
# This is a UI callback fixture; real atomic index behavior belongs to core tests.
assert subprocess.check_output([exe, "--repo-actions"], stdin=subprocess.DEVNULL) == plain
master, slave = pty.openpty()
try:
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 20, 100, 0, 0))
    original = termios.tcgetattr(slave)
    proc = subprocess.Popen([exe, "--repo-actions"], stdin=slave, stdout=slave, stderr=slave)
    try:
        wait_for(b"u unstage")
        os.write(master, b"/smain\rlu ")
        wait_for(b"Unstage completed: src/main.rs")
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"/slib\rl S")
        frame = wait_for(b"Enter stage all")
        assert b"Confirm stage 2 marked files" in frame
        assert b"1 hidden by filter/tree" in frame
        assert b"src/main.rs" in frame and b"src/lib.rs" in frame
        # Pasted newline must not authorize the batch.
        os.write(master, b"\x1b[200~\r\x1b[201~")
        frame = wait_for(b"Enter stage all")
        assert b"Stage completed" not in frame
        os.write(master, b"\x1b")
        wait_for(b"Marked stage canceled")
        os.write(master, b"S")
        wait_for(b"Confirm stage 2 marked files")
        os.write(master, b"\r")
        wait_for(b"Stage completed: 2 marked files")
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"/README\r S\r")
        frame = wait_for(b"Stage rejected (index unchanged): fixture rejects README.md")
        assert b"1 marked" in frame or b"1 marked" in wait_for(b"1 marked")
        os.write(master, b"q")
        wait_for(b"\x1b[?1049l")
        assert proc.wait(timeout=3) == 0
        assert termios.tcgetattr(slave) == original
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
finally:
    os.close(master)
    os.close(slave)
print("PTY: typed unstage, hidden-mark confirmation, pasted Enter blocked, cancel/apply/rejection PASS")

# Typed hunk UI; exact token/ID mapping checked by the fixture callback.
# This test does not mutate an actual Git index; root integration does that.
assert subprocess.check_output([exe, "--hunk-actions"], stdin=subprocess.DEVNULL) == plain
master, slave = pty.openpty()
try:
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 20, 100, 0, 0))
    original = termios.tcgetattr(slave)
    proc = subprocess.Popen([exe, "--hunk-actions"], stdin=slave, stdout=slave, stderr=slave)
    try:
        wait_for(b"v diff")
        os.write(master, b"/smain\rlv")
        frame = wait_for(b"Tab split/unified")
        assert b"INDEX (old)" in frame and b"WORKTREE (new)" in frame
        assert b"[CRLF]" in frame
        os.write(master, b"j")
        frame = wait_for(b"new second")
        assert b"Hunk 2/2 [ID 1]" in frame
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 20, 50, 0, 0))
        os.write(master, b"\t")
        frame = wait_for(b"OLD   NEW   DIFF")
        assert b"unified" in frame
        os.write(master, b"s")
        wait_for(b"CONFIRM STAGE SELECTED HUNK")
        os.write(master, b"\x1b[200~\r\x1b[201~")
        frame = wait_for(b"Enter stage hunk")
        assert b"Stage hunk completed" not in frame
        os.write(master, b"\x1b")
        wait_for(b"Hunk stage canceled")
        os.write(master, b"s\r")
        wait_for(b"Stage hunk completed:")
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 20, 100, 0, 0))
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"/README\rv")
        wait_for(b"binary fixture")
        os.write(master, b"s")
        wait_for(b"Stage unavailable: requires a complete text hunk")
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"/slib\rlvs\r")
        frame = wait_for(b"STALE VIEW")
        assert b"Stage hunk rejected (stale view" in frame
        os.write(master, b"vs")
        frame = wait_for(b"STALE VIEW")
        assert b"Stage hunk completed" not in frame
        os.write(master, b"q")
        wait_for(b"\x1b[?1049l")
        assert proc.wait(timeout=3) == 0
        assert termios.tcgetattr(slave) == original
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
finally:
    os.close(master)
    os.close(slave)
print("PTY: typed split/narrow diff, exact selected hunk, paste/cancel, binary refusal, stale lockout PASS")

# Raw line identities across hunks; callbacks never parse display strings.
assert subprocess.check_output([exe, "--line-actions"], stdin=subprocess.DEVNULL) == plain
master, slave = pty.openpty()
try:
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 20, 100, 0, 0))
    original = termios.tcgetattr(slave)
    proc = subprocess.Popen([exe, "--line-actions"], stdin=slave, stdout=slave, stderr=slave)
    try:
        wait_for(b"v diff")
        os.write(master, b"/smain\rlvL")
        frame = wait_for(b"Space mark")
        assert b"LINE STAGING" in frame and b"CTX #0" in frame
        assert b"INDEX (old)" not in frame.split(b"LINE STAGING")[-1]
        os.write(master, b"k ")
        wait_for(b"Context row is not a selectable change")
        os.write(master, b"jj ] s")
        frame = wait_for(b"Enter stage lines")
        assert b"CONFIRM STAGE SELECTED LINES" in frame
        assert b"2 marked" in frame and b"1 in other hunks" in frame
        assert b"ID 0:2" in frame and b"ID 1:0" in frame
        os.write(master, b"\x1b[200~\r\x1b[201~")
        frame = wait_for(b"Enter stage lines")
        assert b"Line stage completed" not in frame
        os.write(master, b"\x1b")
        wait_for(b"Line stage canceled; selection retained")
        os.write(master, b"s\r")
        wait_for(b"Line stage completed: 2 changes")
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"/README\rvL")
        wait_for(b"Line stage unavailable: requires a complete text diff")
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"\x1b")
        time.sleep(0.15)
        os.write(master, b"/slib\rlvL s\r")
        frame = wait_for(b"STALE VIEW")
        assert b"Line stage rejected (stale view" in frame
        os.write(master, b"vs")
        frame = wait_for(b"STALE VIEW")
        assert b"Line stage completed" not in frame
        os.write(master, b"q")
        wait_for(b"\x1b[?1049l")
        assert proc.wait(timeout=3) == 0
        assert termios.tcgetattr(slave) == original
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
finally:
    os.close(master)
    os.close(slave)
print("PTY: raw line IDs across hunks, context refusal, paste/cancel, binary refusal, stale lockout PASS")

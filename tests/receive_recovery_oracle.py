"""Test-only durable intent with stock Git as the ref CAS oracle. No listener."""
import os
import signal
import sqlite3
import subprocess
import tempfile
from pathlib import Path


def git(root, *args):
    return subprocess.check_output(["git", "-C", root, *args], text=True).strip()


def attempt(root, old, new, payload, stop=None):
    db = sqlite3.connect(root / "journal.sqlite")
    db.execute("pragma synchronous=FULL")
    try:
        with db:
            row = db.execute("select old,new,payload,done from intent where op=1").fetchone()
            if row and row[:3] != (old, new, payload):
                return "identity conflict"
            if not db.execute("select allowed from policy").fetchone()[0]:
                return "denied"
            if row and row[3]:
                return "receipt"
            if not row:
                db.execute("insert into intent values(1,?,?,?,0)", (old, new, payload))
        if stop == "intent":
            os.kill(os.getpid(), signal.SIGKILL)
        # No proof of authorship after an interrupted CAS. Never infer success.
        if git(root, "rev-parse", "refs/heads/main") != old:
            return "reconcile"
        git(root, "update-ref", "refs/heads/main", new, old)
        if stop == "ref":
            os.kill(os.getpid(), signal.SIGKILL)
        with db:
            db.execute("insert into audit values(1)")
            db.execute("update intent set done=1 where op=1")
        return "receipt"
    finally:
        db.close()


def run(mode):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git(root, "init", "-q", "-b", "main")
        for message in ("old", "new"):
            git(root, "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                "commit", "-q", "--allow-empty", "-m", message)
        old, new = git(root, "rev-parse", "HEAD~1"), git(root, "rev-parse", "HEAD")
        git(root, "update-ref", "refs/heads/main", old, new)
        db = sqlite3.connect(root / "journal.sqlite")
        db.executescript("create table policy(allowed); insert into policy values(1);"
                         "create table intent(op primary key,old,new,payload,done);"
                         "create table audit(op primary key);")
        db.close()
        if mode == "audit":
            with sqlite3.connect(root / "journal.sqlite") as db:
                db.execute("create trigger refuse before insert on audit begin select raise(abort,'refused'); end")
            try:
                attempt(root, old, new, "A")
            except sqlite3.IntegrityError:
                pass
            else:
                raise AssertionError("audit failure hidden")
        else:
            pid = os.fork()
            if not pid:
                attempt(root, old, new, "A", "ref" if mode == "ref" else "intent")
                os._exit(1)
            assert os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]) == -signal.SIGKILL
        assert attempt(root, old, new, "B") == "identity conflict"
        if mode == "revoke":
            with sqlite3.connect(root / "journal.sqlite") as db:
                db.execute("update policy set allowed=0")
        if mode == "stale":
            git(root, "update-ref", "refs/heads/main", new, old)
        expected = {"intent": "receipt", "revoke": "denied"}.get(mode, "reconcile")
        assert attempt(root, old, new, "A") == expected
        assert attempt(root, old, new, "A") == expected
        with sqlite3.connect(root / "journal.sqlite") as db:
            assert db.execute("select count(*) from audit").fetchone()[0] == int(mode == "intent")
            assert db.execute("select done from intent").fetchone()[0] == int(mode == "intent")
        assert git(root, "rev-parse", "HEAD") == (old if mode == "revoke" else new)


if __name__ == "__main__":
    for case in ("intent", "ref", "stale", "revoke", "audit"):
        run(case)
    print("PASS 5 disposable receive recovery oracle cases")

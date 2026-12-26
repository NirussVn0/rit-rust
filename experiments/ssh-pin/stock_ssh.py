"""Stock Git+OpenSSH clone, isolated temporary keys/config, pinned native fixture."""
import os
import pathlib
import subprocess as sp
import sys
import tempfile
from oracle import BODY, fixture

with tempfile.TemporaryDirectory() as tmp:
    d = pathlib.Path(tmp)
    identity = d / "id"
    sp.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", identity], check=True)
    for path in ("/other.git","/fixture.git"):
        with sp.Popen([sys.argv[1], "--oracle"], stdin=sp.PIPE, stdout=sp.PIPE, text=True) as server:
            server.stdin.write((d / "id.pub").read_text())
            server.stdin.close()
            port, host = server.stdout.readline().strip().split(" ", 1)
            (d / "known").write_text(f"[127.0.0.1]:{int(port)} {host}\n")
            cmd = f"ssh -F /dev/null -oBatchMode=yes -oIdentityAgent=none -oIdentitiesOnly=yes -oStrictHostKeyChecking=yes -oGlobalKnownHostsFile=/dev/null -oUserKnownHostsFile={d}/known -i {identity}"
            env = {**os.environ, "GIT_SSH_COMMAND": cmd, "GIT_CONFIG_NOSYSTEM":"1","GIT_CONFIG_GLOBAL":"/dev/null"}
            r = sp.run(["git", "-c", "protocol.version=0", "clone", "-q", f"ssh://fixture@127.0.0.1:{port}{path}", d/"out"], env=env, timeout=10)
            assert (r.returncode == 0) == (path == "/fixture.git")
            if r.returncode: assert not (d/"out").exists()
            assert server.wait(timeout=5)==0
    assert sp.check_output(["git","-C",d/"out","rev-parse","HEAD"]).decode().strip()==fixture()[0]
    assert (d/"out/hello.txt").read_bytes()==BODY
    def git(*args):
        return sp.check_output(["git","-C",d/"out",*args])
    assert git("rev-list","--count","HEAD").strip() == b"4"
    assert git("rev-parse","HEAD^1^") == git("rev-parse","HEAD^2^")
    for ref, expected in (("HEAD","merged"),("HEAD^1","left"),("HEAD^2","right")):
        assert git("show",ref+":state.txt") == (expected+"\n").encode()
        assert git("ls-tree","--name-only",ref).splitlines() == [b"hello.txt",b"state.txt"]
    assert (d/"out/state.txt").read_bytes()==b"merged\n"
    assert len(git("rev-list","--objects","HEAD").splitlines()) == 12
    sp.run(["git","-C",d/"out","fsck","--strict","--full"],check=True)
print("PASS stock Git + OpenSSH loopback clone, exact HEAD/bytes/fsck")

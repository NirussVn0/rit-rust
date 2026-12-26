"""Generate a deterministic synthetic full pack; stock Git is a test oracle only."""
import hashlib
import os
import pathlib
import subprocess
import tempfile
import zlib

BODY = b"RIT SSH fixture\n"


def fixture():
    objects = []

    def add(kind, data, tag):
        oid = hashlib.sha1(kind + b" " + str(len(data)).encode() + b"\0" + data).digest()
        size = len(data)
        prefix = [(tag << 4) | (size & 15)]
        size >>= 4
        while size:
            prefix[-1] |= 128
            prefix.append(size & 127)
            size >>= 7
        objects.append(bytes(prefix) + zlib.compress(data))
        return oid

    blob = add(b"blob", BODY, 3)
    tree = add(b"tree", b"100644 hello.txt\0" + blob, 2)
    who = b"Fixture <fixture@example.invalid> 1000000000 +0000"
    tip = add(b"commit", b"tree " + tree.hex().encode() + b"\nauthor " + who + b"\ncommitter " + who + b"\n\nfixture\n", 1)
    base = tip
    def child(label, parents):
        content = add(b"blob", label + b"\n", 3)
        tr = add(b"tree", b"100644 hello.txt\0" + blob + b"100644 state.txt\0" + content, 2)
        return add(b"commit", b"tree " + tr.hex().encode() + b"\n" +
                   b"".join(b"parent " + x.hex().encode() + b"\n" for x in parents) +
                   b"author " + who + b"\ncommitter " + who + b"\n\n" + label + b"\n", 1)
    left = child(b"left", [base])
    right = child(b"right", [base])
    tip = child(b"merged", [left, right])
    data = b"PACK" + (2).to_bytes(4, "big") + len(objects).to_bytes(4, "big") + b"".join(objects)
    return tip.hex(), data + hashlib.sha1(data).digest()


def check():
    tip, pack = fixture()
    with tempfile.TemporaryDirectory() as tmp:
        def git(*args, data=None):
            return subprocess.run(["git", "-C", tmp, *args], input=data,
                                  stdout=subprocess.PIPE, check=True).stdout
        git("init", "-q", "-b", "main")
        git("index-pack", "--strict", "--stdin", data=pack)
        git("update-ref", "refs/heads/main", tip)
        git("fsck", "--strict", "--full")
        assert git("rev-parse", "HEAD").decode().strip() == tip
        git("checkout-index", "--all")  # initially empty
        git("read-tree", "--reset", "-u", "HEAD")
        assert (pathlib.Path(tmp) / "hello.txt").read_bytes() == BODY
        peer = pathlib.Path(tmp) / "stream-peer"
        subprocess.run(["rustc", str(pathlib.Path(__file__).with_name("stream_oracle.rs")), "-o", str(peer)], check=True)
        pack_path = pathlib.Path(tmp) / "fixture.pack"
        pack_path.write_bytes(pack)
        clone = pathlib.Path(tmp) / "clone"
        env = {**os.environ, "GIT_SSH": str(peer), "GIT_SSH_VARIANT": "simple", "FIXTURE_PACK": str(pack_path)}
        subprocess.run(["git", "-c", "protocol.version=0", "clone", "-q", "fixture:/fixture.git", str(clone)], env=env, check=True)
        subprocess.run(["git", "-C", str(clone), "fsck", "--strict"], check=True)
        assert subprocess.check_output(["git", "-C", str(clone), "rev-parse", "HEAD"]).decode().strip() == tip
        assert (clone / "hello.txt").read_bytes() == BODY
    print("PASS stock Git synthetic pack oracle:", tip, len(pack), "bytes")


if __name__ == "__main__":
    check()

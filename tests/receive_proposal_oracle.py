"""Generate a real request with stock Git; never publish it. Requires rustc and Git."""
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import os
import subprocess
import tempfile
from threading import Thread

def pkt(data):
    return f"{len(data)+4:04x}".encode() + data

with tempfile.TemporaryDirectory() as tmp:
    p = Path(tmp)
    env = {**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
           "HOME": tmp, "GIT_TERMINAL_PROMPT": "0"}
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=p, env=env, timeout=10).strip()
    git("init", "-q", "-b", "main")
    def commit(n):
        (p/"sample").write_text(str(n))
        git("add", "sample")
        git("-c", "user.name=fixture", "-c", "user.email=f@example.invalid", "commit", "-qm", str(n))
        return git("rev-parse", "HEAD")
    old, new = commit(1), commit(2)
    received = []
    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def answer(self, data, kind):
            self.send_response(200)
            self.send_header("Content-Type", "application/x-git-receive-pack-" + kind)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        def do_GET(self):
            self.answer(pkt(b"# service=git-receive-pack\n")+b"0000"+
                        pkt(old+b" refs/heads/main\0report-status\n")+b"0000", "advertisement")
        def do_POST(self):
            received.append(self.rfile.read(int(self.headers["Content-Length"])))
            self.answer(pkt(b"unpack ok\n")+pkt(b"ng refs/heads/main fixture read only\n")+b"0000","result")
    with HTTPServer(("127.0.0.1", 0), Fixture) as server:
        t = Thread(target=server.serve_forever,daemon=True)
        t.start()
        try:
            outcome = subprocess.run(["git","push",f"http://127.0.0.1:{server.server_port}/fixture.git","main"],cwd=p,env=env,capture_output=True,timeout=10)
            assert outcome.returncode != 0 and b"fixture read only" in outcome.stderr
        finally:
            server.shutdown()
            t.join()
    assert len(received) == 1
    (p/"wire").write_bytes(received[0])
    src = Path(__file__).resolve().parents[1]/"crates/rit-host/src/receive.rs"
    import json
    (p/"check.rs").write_text('#[path='+json.dumps(str(src))+'] mod receive;\n'+
        'fn main(){let wire=std::fs::read("wire").unwrap(); let p=receive::parse(&wire,"refs/heads/main").unwrap(); println!("{} {} {}",p.expected,p.proposed,p.pack.len());}')
    subprocess.run(["rustc","--edition","2024","check.rs","-o","check"],cwd=p,check=True)
    a,b,n=subprocess.check_output([p/"check"],cwd=p).split()
    assert (a,b)==(old,new) and int(n)>32
    print("PASS: actual stock Git push packet parsed; fixture rejected publication")

"""Test-only stock Git upload-pack over TLS; RIT runtime is native.
A separate local fixture tests a single advertised branch and OFS delta packs.
"""
import http.server,os,secrets,ssl,subprocess,sys,tempfile,threading
from pathlib import Path
RIT=str(Path(sys.argv[1]).resolve())
def run(cwd,*args,env=None):
    e={**os.environ,"GIT_CONFIG_NOSYSTEM":"1","GIT_CONFIG_GLOBAL":"/dev/null",
       "GIT_AUTHOR_NAME":"Oracle","GIT_AUTHOR_EMAIL":"oracle@example.invalid",
       "GIT_COMMITTER_NAME":"Oracle","GIT_COMMITTER_EMAIL":"oracle@example.invalid",
       "GIT_TERMINAL_PROMPT":"0"}
    if env:e.update(env)
    result=subprocess.run(args,cwd=cwd,env=e,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=30)
    assert result.returncode==0,f"{args[0]} failed (exit {result.returncode})"
    return result.stdout
def pkt(b):return f"{len(b)+4:04x}".encode()+b
with tempfile.TemporaryDirectory(prefix="rit-stock-delta-") as t:
    root=Path(t)
    run(root,"openssl","req","-x509","-newkey","rsa:2048","-nodes","-keyout","ca.key","-out","ca.pem","-days","1","-subj","/CN=RIT test CA","-addext","basicConstraints=critical,CA:TRUE")
    run(root,"openssl","req","-new","-newkey","rsa:2048","-nodes","-keyout","server.key","-out","server.csr","-subj","/CN=fixture")
    (root/"server.ext").write_text("subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n")
    run(root,"openssl","x509","-req","-in","server.csr","-CA","ca.pem","-CAkey","ca.key","-CAcreateserial","-out","server.pem","-days","1","-extfile","server.ext")
    run(root,"git","init","-b","main","source");source=root/"source"
    lines=[f"row {i:04} content common\n" for i in range(400)]
    for i in range(7):
        lines[100+i]=f"changed fixture {i}\n"
        (source/"long.txt").write_text("".join(lines))
        run(source,"git","add","long.txt");run(source,"git","commit","-m",f"revision {i}")
    run(root,"git","clone","--bare","source","fixture.git")
    bare=root/"fixture.git"
    run(bare,"git","repack","-adf","--depth=16","--window=10")
    indices=list((bare/"objects/pack").glob("*.idx"));assert indices
    assert any(b"chain length" in run(bare,"git","verify-pack","-v",str(i)) for i in indices)
    tip=run(source,"git","rev-parse","HEAD")
    token=secrets.token_urlsafe(40)
    uploads=[]
    class Fixture(http.server.BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def authorized(self):
            return secrets.compare_digest(self.headers.get("Authorization",""),"Bearer "+token)
        def reply(self,data,ctype):
            self.send_response(200);self.send_header("Content-Type",ctype);self.send_header("Content-Length",str(len(data)));self.send_header("Cache-Control","no-store");self.end_headers();self.wfile.write(data)
        def do_GET(self):
            if not self.authorized():self.send_error(401);return
            if self.path!="/registered/1.git/info/refs?service=git-upload-pack":self.send_error(404);return
            data=run(root,"git","-c","protocol.version=0","upload-pack","--stateless-rpc","--advertise-refs",str(bare))
            self.reply(pkt(b"# service=git-upload-pack\n")+b"0000"+data,"application/x-git-upload-pack-advertisement")
        def do_POST(self):
            if not self.authorized():self.send_error(401);return
            if self.path!="/registered/1.git/git-upload-pack":self.send_error(404);return
            n=int(self.headers.get("Content-Length","0"));assert 0<n<16384
            body=self.rfile.read(n)
            p=subprocess.run(["git","-c","protocol.version=0","upload-pack","--stateless-rpc",str(bare)],cwd=root,input=body,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=15,check=True)
            uploads.append((body,p.stdout))
            self.reply(p.stdout,"application/x-git-upload-pack-result")
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Fixture)
    context=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER);context.load_cert_chain(root/"server.pem",root/"server.key")
    server.socket=context.wrap_socket(server.socket,server_side=True)
    thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
    try:
        url=f"https://127.0.0.1:{server.server_address[1]}/registered/1.git"
        run(root,RIT,"clone",url,"native","--ca-cert","ca.pem",env={"RIT_POLICY_TOKEN":token})
        native=root/"native"
        assert run(native,"git","rev-parse","HEAD")==tip
        assert (native/"long.txt").read_bytes()==(source/"long.txt").read_bytes()
        run(native,"git","fsck","--full","--strict")
        assert uploads and b"ofs-delta" in uploads[-1][0],"native client did not request advertised OFS delta"
        # Full imported pack must actually retain at least one delta (not loose-only).
        indexes=list((native/".git/objects/pack").glob("*.idx"))
        assert indexes and any(b"chain length" in run(native,"git","verify-pack","-v",str(i)) for i in indexes)
    finally:
        server.shutdown();server.server_close();thread.join(timeout=5)
print("Native HTTPS clone from stock upload-pack fixture with actual OFS deltas, exact HEAD/bytes/Git fsck PASS")

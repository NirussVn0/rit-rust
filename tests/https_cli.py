"""Registered HTTPS loopback with disposable test CA and exact IP SAN."""
import os
from pathlib import Path
import select
import subprocess
import sys
import ssl
import urllib.request
import urllib.error
import tempfile

RIT,HOST=(str(Path(p).resolve()) for p in sys.argv[1:3])
def run(cwd,*args,env=None,ok=True):
    e={**os.environ,"GIT_CONFIG_NOSYSTEM":"1","GIT_CONFIG_GLOBAL":"/dev/null",
       "GIT_AUTHOR_NAME":"Oracle","GIT_AUTHOR_EMAIL":"oracle@example.invalid",
       "GIT_COMMITTER_NAME":"Oracle","GIT_COMMITTER_EMAIL":"oracle@example.invalid",
       "GIT_TERMINAL_PROMPT":"0"}
    e.pop("RITHOST_TOKEN",None);e.pop("RIT_POLICY_TOKEN",None)
    if env:e.update(env)
    r=subprocess.run(args,cwd=cwd,env=e,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=20)
    assert (r.returncode==0)==ok, f"{args[0]}: unexpected exit {r.returncode}"
    return r.stdout.decode().strip()
def ca(root,name):
    run(root,"openssl","req","-x509","-newkey","rsa:2048","-nodes","-keyout",name+".key",
        "-out",name+".pem","-days","1","-subj","/CN="+name,"-addext","basicConstraints=critical,CA:TRUE")
    (root/(name+".key")).chmod(0o600)
def sign(root,name,san):
    run(root,"openssl","req","-new","-newkey","rsa:2048","-nodes","-keyout",name+".key",
        "-out",name+".csr","-subj","/CN=fixture")
    ext=root/(name+".ext");ext.write_text(f"subjectAltName=IP:{san}\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n")
    run(root,"openssl","x509","-req","-in",name+".csr","-CA","ca.pem","-CAkey","ca.key",
        "-CAcreateserial","-out",name+".pem","-days","1","-extfile",str(ext))
    (root/(name+".key")).chmod(0o600)
with tempfile.TemporaryDirectory(prefix="rit-https-") as t:
    root=Path(t);(root/"repos").mkdir()
    ca(root,"ca");ca(root,"wrong-ca");sign(root,"server","127.0.0.1");sign(root,"wrong-host","127.0.0.2")
    def policy(*args):return run(root,HOST,"--root","repos","policy","--database","policy.sqlite",*args)
    def managed(*args):return run(root,HOST,"--root","repos","managed","--database","policy.sqlite",*args)
    org=policy("org","sample");user=policy("user","person");policy("member-add",org,user)
    managed("init");repo=managed("create","--org",org,"demo")
    policy("grant-user",org,repo,user,"read")
    token=policy("issue-token",user,repo,"read","--ttl-seconds","120")
    target=Path(managed("inspect",repo))
    run(root,"git","init","-b","main","source")
    source=root/"source";(source/"file.txt").write_bytes(b"TLS fixture\n")
    run(source,"git","add","file.txt");run(source,"git","commit","-m","initial")
    tip=run(source,"git","rev-parse","HEAD");run(source,RIT,"push",str(target))
    def server(name,fn):
        proc=subprocess.Popen([HOST,"--root","repos","managed","--database","policy.sqlite","serve",repo,"--port","0","--tls-cert",name+".pem","--tls-key",name+".key"],cwd=root,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        try:
            ready,_,_=select.select([proc.stdout],[],[],10);assert ready,"TLS server not ready"
            url=proc.stdout.readline().strip()
            assert url.startswith("https://127.0.0.1:") and url.endswith(f"/registered/{repo}.git")
            fn(url)
        finally:
            proc.terminate()
            try:proc.wait(timeout=5)
            except subprocess.TimeoutExpired:proc.kill();proc.wait()
    def valid(url):
        git_env={"GIT_CONFIG_COUNT":"2","GIT_CONFIG_KEY_0":"http.extraHeader","GIT_CONFIG_VALUE_0":"Authorization: Bearer "+token,"GIT_CONFIG_KEY_1":"http.sslCAInfo","GIT_CONFIG_VALUE_1":str(root/"ca.pem")}
        run(root,"git","-c","protocol.version=0","clone",url,"stock",env=git_env)
        run(root,RIT,"clone",url,"native","--ca-cert","ca.pem",env={"RIT_POLICY_TOKEN":token})
        for dest in (root/"stock",root/"native"):
            assert (dest/"file.txt").read_bytes()==b"TLS fixture\n"
            assert run(dest,"git","rev-parse","HEAD")==tip
            run(dest,"git","fsck","--full","--strict")
        dest=root/"native"; tracking="refs/remotes/lab/main"
        (dest/"file.txt").write_bytes(b"local staged edit")
        run(dest,"git","add","file.txt")
        (dest/"file.txt").write_bytes(b"local unstaged edit")
        before={p:(dest/p).read_bytes() for p in [".git/HEAD",".git/index",".git/config","file.txt"]}
        def fetch(endpoint,ok=True):
            run(dest,RIT,"fetch",endpoint,"--alias","lab","--ca-cert",str(root/"ca.pem"),env={"RIT_POLICY_TOKEN":token},ok=ok)
        fetch(url);assert run(dest,"git","rev-parse",tracking)==tip
        (source/"update").write_text("advance")
        run(source,"git","add","update");run(source,"git","commit","-m","advance")
        latest=run(source,"git","rev-parse","HEAD")
        run(source,RIT,"push",str(target))
        # GET discovered R1 before publication; submitting that exact want after
        # R2 is current must not release a pack containing either revision.
        line=f"want {tip}\n".encode()
        body=f"{len(line)+4:04x}".encode()+line+b"00000009done\n"
        req=urllib.request.Request(url+"/git-upload-pack",data=body,headers={
            "Authorization":"Bearer "+token,"Content-Type":"application/x-git-upload-pack-request"})
        try:
            urllib.request.urlopen(req,context=ssl.create_default_context(cafile=str(root/"ca.pem")),timeout=5)
            raise AssertionError("stale want accepted")
        except urllib.error.HTTPError as error:
            assert error.code == 400 and b"PACK" not in error.read()
        fetch(url)
        assert run(dest,"git","rev-parse",tracking)==latest
        # Operator rewinds fixture offline: a fresh advertisement must not rewind tracking.
        run(root,"git","--git-dir",str(target),"update-ref","refs/heads/main",tip,latest)
        fetch(url,False);assert run(dest,"git","rev-parse",tracking)==latest
        assert run(dest,"git","rev-parse","HEAD")==tip and not (dest/".git/FETCH_HEAD").exists()
        assert before=={p:(dest/p).read_bytes() for p in before}
        run(dest,"git","fsck","--full","--strict")
        for label,args,env in [
            ("wrong-ca",["--ca-cert","wrong-ca.pem"],{"RIT_POLICY_TOKEN":token}),
            ("no-ca",[],{"RIT_POLICY_TOKEN":token}),
            ("wrong-token",["--ca-cert","ca.pem"],{"RIT_POLICY_TOKEN":"0"*64}),
        ]:
            dest="reject-"+label;run(root,RIT,"clone",url,dest,*args,env=env,ok=False);assert not (root/dest).exists()
        run(root,RIT,"clone",url.replace("https://","http://",1),"reject-plain",env={"RIT_POLICY_TOKEN":token},ok=False)
        assert not (root/"reject-plain").exists()
        dest=root/"native"
        policy("revoke-token",token.split(".")[0])
        fetch(url,False)
        assert run(root/"native","git","rev-parse",tracking)==latest
    server("server",valid)
    token=policy("issue-token",user,repo,"read","--ttl-seconds","120")
    def invalid(url):
        run(root,RIT,"clone",url,"reject-ip-san","--ca-cert","ca.pem",env={"RIT_POLICY_TOKEN":token},ok=False)
        assert not (root/"reject-ip-san").exists()
    server("wrong-host",invalid)
print("HTTPS CLI stock/native verified CA clone, wrong CA/IP SAN/no CA/token and plaintext refusal PASS")

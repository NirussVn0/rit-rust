"""Real local HTTP server + both native and stock Git client oracle; synthetic fixture only."""
import hashlib
import os
from pathlib import Path
import secrets
import select
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request

RIT,HOST=(str(Path(p).resolve()) for p in sys.argv[1:3])
def run(cwd,*args,env=None,ok=True):
    e={**os.environ,"GIT_CONFIG_NOSYSTEM":"1","GIT_CONFIG_GLOBAL":"/dev/null",
       "GIT_AUTHOR_NAME":"Oracle","GIT_AUTHOR_EMAIL":"oracle@example.invalid",
       "GIT_COMMITTER_NAME":"Oracle","GIT_COMMITTER_EMAIL":"oracle@example.invalid",
       "GIT_TERMINAL_PROMPT":"0"}
    e.pop("RITHOST_TOKEN",None)
    if env:e.update(env)
    r=subprocess.run(args,cwd=cwd,env=e,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=15)
    assert (r.returncode==0)==ok, f"{args[0]}: exit {r.returncode}, unexpected outcome"
    return r.stdout

def oid(repo): return run(repo,"git","rev-parse","HEAD").strip()
def check(repo,expect,tip):
    assert (repo/"nested"/"file.bin").read_bytes()==expect
    assert oid(repo)==tip
    run(repo,"git","fsck","--full","--strict")

def status(url,method="GET",token=None,data=None):
    headers={}
    if token:headers["Authorization"]="Bearer "+token
    if data is not None:headers["Content-Type"]="application/x-git-upload-pack-request"
    req=urllib.request.Request(url,method=method,headers=headers,data=data)
    try:
        with urllib.request.urlopen(req,timeout=5) as response:return response.status
    except urllib.error.HTTPError as error:return error.code

with tempfile.TemporaryDirectory(prefix="rit-http-cli-") as d:
    root=Path(d); (root/"host").mkdir()
    run(root,"git","init","-b","feature/work","source")
    source=root/"source"; (source/"nested").mkdir()
    content=bytes(range(256))*100
    (source/"nested"/"file.bin").write_bytes(content)
    run(source,"git","add",".");run(source,"git","commit","-m","initial")
    first=oid(source)
    run(root,HOST,"--root","host","import","demo","source")
    token=secrets.token_urlsafe(40)
    env={"RITHOST_TOKEN":token}
    proc=subprocess.Popen([HOST,"--root","host","serve","demo","--port","0"],cwd=root,
        env={**os.environ,**env},stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
    try:
        ready,_,_=select.select([proc.stdout],[],[],8)
        assert ready,"server did not announce readiness"
        url=proc.stdout.readline().strip()
        assert url.startswith("http://127.0.0.1:") and url.endswith("/demo.git"),"unexpected server address"
        git_env={"GIT_CONFIG_COUNT":"1","GIT_CONFIG_KEY_0":"http.extraHeader",
                 "GIT_CONFIG_VALUE_0":"Authorization: Bearer "+token}
        run(root,"git","-c","protocol.version=0","clone",url,"stock",env=git_env)
        check(root/"stock",content,first)
        run(root,RIT,"clone",url,"native",env=env)
        check(root/"native",content,first)
        run(root,RIT,"clone",url,"unauthorized",env={"RITHOST_TOKEN":"x"*40},ok=False)
        assert not (root/"unauthorized").exists()
        run(root,RIT,"clone",url,"no-token",ok=False)
        assert not (root/"no-token").exists()
        assert status(url+"/info/refs?service=git-upload-pack") in (401,403)
        assert status(url+"/info/refs?service=git-upload-pack",token="wrong"*8) in (401,403)
        assert status(url+"/info/refs?service=git-receive-pack",token=token)>=400
        assert status(url+"/git-receive-pack",method="POST",token=token,data=b"0000")>=400
        assert status(url+"/git-upload-pack",method="POST",token=token,data=b"0005x")>=400
        # Destination pre-exists: successful auth must not overwrite user files.
        (root/"existing").mkdir();(root/"existing"/"sentinel").write_text("unchanged")
        run(root,RIT,"clone",url,"existing",env=env,ok=False)
        assert (root/"existing"/"sentinel").read_text()=="unchanged"
        # The served snapshot is immutable; native local publish is separate.
        (source/"nested"/"file.bin").write_bytes(b"later")
        run(source,"git","add",".");run(source,"git","commit","-m","later")
        run(source,RIT,"push",str(root/"host/demo.git"))
        assert oid(root/"host/demo.git")!=first
        run(root,RIT,"clone",url,"snapshot",env=env)
        check(root/"snapshot",content,first)
    finally:
        proc.terminate()
        try:proc.wait(timeout=5)
        except subprocess.TimeoutExpired:proc.kill();proc.wait()
print("Native and stock HTTP clone, token/refusal/sentinel/snapshot gates PASS")

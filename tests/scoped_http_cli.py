"""Real registered-repo scoped loopback clone tests; fixture tokens never logged."""
import os
import hashlib
import shutil
from pathlib import Path
import select
import sqlite3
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
    e.pop("RITHOST_TOKEN",None);e.pop("RIT_POLICY_TOKEN",None)
    if env:e.update(env)
    r=subprocess.run(args,cwd=cwd,env=e,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=15)
    assert (r.returncode==0)==ok, f"{args[0]}: unexpected exit {r.returncode}"
    return r.stdout.decode().strip()
def request(url,token=None,body=None):
    headers={}
    if token:headers["Authorization"]="Bearer "+token
    if body is not None:headers["Content-Type"]="application/x-git-upload-pack-request"
    req=urllib.request.Request(url,headers=headers,data=body)
    try:
        with urllib.request.urlopen(req,timeout=5) as response:return response.status,response.read()
    except urllib.error.HTTPError as error:return error.code,error.read()
def packet(data):return f"{len(data)+4:04x}".encode()+data
with tempfile.TemporaryDirectory(prefix="rit-scoped-http-") as t:
    root=Path(t); (root/"repos").mkdir()
    def policy(*args):return run(root,HOST,"--root","repos","policy","--database","policy.sqlite",*args)
    def managed(*args,ok=True):return run(root,HOST,"--root","repos","managed","--database","policy.sqlite",*args,ok=ok)
    org=policy("org","sample")
    user=policy("user","person")
    policy("member-add",org,user)
    managed("init")
    repo=managed("create","--org",org,"demo")
    other=managed("create","--org",org,"other")
    policy("grant-user",org,repo,user,"read")
    policy("grant-user",org,other,user,"read")
    token=policy("issue-token",user,repo,"read","--ttl-seconds","120")
    wrong=policy("issue-token",user,other,"read","--ttl-seconds","120")
    target=Path(managed("inspect",repo))
    assert target.is_dir()
    run(root,"git","init","-b","main","source")
    source=root/"source";(source/"a.txt").write_bytes(b"scoped fixture bytes\n")
    run(source,"git","add","a.txt");run(source,"git","commit","-m","first")
    tip=run(source,"git","rev-parse","HEAD")
    run(source,RIT,"push",str(target))
    # Local operator checks one verified HEAD closure; unrelated empty repo refuses.
    assert managed("verify-head",repo)==f"verified HEAD {tip} (3 reachable objects)"
    assert not managed("verify-head",other,ok=False)
    assert not managed("verify-head","999999",ok=False)
    assert managed("verify-heads",repo)==f"{repo} verified {tip} 3"
    assert managed("verify-heads","999999",other,repo,ok=False).splitlines()==[f"{repo} verified {tip} 3",f"{other} empty","999999 unavailable"]
    assert not managed("verify-heads",repo,repo,ok=False)
    assert not managed("verify-heads",*map(str,range(1,10)),ok=False)
    selected="refs/heads/release/old"
    run(target,"git","update-ref",selected,tip)
    def image():
        return {p.relative_to(target):hashlib.sha256(p.read_bytes()).digest()
                for p in target.rglob("*") if p.is_file()}
    def check_branch(name,ok):
        before=image()
        result=managed("verify-branch",repo,name,ok=ok)
        assert image()==before
        return result
    # Detached from HEAD selection: Git resolves the requested nested branch
    # while HEAD is deliberately unborn. No repair of HEAD or refs is allowed.
    original_head=(target/"HEAD").read_bytes()
    (target/"HEAD").write_text(tip+"\n")
    assert not check_branch(selected,False)  # detached HEAD layout unsupported
    (target/"HEAD").write_bytes(b"ref: refs/heads/unborn\n")
    git_oid=run(target,"git","rev-parse",selected)
    git_count=len(run(target,"git","rev-list","--objects",selected).splitlines())
    assert check_branch(selected,True)==f"{repo} verified {git_oid} {git_count}"
    def pinned(expected, ok):
        before=image()
        result=managed("verify-branch",repo,selected,"--expect-tip",expected,ok=ok)
        assert image()==before
        return result
    assert pinned(tip,True)==f"{repo} verified {tip} {git_count}"
    moved=run(target,"git","commit-tree",run(source,"git","rev-parse","HEAD^{tree}"),"-p",tip,"-m","new decision")
    run(target,"git","update-ref",selected,moved,tip)
    assert moved!=tip and not pinned(tip,False)
    assert pinned(moved,True)==f"{repo} verified {moved} 4"
    def relation(left,right,ok=True):
        before=image()
        result=managed("compare-branches",repo,left,right,ok=ok)
        assert image()==before
        return result
    base_ref=original_head.decode().strip().removeprefix("ref: ")
    assert relation(base_ref,selected)==f"{repo} fast-forward {tip} {moved}"
    assert relation(selected,base_ref)==f"{repo} rewind {moved} {tip}"
    assert not relation(selected,"refs/heads/missing",False)
    sibling=run(target,"git","commit-tree",run(source,"git","rev-parse","HEAD^{tree}"),"-p",tip,"-m","sibling")
    peer="refs/heads/peer"
    run(target,"git","update-ref",peer,sibling)
    assert relation(peer,selected)==f"{repo} neither-ancestor {sibling} {moved}"
    run(target,"git","update-ref","-d",peer,sibling)
    def contains(oid,ok):
        before=image()
        result=managed("verify-branch",repo,selected,"--contains-commit",oid,ok=ok)
        assert image()==before
        return result
    run(target,"git","merge-base","--is-ancestor",tip,moved)
    assert contains(tip,True) and contains(moved,True)
    assert not contains(run(source,"git","rev-parse","HEAD:a.txt"),False)
    run(target,"git","update-ref",selected,tip,moved)
    assert not contains(moved,False)
    assert not pinned("HEAD",False)
    for bad in ["refs/heads/unborn","refs/tags/v1","refs/heads/../HEAD","HEAD"]:
        assert not check_branch(bad,False)
    selected_file=target/selected
    original_ref=selected_file.read_bytes()
    selected_file.write_bytes(b"not-an-object-id\n")
    assert not check_branch(selected,False)
    selected_file.write_text(run(source,"git","rev-parse","HEAD:a.txt")+"\n")
    assert not check_branch(selected,False)  # valid object ID, wrong root type
    selected_file.write_bytes(original_ref)
    marker=target/".rit-managed-id"
    original_marker=marker.read_bytes()
    marker.write_bytes(b"wrong registration")
    assert not check_branch(selected,False)
    assert not relation(base_ref,selected,False)
    marker.write_bytes(original_marker)
    run(target,"git","pack-refs","--all")
    assert not selected_file.exists() and check_branch(selected,True)==f"{repo} verified {tip} 3"
    assert pinned(tip,True)==f"{repo} verified {tip} 3"
    assert contains(tip,True) and not contains(moved,False)
    assert relation(base_ref,selected)==f"{repo} equal {tip} {tip}"
    (target/"HEAD").write_bytes(original_head)
    blob=run(source,"git","rev-parse","HEAD:a.txt")
    obj=target/"objects"/blob[:2]/blob[2:]
    backup=obj.with_suffix(".saved");obj.rename(backup)
    assert not managed("verify-head",repo,ok=False)
    assert managed("verify-heads",repo,ok=False)==f"{repo} unverified"
    assert not check_branch(selected,False)
    assert not obj.exists() and backup.exists()
    backup.rename(obj)
    run(target,"git","update-ref","-d",selected,tip)
    assert managed("verify-head",repo)==f"verified HEAD {tip} (3 reachable objects)"
    # Independent stock fixtures prove each per-head budget, rather than
    # accepting an arbitrary failure as evidence that a cap is enforced.
    def capped_repo(name,files):
        rid=managed("create","--org",org,name)
        dest=Path(managed("inspect",rid))
        run(root,"git","init","-b","main",name)
        work=root/name
        for filename,data in files:
            (work/filename).write_bytes(data)
        run(work,"git","add",".")
        run(work,"git","commit","-m","budget oracle")
        oid=run(work,"git","rev-parse","HEAD")
        shutil.copytree(work/".git"/"objects",dest/"objects",dirs_exist_ok=True)
        run(dest,"git","update-ref",run(dest,"git","symbolic-ref","HEAD"),oid)
        run(dest,"git","fsck","--full","--strict")
        return rid,dest,oid
    many,many_path,many_tip=capped_repo("many",((f"f{i:03}",str(i).encode()) for i in range(511)))
    big,big_path,big_tip=capped_repo("big",[("large.bin",b"x"*(8*1024*1024))])
    assert managed("verify-head",many)==f"verified HEAD {many_tip} (513 reachable objects)"
    assert managed("verify-head",big)==f"verified HEAD {big_tip} (3 reachable objects)"
    def snapshot(dest):
        return {str(p.relative_to(dest)):hashlib.sha256(p.read_bytes()).hexdigest()
                for p in dest.rglob("*") if p.is_file()}
    before=[snapshot(p) for p in (target,many_path,big_path)]
    assert managed("verify-heads",big,many,repo,ok=False).splitlines()==[
        f"{repo} verified {tip} 3",f"{many} unverified",f"{big} unverified"]
    for rid,path in [(many,many_path),(big,big_path)]:
        assert not managed("verify-branch",rid,run(path,"git","symbolic-ref","HEAD"),ok=False)
    assert [snapshot(p) for p in (target,many_path,big_path)]==before
    # Legacy Host must not serve a managed bare repository under its numeric alias.
    run(root,HOST,"--root","repos","inspect",f"repo-{repo}",ok=False)
    proc=subprocess.Popen([HOST,"--root","repos","managed","--database","policy.sqlite","serve",repo,"--port","0"],
        cwd=root,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
    try:
        ready,_,_=select.select([proc.stdout],[],[],8);assert ready,"server not ready"
        url=proc.stdout.readline().strip()
        assert url.startswith("http://127.0.0.1:") and url.endswith(f"/registered/{repo}.git"),"unexpected route"
        discovery=url+"/info/refs?service=git-upload-pack"
        assert request(discovery)[0]>=400
        assert request(discovery,wrong)[0]>=400
        assert request(discovery,token)[0]==200
        git_env={"GIT_CONFIG_COUNT":"1","GIT_CONFIG_KEY_0":"http.extraHeader","GIT_CONFIG_VALUE_0":"Authorization: Bearer "+token}
        run(root,"git","-c","protocol.version=0","clone",url,"stock",env=git_env)
        run(root,RIT,"clone",url,"native",env={"RIT_POLICY_TOKEN":token})
        for dest in (root/"stock",root/"native"):
            assert (dest/"a.txt").read_bytes()==b"scoped fixture bytes\n"
            assert run(dest,"git","rev-parse","HEAD")==tip
            run(dest,"git","fsck","--full","--strict")
        run(root,RIT,"clone",url,"denied",env={"RIT_POLICY_TOKEN":wrong},ok=False)
        assert not (root/"denied").exists()
        # A failed required policy audit must deny, not emit a pack.
        with sqlite3.connect(root/"policy.sqlite") as conn:
            conn.execute("CREATE TRIGGER fail_auth_audit BEFORE INSERT ON audit WHEN NEW.operation='authorize' BEGIN SELECT RAISE(ABORT,'injected'); END;")
        assert request(discovery,token)[0]>=400
        with sqlite3.connect(root/"policy.sqlite") as conn:
            conn.execute("DROP TRIGGER fail_auth_audit")
        # Revoke exactly between legitimate reference discovery and upload.
        assert request(discovery,token)[0]==200
        policy("revoke-token",token.split(".",1)[0])
        want=packet(f"want {tip}\n".encode())+b"0000"+packet(b"done\n")
        assert request(url+"/git-upload-pack",token,want)[0]>=400
        assert request(discovery,token)[0]>=400
        assert run(target,"git","rev-parse","HEAD")==tip
    finally:
        proc.terminate()
        try:proc.wait(timeout=5)
        except subprocess.TimeoutExpired:proc.kill();proc.wait()
print("Scoped registered HTTP: stock/native clone, cross-repo, revoke-between-requests, legacy alias and immutable ref gates PASS")

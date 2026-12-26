"""Raw stdio MCP 2025-11-25 lifecycle, bounded read tools and live scoped denial."""
import json,os,select,subprocess,sys,tempfile
from pathlib import Path
RIT,HOST=(str(Path(p).resolve()) for p in sys.argv[1:3])
def run(cwd,*args):
    env={**os.environ,"GIT_CONFIG_NOSYSTEM":"1","GIT_CONFIG_GLOBAL":"/dev/null","GIT_AUTHOR_NAME":"Oracle","GIT_AUTHOR_EMAIL":"oracle@example.invalid","GIT_COMMITTER_NAME":"Oracle","GIT_COMMITTER_EMAIL":"oracle@example.invalid"}
    return subprocess.check_output(args,cwd=cwd,env=env,stderr=subprocess.DEVNULL,timeout=15).decode().strip()
class Peer:
    def __init__(self,argv,cwd,env=None):
        self.proc=subprocess.Popen(argv,cwd=cwd,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,env={**os.environ,**(env or {})})
        self.n=0
    def send(self,msg):
        self.proc.stdin.write(json.dumps(msg).encode()+b"\n");self.proc.stdin.flush()
    def rpc(self,method,params=None):
        self.n+=1
        msg={"jsonrpc":"2.0","id":self.n,"method":method}
        if params is not None:msg["params"]=params
        self.send(msg)
        ready,_,_=select.select([self.proc.stdout],[],[],8);assert ready,"MCP timeout"
        out=json.loads(self.proc.stdout.readline())
        assert out["id"]==self.n and out["jsonrpc"]=="2.0"
        return out
    def init(self):
        out=self.rpc("initialize",{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}})
        assert out["result"]["protocolVersion"]=="2025-11-25"
        self.send({"jsonrpc":"2.0","method":"notifications/initialized"})
        assert "result" in self.rpc("ping",{})
    def close(self):
        self.proc.stdin.close();assert self.proc.wait(timeout=5)==0
    def call(self,name,args=None):
        return self.rpc("tools/call",{"name":name,"arguments":args or {}})
with tempfile.TemporaryDirectory(prefix="rit-mcp-") as t:
    root=Path(t);(root/"host").mkdir()
    run(root,"git","init","-b","main","source");source=root/"source"
    (source/"secret-fixture.txt").write_text("DO-NOT-RETURN-FIXTURE-CONTENT")
    run(source,"git","add","secret-fixture.txt");run(source,"git","commit","-m","fixture")
    tip=run(source,"git","rev-parse","HEAD")
    client=Peer([RIT,"-C",str(source),"mcp"],root)
    try:
        client.init()
        names={x["name"] for x in client.rpc("tools/list",{})["result"]["tools"]}
        assert {"repo_head","repo_metadata","repo_history","repo_status","repo_refs","repo_tree"}<=names
        assert client.call("repo_head")["result"]["structuredContent"]["tip"]==tip
        history=client.call("repo_history",{"limit":1})
        assert history["result"]["structuredContent"]["commits"]==[tip]
        assert "error" in client.call("repo_history",{"limit":10000}) or client.call("repo_history",{"limit":10000})["result"]["isError"]
        result=client.call("repo_metadata",{"path":"/etc"})
        assert "error" in result or result["result"]["isError"]
        assert "DO-NOT-RETURN" not in json.dumps(client.call("repo_status"))
        refs=client.call("repo_refs",{"limit":20})["result"]["structuredContent"]["refs"]
        assert any(r["name"]=="refs/heads/main" and r["oid"]==tip for r in refs)
        tree=client.call("repo_tree",{"selector":tip,"limit":20})["result"]["structuredContent"]["entries"]
        assert any(e["path"]=="secret-fixture.txt" for e in tree)
        assert "DO-NOT-RETURN" not in json.dumps(tree)
        bad=client.call("repo_tree",{"selector":"../../etc"})
        assert "error" in bad or bad["result"]["isError"]

    finally:client.close()
    def policy(*args):return run(root,HOST,"--root","host","policy","--database","control.sqlite",*args)
    def managed(*args):return run(root,HOST,"--root","host","managed","--database","control.sqlite",*args)
    org=policy("org","fixture");user=policy("user","reader");policy("member-add",org,user)
    managed("init");repo=managed("create","--org",org,"demo");other=managed("create","--org",org,"other")
    policy("grant-user",org,repo,user,"read");policy("grant-user",org,other,user,"read")
    token=policy("issue-token",user,repo,"read","--ttl-seconds","120")
    run(source,RIT,"push",managed("inspect",repo))
    argv=[HOST,"--root","host","managed","--database","control.sqlite","mcp",repo]
    peer=Peer(argv,root,{"RIT_POLICY_TOKEN":token})
    try:
        peer.init()
        names={x["name"] for x in peer.rpc("tools/list",{})["result"]["tools"]};assert "repo_status" not in names
        data=peer.call("repo_history",{"limit":1});assert data["result"]["structuredContent"]["commits"]==[tip]
        assert not peer.call("repo_refs",{"limit":20})["result"]["isError"]
        allowed=peer.call("repo_tree",{"selector":"refs/heads/main","limit":20})
        assert not allowed["result"]["isError"]
        forbidden=peer.call("repo_tree",{"selector":tip})
        assert "error" in forbidden or forbidden["result"]["isError"]

        result=peer.call("repo_metadata",{"repo_id":int(other)})
        assert "error" in result or result["result"]["isError"]
        policy("revoke-token",token.split(".",1)[0])
        assert peer.call("repo_head")["result"]["isError"]
    finally:peer.close()
print("MCP raw stdio lifecycle, real HEAD/history, strict schema, no fixture contents, registered live revocation PASS")

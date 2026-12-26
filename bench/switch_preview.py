"""Warm process latency; Git inspection and alpha9 merge-preview are context, not equivalent."""
import itertools, json, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path

def main():
    old, new = map(os.path.abspath, sys.argv[1:3])
    with tempfile.TemporaryDirectory() as tmp:
        repo = Path(tmp)
        env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                   GIT_OPTIONAL_LOCKS="0")
        def run(*args):
            return subprocess.check_output(args, cwd=repo, env=env)
        run("git","init","-qb","main")
        for i in range(201):
            (repo / f"file{i:03}").write_text("base\n")
        def commit(msg):
            run("git","-c","user.name=bench","-c","user.email=bench@example.invalid","commit","-qm",msg)
        run("git","add","."); commit("base"); run("git","switch","-qc","feature")
        (repo/"file123").write_text("new\n"); run("git","add","."); commit("feature")
        run("git","switch","-q","main")
        dest="refs/heads/feature"
        arms = {"git":[("git","diff","--name-only","HEAD",dest),("git","status","--porcelain")],
                "alpha9":[(old,"merge-preview",dest)],"candidate":[(new,"switch-preview",dest)]}
        def snapshot():
            return [run("git","rev-parse","HEAD"),(repo/".git/index").read_bytes(),
                    run("git","status","--porcelain"),(repo/"file123").read_bytes()]
        before=snapshot()
        results={k:[] for k in arms}; outputs={}
        for perm in [tuple(arms)] + list(itertools.permutations(arms))*2:
            for k in perm:
                start=time.perf_counter_ns()
                out=b"".join(run(*args) for args in arms[k])
                results[k].append((time.perf_counter_ns()-start)/1e6)
                assert b"file123" in out,(k,out)
                outputs[k]=out.decode()
        assert before==snapshot()
        for v in results.values(): v.pop(0)
        print(json.dumps(dict(samples_ms=results,median_ms={k:statistics.median(v) for k,v in results.items()},
                              outputs=outputs,case="201 tracked files, clean, one target modification; warm primed; unlike semantics")))
if __name__=="__main__": main()

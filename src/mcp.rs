//! Read-only MCP over bounded UTF-8 JSON lines, protocol revision 2025-11-25.
//! The client chooses neither a filesystem path nor a credential.
use anyhow::{anyhow, ensure, Result};
use rit_control::Access;
use rit_core::Repository;
use rit_host::registry::ManagedHost;
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const VERSION: &str = "2025-11-25";
const MAX_LINE: usize = 64 * 1024;
const MAX_ID: usize = 256;

fn now() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .try_into()?)
}

struct HostScope {
    db: PathBuf,
    root: PathBuf,
    repo: i64,
    token: String,
    identity: (PathBuf, [u8; 32]),
}
impl HostScope {
    fn resolve(db: &Path, root: &Path, id: i64, token: &str) -> Result<(PathBuf, [u8; 32])> {
        ManagedHost::open_existing(db, root)?
            .authorize_repo_identity(token, id, Access::Read, now()?)?
            .ok_or_else(|| anyhow!("read permission required"))
    }
    fn new(db: &Path, root: &Path, repo: i64, token: String) -> Result<Self> {
        let identity = Self::resolve(db, root, repo, &token)
            .map_err(|_| anyhow!("repository unavailable or access denied"))?;
        Ok(Self {
            db: db.into(),
            root: root.into(),
            repo,
            token,
            identity,
        })
    }
    fn repository(&self) -> Result<Repository> {
        let live = Self::resolve(&self.db, &self.root, self.repo, &self.token)?;
        ensure!(live == self.identity, "repository identity changed");
        Ok(Repository::open(live.0)?)
    }
}
enum Scope {
    Local(Repository),
    Hosted(HostScope),
}
impl Scope {
    fn status_allowed(&self) -> bool {
        matches!(self, Self::Local(r) if r.work_dir.is_some())
    }
    fn call(&self, name: &str, limit: usize, selector: Option<&str>) -> Result<Value> {
        let owned;
        let repo = match self {
            Self::Local(r) => r,
            Self::Hosted(h) => {
                owned = h.repository()?;
                &owned
            }
        };
        match name {
            "repo_head" => {
                let branch = repo.head_ref()?;
                let tip = repo.read_ref(&branch)?;
                Ok(json!({"reference":branch,"tip":tip}))
            }
            "repo_history" => {
                let (rows, truncated) = match repo.head_tip()? {
                    Some(oid) => repo.browse_history_page(&oid, limit)?,
                    None => (vec![], false),
                };
                let commits: Vec<String> = rows.into_iter().map(|entry| entry.oid).collect();
                Ok(json!({"commits":commits,"truncated":truncated}))
            }
            "repo_refs" => {
                let rows: Vec<_> = repo
                    .browse_refs(limit)?
                    .into_iter()
                    .map(|r| json!({"name":r.name,"oid":r.oid,"kind":r.kind}))
                    .collect();
                Ok(json!({"refs":rows}))
            }
            "repo_tree" => {
                let selector = selector.ok_or_else(|| anyhow!("selector required"))?;
                let rows: Vec<_> = repo
                    .browse_tree(selector, limit)?
                    .into_iter()
                    .map(|r| json!({"path":r.path,"oid":r.oid,"mode":r.mode,"kind":r.kind}))
                    .collect();
                Ok(json!({"entries":rows}))
            }
            "repo_metadata" => Ok(
                json!({"bare":repo.work_dir.is_none(),"scope":match self{Self::Local(_)=>"local",Self::Hosted(_)=>"registered"},"objectFormat":"sha1"}),
            ),
            "repo_status" if self.status_allowed() => {
                let rows = repo.status()?;
                // Counts only: bounded response, no filenames, content or absolute paths.
                Ok(
                    json!({"entries":rows.len(),"staged":rows.iter().filter(|e|e.staged!=' ' && e.staged!='?').count(),"unstaged":rows.iter().filter(|e|e.unstaged!=' ' && e.unstaged!='?').count(),"untracked":rows.iter().filter(|e|e.unstaged=='?' || e.staged=='?').count()}),
                )
            }
            _ => Err(anyhow!("unsupported tool")),
        }
    }
}
/// Launch with a fixed, operator-selected native repository.
pub fn run_client(path: &Path) -> Result<()> {
    serve(
        Scope::Local(Repository::open(path)?),
        io::stdin().lock(),
        io::stdout().lock(),
    )
}
/// Token is consumed from the process environment, never from MCP or argv.
pub fn run_host(database: &Path, root: &Path, repo_id: i64) -> Result<()> {
    let token =
        std::env::var("RIT_POLICY_TOKEN").map_err(|_| anyhow!("RIT_POLICY_TOKEN is required"))?;
    serve(
        Scope::Hosted(HostScope::new(database, root, repo_id, token)?),
        io::stdin().lock(),
        io::stdout().lock(),
    )
}

fn descriptor(name: &str, description: &str, fields: Value) -> Value {
    let required: Vec<_> = fields.as_object().unwrap().keys().collect();
    json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":{},"additionalProperties":false},
        "outputSchema":{"type":"object","properties":fields,"required":required,"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}})
}
fn tools(scope: &Scope) -> Value {
    let mut items = vec![
        descriptor(
            "repo_head",
            "Read the current symbolic HEAD and its commit ID (null for an unborn branch).",
            json!({"reference":{"type":"string"},"tip":{"type":["string","null"]}}),
        ),
        descriptor(
            "repo_metadata",
            "Describe this repository without revealing host paths or identity secrets.",
            json!({"bare":{"type":"boolean"},"scope":{"enum":["local","registered"]},"objectFormat":{"const":"sha1"}}),
        ),
    ];
    let mut history = descriptor(
        "repo_history",
        "Return up to 20 commit IDs reachable from the fixed HEAD in native history order.",
        json!({"commits":{"type":"array","maxItems":20,"items":{"type":"string"}},"truncated":{"type":"boolean"}}),
    );
    history["inputSchema"]["properties"] =
        json!({"limit":{"type":"integer","minimum":1,"maximum":20,"default":10}});
    items.push(history);
    let mut refs=descriptor("repo_refs","List exact repository refs with target object ID and kind; fails rather than returning an incomplete inventory.",
        json!({"refs":{"type":"array","maxItems":100,"items":{"type":"object","required":["name","oid","kind"],"properties":{"name":{"type":"string"},"oid":{"type":"string"},"kind":{"type":"string"}},"additionalProperties":false}}}));
    let limit_schema = json!({"type":"integer","minimum":1,"maximum":100,"default":20});
    refs["inputSchema"]["properties"] = json!({"limit":limit_schema});
    items.push(refs);
    let mut tree=descriptor("repo_tree","List committed snapshot metadata (relative paths, object IDs, numeric modes and kinds); fails rather than returning incomplete inventory. No file content.",
        json!({"entries":{"type":"array","maxItems":100,"items":{"type":"object","required":["path","oid","mode","kind"],"properties":{"path":{"type":"string"},"oid":{"type":"string"},"mode":{"type":"integer"},"kind":{"enum":["tree","blob"]}},"additionalProperties":false}}}));
    let pattern = if matches!(scope, Scope::Hosted(_)) {
        r"^refs/heads/.+$"
    } else {
        r"^([0-9a-f]{40}|refs/(heads|remotes|tags)/.+)$"
    };
    tree["inputSchema"]["properties"] = json!({"limit":limit_schema,"selector":{"type":"string","pattern":pattern,"maxLength":1024}});
    tree["inputSchema"]["required"] = json!(["selector"]);
    items.push(tree);
    if scope.status_allowed() {
        items.push(descriptor("repo_status","Count working-tree and index changes; no paths or file contents.",json!({"entries":{"type":"integer"},"staged":{"type":"integer"},"unstaged":{"type":"integer"},"untracked":{"type":"integer"}})));
    }
    json!({"tools":items})
}
fn selector_allowed(scope: &Scope, s: &str) -> bool {
    if s.is_empty() || s.len() > 1024 || !s.is_ascii() || s.chars().any(char::is_control) {
        return false;
    }
    let branch = s.strip_prefix("refs/heads/").is_some_and(|n| !n.is_empty());
    if matches!(scope, Scope::Hosted(_)) {
        return branch;
    }
    branch
        || ["refs/remotes/", "refs/tags/"]
            .iter()
            .any(|prefix| s.strip_prefix(prefix).is_some_and(|n| !n.is_empty()))
        || s.len() == 40
            && s.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn only(v: &Value, keys: &[&str]) -> bool {
    v.as_object().is_some_and(|m| {
        m.keys().all(|k| keys.contains(&k.as_str())) && m.get("_meta").is_none_or(Value::is_object)
    })
}
fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
#[derive(PartialEq)]
enum State {
    New,
    Negotiated,
    Ready,
}
fn dispatch(scope: &Scope, state: &mut State, v: Value) -> Option<Value> {
    let null = Value::Null;
    let id = v.get("id").unwrap_or(&null);
    let valid_id = id.as_str().is_some_and(|s| s.len() <= MAX_ID) || id.is_i64() || id.is_u64();
    if v.get("jsonrpc") != Some(&json!("2.0"))
        || !only(&v, &["jsonrpc", "id", "method", "params"])
        || !v["method"].is_string()
        || (v.get("id").is_some() && !valid_id)
    {
        return Some(error(
            if valid_id { id } else { &null },
            -32600,
            "invalid request",
        ));
    }
    let method = v["method"].as_str()?;
    let empty = json!({});
    let p = v.get("params").unwrap_or(&empty);
    if v.get("id").is_none() {
        if method == "notifications/initialized"
            && *state == State::Negotiated
            && only(p, &["_meta"])
        {
            *state = State::Ready;
        }
        return None;
    }
    let bad = || Some(error(id, -32602, "invalid parameters"));
    let r = match method {
        "initialize" if *state == State::New => {
            if !only(
                p,
                &["protocolVersion", "capabilities", "clientInfo", "_meta"],
            ) || !p["protocolVersion"].is_string()
                || !p["capabilities"].is_object()
                || !p["clientInfo"]["name"].is_string()
                || !p["clientInfo"]["version"].is_string()
            {
                return bad();
            }
            *state = State::Negotiated;
            json!({"protocolVersion":VERSION,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":match scope {Scope::Hosted(_)=>"rithost", Scope::Local(_)=>"rit"},"version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => {
            if !only(p, &["_meta"]) {
                return bad();
            }
            json!({})
        }
        _ if *state != State::Ready => return Some(error(id, -32002, "initialization required")),
        "tools/list" => {
            if !only(p, &["_meta"]) {
                return bad();
            }
            tools(scope)
        }
        "tools/call" => {
            if !only(p, &["name", "arguments", "_meta"]) {
                return bad();
            }
            let Some(n) = p["name"].as_str() else {
                return bad();
            };
            if !(matches!(
                n,
                "repo_head" | "repo_metadata" | "repo_history" | "repo_refs" | "repo_tree"
            ) || n == "repo_status" && scope.status_allowed())
            {
                return Some(error(id, -32602, "unknown tool"));
            }
            let args = p.get("arguments").unwrap_or(&empty);
            let keys: &[&str] = match n {
                "repo_tree" => &["limit", "selector"],
                "repo_history" | "repo_refs" => &["limit"],
                _ => &[],
            };
            if !only(args, keys) {
                return bad();
            }
            let (default, max) = if n == "repo_history" {
                (10, 20)
            } else {
                (20, 100)
            };
            let limit = match args.get("limit") {
                None => default,
                Some(v) => match v.as_u64() {
                    Some(x) if x >= 1 && x <= max => x,
                    _ => return bad(),
                },
            } as usize;
            let selector = if n == "repo_tree" {
                let Some(s) = args.get("selector").and_then(Value::as_str) else {
                    return bad();
                };
                if !selector_allowed(scope, s) {
                    return bad();
                }
                Some(s)
            } else {
                None
            };
            match scope.call(n, limit, selector) {
                Ok(data) => {
                    let result = json!({"structuredContent":data,"content":[{"type":"text","text":data.to_string()}],"isError":false});
                    // Both structured and compatibility text are serialized, so check the full reply.
                    if serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"result":result}))
                        .ok()
                        .is_some_and(|b| b.len() < MAX_LINE)
                    {
                        result
                    } else {
                        json!({"content":[{"type":"text","text":"Result exceeds response byte limit."}],"isError":true})
                    }
                }
                Err(_) => {
                    json!({"content":[{"type":"text","text":"Repository unavailable, access denied, or inventory limit exceeded."}],"isError":true})
                }
            }
        }
        _ => return Some(error(id, -32601, "method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":r}))
}
fn emit(output: &mut impl Write, v: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(v)?;
    ensure!(bytes.len() < MAX_LINE, "response too large");
    output.write_all(&bytes)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}
fn serve(scope: Scope, mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut state = State::New;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = Read::by_ref(&mut input)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        if n > MAX_LINE || line.last() != Some(&b'\n') {
            emit(
                &mut output,
                &error(&Value::Null, -32700, "oversized or incomplete frame"),
            )?;
            return Ok(());
        }
        let response = match serde_json::from_slice(&line) {
            Ok(v) => dispatch(&scope, &mut state, v),
            Err(_) => Some(error(&Value::Null, -32700, "invalid JSON")),
        };
        if let Some(r) = response {
            emit(&mut output, &r)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rit_control::Control;
    use std::io::Cursor;

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
    }
    fn initialize() -> Value {
        request(
            1,
            "initialize",
            json!({"protocolVersion":VERSION,"clientInfo":{"name":"fixture","version":"1"},"capabilities":{}}),
        )
    }
    fn initialized() -> Value {
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    }
    fn call(id: i64, name: &str, args: Value) -> Value {
        request(id, "tools/call", json!({"name":name,"arguments":args}))
    }
    fn frames(messages: Vec<Value>) -> Vec<u8> {
        let mut input = Vec::new();
        for v in messages {
            emit(&mut input, &v).unwrap();
        }
        input
    }
    fn run(scope: Scope, input: Vec<u8>) -> Vec<Value> {
        let mut out = Vec::new();
        serve(scope, Cursor::new(input), &mut out).unwrap();
        std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    }
    fn setup() -> (tempfile::TempDir, Repository) {
        let t = tempfile::tempdir().unwrap();
        let r = Repository::init(t.path(), false).unwrap();
        (t, r)
    }
    #[test]
    fn lifecycle_has_no_unsolicited_output_and_preserves_ids() {
        let (_t, r) = setup();
        let input = frames(vec![
            call(0, "repo_head", json!({})),
            initialize(),
            request(2, "ping", json!({})),
            call(3, "repo_head", json!({})),
            initialized(),
            request(4, "tools/list", json!({})),
            call(5, "repo_head", json!({})),
            json!({"jsonrpc":"2.0","id":"s","method":"tools/call","params":{"name":"repo_status"}}),
        ]);
        let a = run(Scope::Local(r), input);
        assert_eq!(a.len(), 7);
        assert_eq!(a[0]["error"]["code"], -32002);
        assert_eq!(a[1]["result"]["protocolVersion"], VERSION);
        assert_eq!(a[2]["result"], json!({}));
        assert_eq!(a[3]["error"]["code"], -32002);
        assert_eq!(a[4]["result"]["tools"].as_array().unwrap().len(), 6);
        assert!(a[5]["result"]["structuredContent"]["tip"].is_null());
        assert_eq!(a[6]["id"], "s");
        assert_eq!(a[6]["result"]["structuredContent"]["entries"], 0);
    }
    #[test]
    fn history_reports_exact_tip_prefix_and_empty_unborn() -> Result<()> {
        let (t, r) = setup();
        let q = || {
            frames(vec![
                initialize(),
                initialized(),
                call(2, "repo_history", json!({"limit":1})),
            ])
        };
        let a = run(Scope::Local(r.clone()), q());
        assert_eq!(
            a[1]["result"]["structuredContent"],
            json!({"commits":[],"truncated":false})
        );
        for content in ["one", "two"] {
            std::fs::write(t.path().join("x"), content)?;
            r.add(Path::new("x"))?;
            r.commit(content, "Fixture", "fixture@example.invalid")?;
        }
        let expected = r.head_tip()?.unwrap();
        let b = run(Scope::Local(r), q());
        assert_eq!(
            b[1]["result"]["structuredContent"],
            json!({"commits":[expected],"truncated":true})
        );
        Ok(())
    }
    #[test]
    fn arbitrary_paths_limits_credentials_and_mutators_are_not_accepted() {
        let (_t, r) = setup();
        let mut m = vec![initialize(), initialized()];
        for (i, (n, a)) in [
            ("repo_head", json!({"path":"/"})),
            ("repo_metadata", json!({"repo_id":2})),
            ("repo_head", json!({"token":"not-a-token"})),
            ("repo_history", json!({"limit":21})),
            ("repo_history", json!({"limit":0})),
            ("repo_history", json!({"limit":1.3})),
            ("repo_history", Value::Null),
            ("repo_push", json!({})),
        ]
        .into_iter()
        .enumerate()
        {
            m.push(call(2 + i as i64, n, a));
        }
        let a = run(Scope::Local(r), frames(m));
        assert_eq!(a.len(), 9);
        for reply in &a[1..] {
            assert_eq!(reply["error"]["code"], -32602);
        }
    }
    #[test]
    fn refs_and_tree_inventory_are_exact_and_bounded() -> Result<()> {
        let (t, r) = setup();
        for name in ["a", "b"] {
            std::fs::write(t.path().join(name), "PRIVATE-FIXTURE-CONTENT")?;
            r.add(Path::new(name))?;
        }
        let oid = r.commit("fixture", "Fixture", "fixture@example.invalid")?;
        let branch = r.head_ref()?;
        let a = run(
            Scope::Local(r.clone()),
            frames(vec![
                initialize(),
                initialized(),
                call(2, "repo_refs", json!({})),
                call(3, "repo_tree", json!({"selector":branch})),
                call(4, "repo_tree", json!({"selector":oid})),
                call(5, "repo_tree", json!({"selector":branch,"limit":1})),
                call(6, "repo_tree", json!({"selector":"/etc/passwd"})),
                call(
                    7,
                    "repo_tree",
                    json!({"selector":"refs/heads/../../config"}),
                ),
                call(8, "repo_refs", json!({"limit":101})),
                call(9, "repo_tree", json!({"limit":1})),
                call(10, "repo_tree", json!({"selector":"f".repeat(40)})),
            ]),
        );
        assert_eq!(a[1]["result"]["structuredContent"]["refs"][0]["oid"], oid);
        let entries = &a[2]["result"]["structuredContent"]["entries"];
        assert_eq!(entries.as_array().unwrap().len(), 2);
        assert_eq!(entries[0]["path"], "a");
        assert_eq!(entries, &a[3]["result"]["structuredContent"]["entries"]);
        assert!(!a[2].to_string().contains("PRIVATE-FIXTURE-CONTENT"));
        assert_eq!(a[4]["result"]["isError"], true);
        assert_eq!(a[5]["error"]["code"], -32602);
        assert_eq!(a[6]["result"]["isError"], true);
        assert_eq!(a[7]["error"]["code"], -32602);
        assert_eq!(a[8]["error"]["code"], -32602);
        assert_eq!(a[9]["result"]["isError"], true);
        Ok(())
    }
    #[test]
    fn large_valid_tree_response_reports_limit_without_ending_session() -> Result<()> {
        let (t, r) = setup();
        // 49 long file paths plus two directories fit the row cap but not
        // the serialized response budget (structured and compatibility text).
        let common = t.path().join("p".repeat(230)).join("q".repeat(200));
        std::fs::create_dir_all(&common)?;
        let mut deep = Vec::new();
        for i in 0..49 {
            let p = common.join(format!("{i:03}{}", "x".repeat(190)));
            std::fs::write(&p, "fixture")?;
            deep.push(p.strip_prefix(t.path())?.to_owned());
        }
        r.add_many(&deep)?;
        r.commit("fixture", "Fixture", "fixture@example.invalid")?;
        let a = run(
            Scope::Local(r.clone()),
            frames(vec![
                initialize(),
                initialized(),
                call(
                    2,
                    "repo_tree",
                    json!({"selector":r.head_ref()?,"limit":100}),
                ),
                request(3, "ping", json!({})),
            ]),
        );
        assert_eq!(a[1]["result"]["isError"], true);
        assert!(a[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("byte limit"));
        assert_eq!(a[2]["result"], json!({}));
        Ok(())
    }
    #[test]
    fn malformed_oversized_invalid_utf8_and_eof_are_bounded() {
        let (_t, r) = setup();
        assert!(run(Scope::Local(r.clone()), vec![]).is_empty());
        for input in [
            vec![255, 10],
            b"{\n".to_vec(),
            b"{}".to_vec(),
            vec![b'x'; MAX_LINE + 4],
        ] {
            let a = run(Scope::Local(r.clone()), input);
            assert_eq!(a.len(), 1);
            assert_eq!(a[0]["error"]["code"], -32700);
        }
        let a = run(
            Scope::Local(r),
            frames(vec![
                json!([]),
                json!({"jsonrpc":"2.0","id":[],"method":"ping"}),
                json!({"jsonrpc":"2.0","method":"unknown/notification"}),
                json!({"jsonrpc":"2.0","id":1,"method":"ping","params":{"surprise":true}}),
            ]),
        );
        assert_eq!(a.len(), 3);
        assert_eq!(a[0]["error"]["code"], -32600);
        assert_eq!(a[1]["error"]["code"], -32600);
        assert_eq!(a[2]["error"]["code"], -32602);
    }
    #[test]
    fn wrong_repository_wrong_token_and_live_revocation_fail_closed() -> Result<()> {
        let t = tempfile::tempdir()?;
        let db = t.path().join("policy.db");
        let root = t.path().join("repos");
        std::fs::create_dir(&root)?;
        let mut c = Control::open(&db)?;
        let org = c.create_org("org")?;
        let user = c.create_user("reader")?;
        c.add_member(org, user)?;
        let mut host = ManagedHost::open(&db, &root)?;
        let id = host.create(org, "first")?;
        let other = host.create(org, "second")?;
        c.grant_user(org, id, user, Access::Read)?;
        let t0 = now()?;
        let token = c.issue_token(user, id, Access::Read, t0, t0 + 600)?;
        assert!(HostScope::new(&db, &root, other, token.secret.clone()).is_err());
        assert!(HostScope::new(&db, &root, id, "invalid".into()).is_err());
        let scope = Scope::Hosted(HostScope::new(&db, &root, id, token.secret.clone())?);
        let mut state = State::New;
        dispatch(&scope, &mut state, initialize());
        dispatch(&scope, &mut state, initialized());
        let a = dispatch(&scope, &mut state, call(2, "repo_metadata", json!({}))).unwrap();
        assert_eq!(a["result"]["structuredContent"]["scope"], "registered");
        let repo = Repository::open(host.repo_path(id)?)?;
        let tree = repo.insert("tree", b"")?;
        let orphan=repo.insert("commit",format!("tree {tree}\nauthor X <x@example.invalid> 1 +0000\ncommitter X <x@example.invalid> 1 +0000\n\nfixture\n").as_bytes())?;
        let direct = repo.head_ref()?;
        let tip=repo.insert("commit",format!("tree {tree}\nauthor X <x@example.invalid> 1 +0000\ncommitter X <x@example.invalid> 1 +0000\n\npublished fixture\n").as_bytes())?;
        repo.cas_ref(&direct, None, &tip)?;
        let refs = dispatch(&scope, &mut state, call(20, "repo_refs", json!({}))).unwrap();
        assert_eq!(refs["result"]["structuredContent"]["refs"][0]["oid"], tip);
        assert_eq!(
            dispatch(
                &scope,
                &mut state,
                call(21, "repo_tree", json!({"selector":direct}))
            )
            .unwrap()["result"]["isError"],
            false
        );
        assert_eq!(
            dispatch(
                &scope,
                &mut state,
                call(22, "repo_tree", json!({"selector":orphan}))
            )
            .unwrap()["error"]["code"],
            -32602
        );
        c.revoke_token(token.id)?;
        for (name, args) in [
            ("repo_refs", json!({})),
            ("repo_tree", json!({"selector":direct})),
        ] {
            assert_eq!(
                dispatch(&scope, &mut state, call(23, name, args)).unwrap()["result"]["isError"],
                true
            );
        }
        let b = dispatch(&scope, &mut state, call(3, "repo_head", json!({}))).unwrap();
        assert_eq!(b["result"]["isError"], true);
        assert!(b["result"].get("structuredContent").is_none());
        assert!(!b.to_string().contains(&token.secret));
        Ok(())
    }
}

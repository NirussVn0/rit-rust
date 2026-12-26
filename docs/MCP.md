# Scoped read-only MCP stdio
Protocol revision **2025-11-25**, UTF-8 newline-delimited JSON-RPC, stdin/stdout, no Streamable HTTP. Launch a new process for a fixed scope; the tool caller cannot supply another path, repo ID or token.

## Tool schemas
All arguments are objects; additional properties are rejected. Tools are read-only.
- `repo_head`: no args. `{reference,tip}`, tip is null if unborn.
- `repo_metadata`: no args. `{bare,scope,objectFormat}`.
- `repo_history`: optional integer `limit` 1–20 (default 10). Bounded commit IDs from current HEAD; explicit truncation status.
- `repo_refs`: optional `limit` integer 1–100 (default 20), direct refs with name/oid/kind, fail rather than silently truncate.
- `repo_tree`: required `selector` and optional `limit` integer 1–100 (default 20), relative path/kind/oid/mode only, fails on row/response caps; local exact full ref or lowercase OID, registered host full direct refs/heads branch only. No file contents or arbitrary host path, no per-branch ACL.
- `repo_status`: no args; local worktree scope only. Counts of entries/staged/unstaged/untracked; no file content/path. The native status scan itself is not a system-wide resource guarantee.

Invalid JSON/request/method/params produce JSON-RPC errors, and repository/scope errors become compact tool errors without leaking paths, credentials or file contents. Oversized frames are refused. Standard lifecycle: initialize → notifications/initialized → tools/list, tools/call. See the pinned [MCP lifecycle](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle), [stdio transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) and [tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools).

## Launch
```sh
rit -C /absolute/approved/repo mcp
rithost --root /absolute/managed/root managed --database /private/control.sqlite mcp 1
```
Host mode requires the live scoped `RIT_POLICY_TOKEN` environment variable, using the actual registered immutable repo ID. Never store the token in a repository or example config. Scope is revalidated against the current DB and marker each request. The MCP process and local operator remain trusted; this is not a remote tenant sandbox.

### Codex example
Use the installed binary and an explicit repository:
```sh
codex mcp add rit-local -- rit -C /absolute/approved/repo mcp
codex mcp list
```
For host setup, arrange secure environment inheritance when launching the MCP process. Do not place a real token literal in a shell command, config example, or committed file. For other MCP hosts, use the same stdio command and arguments if their supported protocol revision matches. No OpenCode/OMP compatibility claim unless separately executed.

## Skill packages
`skills/rit/SKILL.md` and `skills/rithost/SKILL.md` are standalone declarative skill files. Copy the corresponding directory into the configured skills directory of a supported agent harness; no automatic installation, account access, or runtime hooks are performed. Check its documented skills discovery path before installation.

## Verify
```sh
cargo build --locked --bins
python3 tests/mcp_cli.py target/debug/rit target/debug/rithost
```
Raw JSON-RPC fixture verifies lifecycle, real history, strict params, scoped live revocation and EOF. Codex CLI 0.172.0-alpha.2 mcp add and mcp list were exercised in a disposable isolated CODEX_HOME with a fixture repo; no authenticated inference was invoked. OpenCode and OMP were not installed here. Actual agent inference/tool-call routing is a separate gate.

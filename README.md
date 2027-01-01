# RIT / RITHOST

[![Linux CI](https://github.com/NirussVn0/rit-rust/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/NirussVn0/rit-rust/actions/workflows/ci.yml) · [MIT license](LICENSE)

**Start here: [first local preview and runnable quickstart](docs/PREVIEW.md).**

Two experimental Rust command-line binaries, with a shared interactive keyboard tree viewer. They operate natively on a narrow local subset of Git formats. Git is only a test/benchmark oracle.

**Do not use on irreplaceable repositories yet.** See [compatibility](docs/COMPATIBILITY.md) and [architecture](docs/ARCHITECTURE.md). Network modes are authenticated read-only loopback snapshots (legacy HTTP, registered HTTP/HTTPS live policy). Read-only MCP stdio and history browsing are available. No production remote hosting or full Git parity is claimed.

**Host naming:** The executable and token variable are now `rithost` and `RITHOST_TOKEN`. The hosted MCP serverInfo name and HTTP Bearer realm are both `rithost`; update any client configuration that expects the previous spellings.

## Which clone command should I use?

| Source | Command | Token |
| --- | --- | --- |
| Local supported Git repository | `rit clone PATH DEST` | None |
| Local RITHOST loopback snapshot | `rit clone http://127.0.0.1:PORT/NAME.git DEST` | RITHOST server token; a scoped policy token for a registered snapshot |
| GitHub or another Internet host | `git clone URL DEST` | Public GitHub repositories do not require a token; use your Git client's standard credentials for private repositories |

A RITHOST token authenticates access to your local service; it is not a GitHub token. RIT's native `clone` does not support GitHub URLs and does not promise full Git parity. For a GitHub repository you can first use stock Git, then try `rit -C DEST tui --read-only` on supported repository layouts. Do not send or commit either type of token.

## Interactive workspace

![Actual PTY capture of RIT marked-file view on a disposable fixture](docs/assets/rit-marked-demo.png)

Use **m** to show marked files only, **n/N** to jump between visible marks, and **Esc** to return to the complete tree. Search still scopes the marked-only view; folded folders temporarily expand without losing their prior state. Filtered-out marks remain selected for explicit batch confirmation. Marks alone never change the index. Press **?** for Help: arrows or **j/k** scroll its commands, **Esc** or **?** returns to the same file, and **q** quits. On supported Unix worktrees, status, diffs and staging respect the owner execute bit and repository-local `core.filemode=false` preserves tracked index modes. Narrow hidden previews do not read diffs, and mutation keys are blocked while the terminal is too small to show the selected row.

In the 10,000-row synthetic release benchmark, warmed mark-and-draw CPU p95 fell from 11.3271 ms to 0.0871 ms (same machine/toolchain, median across three interleaved runs). This is processing time, not network, filesystem, or end-to-end terminal latency; draw-only p95 did not improve. See [the benchmark and limits](crates/rit-ui/PERFORMANCE.md).

## Build and install independently

Linux x86_64 development. CI uses Rust 1.101.0, the committed Cargo.lock and a C toolchain for native dependencies. Git, Python 3 and OpenSSL are needed for the test fixtures, not to operate the native TUI.

From a trusted checkout, `./install.sh` builds and installs both binaries under
`~/.local/bin` and the optional shell helper under `~/.local/share/rit`.
No root or shell startup changes. Use `./install.sh --prefix /absolute/path`
for a separate install. Identical files are reusable; different existing files
are refused. Use a fresh prefix to try an upgrade without replacing your earlier
install. A handled failure removes only files published by that attempt;
power loss or SIGKILL can leave staged files or a partial install. Inspect
the prefix before retrying.

```sh
cargo build --locked --bin rit
cargo build --locked --bin rithost
cargo install --locked --path . --bin rit
cargo install --locked --path . --bin rithost
```

## First-run setup: optional Git command mode

After installing with `install.sh` or the Arch package, run `rit` without
arguments in a terminal. The first launch opens a setup question:

```text
Replace Git command with the RIT core in new interactive shells? [y/N/q]
```

- **No** (default): saves the decision and leaves shell startup files untouched.
- **Yes**: previews and appends a labeled, conditional block to your existing
  Bash `~/.bashrc` or Zsh `~/.zshrc` (selected using your login `SHELL`).
  Open a new interactive shell to use RIT as `git`; the block respects
  existing Git aliases/functions and won't replace them.
- **q** or EOF: exits without saving, so you can choose next time.

`rit setup --status` shows your saved choice; `rit setup` changes it later.
Selecting No after enabling makes the exact RIT-managed block inert. Use
`rit_git_disable` to restore Git in any currently enabled shell, or reopen
it. To remove the inert block completely, delete only the lines between the
`RIT managed Git mode v1` opening and closing markers, including the markers,
from the startup file you originally selected. The setting lives in
`~/.config/rit/git-mode-v1`; the setup checks for unsafe permissions,
symlinks, extended attributes/ACLs and independent file changes, refusing uncertain edits. Don't edit
the settings/startup files concurrently with setup. Custom shell startup
logic may bypass the hook; Bash login shells need to load `.bashrc` as usual.

Only the first **interactive no-argument** invocation opens onboarding;
noninteractive scripts, piped input and normal commands never prompt.
No Git executable is renamed or removed. The existing `rit` command works
regardless of your decision, and `command git` bypasses RIT mode. On a direct
Cargo install without the packaged helper, use the manual approach below or
install via `install.sh`.

### Manual shell control

In Bash or Zsh, select the helper path for how you installed RIT:

```sh
# User-local install.sh (add ~/.local/bin to PATH if needed):
. "$HOME/.local/share/rit/git-mode.sh"
# Arch/CachyOS package instead: . /usr/share/rit/git-mode.sh
rit_git_enable
rit_git_status
git --version          # RIT in this shell
rit --version          # RIT remains available by name
command git --version  # installed stock Git
rit_git_disable        # restore the original lookup
```

Sourcing the file does not enable the mode. To opt in every time, add the
chosen source line and `rit_git_enable` to your **interactive** Bash or Zsh
startup file. Remove those lines to opt out on future shells. The shell
function never replaces a Git file, is not exported to child scripts and
refuses to overwrite your existing Git alias or function. Fish and PowerShell
are not supported by this helper.

RIT is not a drop-in implementation of every Git command or flag. There is no
automatic retry with stock Git if RIT refuses a command. Test in a disposable
repository; for GitHub remotes and any unsupported command, explicitly use
`command git`, for example `command git clone URL DEST`.

### Arch Linux / CachyOS (x86_64)

Use the pinned [local PKGBUILD](packaging/arch/PKGBUILD), not an official
repository or AUR package. On a current Arch/CachyOS system with `base-devel`,
inspect the recipe, then build as a regular user and install with pacman:

```sh
cd packaging/arch
makepkg -si
pacman -Ql rit-suite
```

The recipe installs `/usr/bin/rit`, `/usr/bin/rithost`, and the optional
helper. It neither provides nor conflicts with the Git package and does not
own `/usr/bin/git`. To remove it, disable the mode, remove any manual startup
lines, then run `sudo pacman -R rit-suite`. No Git or repository files are
removed.

## Local demo (disposable directory)

```sh
mkdir demo && cd demo
mkdir host
rithost --root host create example
rit init work
printf 'hello\n' > work/example.txt
rit -C work add example.txt
rit -C work commit -m 'First commit' --name Demo --email demo@example.invalid
rit -C work tui
rit -C work push ../host/example.git
rit clone host/example.git fresh
rithost --root host tui
```

Use `--help` on each binary for implemented flags. RIT TUI: j/k or arrows move, h/l navigates the tree, / searches, s stages the selected file through the native index, u unstages it, Space marks files, S previews and confirms all marked files (including filtered-out rows), d shows details, v opens typed split diff, ? help, q quit. The detail pane lazily shows staged and unstaged file changes. In typed diff, j/k selects a complete unstaged hunk, Tab toggles split/unified, s opens hunk confirmation, Enter confirms, Esc cancels. L enters typed unified line mode, Space marks only changed rows, [/] move between hunks, s confirms the exact selected change IDs, Enter stages. Partial line/hunk staging modifies only index bytes; ambiguous non-final missing-newline merges, mode/presence changes, binary and over-limit text are explicitly disabled. Enter confirms the marked file batch; Esc cancels without changing index. Stage/unstage update a selected batch in one index publication. The working tree is never modified by unstage. The TUI rejects stale index/HEAD views and locks actions on uncertain outcomes; reopen to refresh. Use `rit tui --read-only` or `rithost tui` for read-only views. Non-TTY renders a deterministic snapshot without actions.

```sh
rit -C work diff example.txt
rithost --root host import copy work
rithost --root host export copy snapshot.git
```
Import/export preserve only the supported HEAD branch as verified bare snapshots, not an entire repository or multi-branch backup. Local push requires a distinct, non-nested bare target with the matching symbolic branch and a simple core configuration (the single inert origin URL from a stock bare clone is also accepted). It refuses a checked-out repository (including its direct `.git` directory), registered linked worktrees and non-fast-forward updates.

## Authenticated loopback-only HTTP snapshot

Set a fresh random token (32–128 visible ASCII characters) in your shell without saving it into the repository. For a disposable demo, `export RITHOST_TOKEN="$(python3 -c 'import secrets; print(secrets.token_urlsafe(40))')"`. In one shell:

```sh
rithost --root host serve example --port 0
```

The printed URL is a literal loopback address with the chosen port. Use the same token in a separate terminal:

```sh
rit clone http://127.0.0.1:PORT/example.git network-copy
```

A stock Git client can clone this narrow protocol-v0 snapshot using
`GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.extraHeader GIT_CONFIG_VALUE_0="Authorization: Bearer $RITHOST_TOKEN" git -c protocol.version=0 clone ...`.
Do not put this token in a URL, command history, or Git configuration. Use only a disposable local token. This plain HTTP mode is deliberately loopback-only; it does not implement TLS, SSH, Git fetch negotiation or receive-pack, user/team permissions, public access or multi-repo hosting. The served branch is frozen at startup: stop and restart the server to publish a new read-only snapshot. Local push/import/export remain separate commands. Ctrl-C stops the listener. Unset the token after use.

## Experimental local policy database

The operator-only `rithost policy --database <path>` subcommands maintain a local SQLite database: orgs/users/teams, repository metadata, grants, scoped random tokens, expiry and revoke, and transactional audit. For example, initialize a new database under an operator-private directory and inspect commands with:

```sh
rithost --root host policy --database operator-private/policy.sqlite init
rithost --root host policy --database operator-private/policy.sqlite --help
```

Create org and user IDs, add their membership, register repository metadata, grant an explicit role and use `issue-token` only in your private terminal; it prints the secret once. For a local policy check pass the token in `RIT_POLICY_TOKEN` and use `check-token <repo-id> <read|write|admin>`. The command uses the system UTC clock, not a user-supplied time. Never log or commit tokens. Legacy policy-only registration rows do not create or map Git directories. The new managed registry creates physical bare repositories via immutable ID and enables a separate scoped read-only loopback service. Keep the SQLite database and its sidecars outside the dedicated repository root, on trusted local storage in a private directory.

## Registered repository loopback service (operator-only)

Use a **new empty directory** for the managed root. Keep the database outside that directory, and do not use the legacy `serve` command for managed repositories. A separate root identity marker prevents the legacy Host interface from serving that root.

```sh
mkdir -p managed-repos private-control
chmod 700 private-control
rithost --root managed-repos policy --database private-control/policy.sqlite org demo
# Example printed org ID is 1. Use actual returned IDs in these commands.
rithost --root managed-repos managed --database private-control/policy.sqlite init
rithost --root managed-repos managed --database private-control/policy.sqlite create --org 1 demo
rithost --root managed-repos managed --database private-control/policy.sqlite inspect 1
```

The printed ID/path is for the trusted local operator only. To seed the new bare repo, use `rit -C a-local-fixture push <path-from-inspect>` with matching branch. Grant a user membership and an explicit read grant via policy CLI, then issue a short-lived token for the **actual repo ID**. Start **one** immutable registered snapshot:

```sh
rithost --root managed-repos managed --database private-control/policy.sqlite serve 1 --port 0
```

The server prints a literal loopback URL like `http://127.0.0.1:PORT/registered/1.git`. Set the issued token privately in `RIT_POLICY_TOKEN` for `rit clone <url> <fresh-folder>`. Stock Git can use the same bearer token via an ephemeral `http.extraHeader` environment config. Do not expose tokens in URLs/logs/history. Live policy is checked at discovery and upload, again before pack release, and errors fail closed. Revocation cannot recall bytes already sent. This is plaintext loopback, not production auth. To reconcile a simulated interrupted repository creation, use `managed ... recover`; unmatched existing destinations and stale staging files are never automatically deleted or adopted. No physical power-loss guarantee.

## Native local fetch

Fetch the selected symbolic HEAD branch from an explicit local repository into a single non-force remote-tracking ref:

```sh
rit -C work fetch ../another-local-repo --alias demo
```

If the source branch is `feature/x`, the target is `refs/remotes/demo/feature/x`. This imports verified immutable objects and compare-and-swaps the tracking ref only if the update creates it or fast-forwards. No remote config, FETCH_HEAD, tags, working directory, index or local branch is changed; a rewind is refused. For local fetch use an explicit local path. No pull/merge action is implicit. For registered loopback HTTPS see below.

The managed registry supports `managed ... list` and `managed ... tui` to view registered immutable IDs, org/name, pending/active state and marker/metadata health. Identity health is not pack integrity. The TUI is read-only and never creates/reconciles/deletes automatically. Registry recovery is exercised using actual test-child SIGKILL at four staged publication boundaries in addition to simulated errors; physical power loss remains unverified.

## Verified registered HTTPS (loopback only)

Registered TLS serves a fresh immutable snapshot per authorized request using explicit operator certificate and key files. Plain HTTP stays frozen at startup. The certificate must be valid for the literal **127.0.0.1 IP address**; issue a short-lived test certificate with an IP SAN from an explicit test CA. Keep keys and tokens outside the repository, restrict key permissions, and never trust an unrelated CA automatically.

```sh
rithost --root managed-repos managed --database private-control/policy.sqlite serve 1 --port 0 --tls-cert server.pem --tls-key server.key
rit clone https://127.0.0.1:PORT/registered/1.git fresh --ca-cert ca.pem
rit -C fresh fetch https://127.0.0.1:PORT/registered/1.git --alias demo --ca-cert ca.pem
```

Set `RIT_POLICY_TOKEN` securely in the clone process environment. Stock Git can use its explicit CA file plus ephemeral bearer header. Wrong CA, wrong IP SAN, missing CA and failed auth are refused; no TLS verification override or plaintext fallback. HTTPS remains literal loopback and a single advertised symbolic branch. Native reader now accepts bounded full SHA-1 PACK v2 with backward OFS deltas from a stock Git upload-pack v0 fixture. REF-delta/thin packs, sideband negotiation, arbitrary providers, network push and SSH are unsupported. Rustls/tokio-rustls with AWS-LC provider (native C build). Registered HTTPS fetch downloads and verifies a complete temporary snapshot, then advances one explicit tracking ref by CAS. It does not negotiate incremental objects, bind the alias to a URL, update config or FETCH_HEAD, or merge. A running registered TLS listener discovers updated tips on subsequent requests. Each response is internally consistent; a GET followed by a POST selecting a different current tip fails for an old want, so rediscover and retry. Concurrent snapshot preparation is capped at two (not a total process memory cap). Use a distinct alias for each trusted source.

Receive-pack remains deliberately disabled on every listener. A strict one-command proposal parser and a managed-bare existing-object fast-forward publication primitive are independently tested building blocks only. They do not authorize a network write or validate an incoming pack together. Live write-policy transaction, quarantine/closure validation, receive advertisement and durable response recovery remain release gates.

## Read-only historical navigation and agent tooling

```sh
rit -C work refs --limit 100
rit -C work history refs/heads/main --limit 50
rit -C work tree <full-commit-oid> --limit 1000
rit -C work history-tui
rit -C work reflog --limit 20 --tui
rit -C work worktrees
rit -C work stash list --limit 20
rit -C work stash inspect <full-stash-commit-id>
rit -C work stash inspect <full-stash-commit-id> --tui
rit -C work show-file <full-commit-oid> path/to/file
rit -C work show-file --raw <full-commit-oid> path/to/file | wc -c
rit -C work show-file --export-new /absolute/output/new-file <full-commit-oid> path/to/file
```

Effective direct refs and parent edges are shown; history returns a bounded traversal prefix and TUI selects a ref (Tab/Enter) or exact commit (Enter historical tree, Esc back). The UI presents validated topological parent edges with outside-prefix boundary markers, not a fabricated lane graph; no checkout/index/worktree writes. In the ref pane, press / to filter ref names by typed subsequence and Esc to clear, or press = to compare the viewed snapshot with the selected ref, with exact IDs and ahead/behind counts only for complete graphs; an incomplete graph yields unknown. A moved ref inventory is refused; reopen history. Tree metadata shows path/mode/type/OID, not blob contents. Exact full refs/OIDs only; unsupported symbolic refs omitted or refused.

In the historical tree, press `v` on a file to inspect a bounded, verified text preview (or metadata-only binary/unsafe content). Escape returns to the previous selection. This does not export or restore any file. Press `d` for a bounded first-parent comparison of the selected historical file, or keys `1`–`9` for the numbered parent, not a worktree diff. Linux `--export-new` creates only a new file in a trusted existing directory outside repositories; no overwrite or fallback. See [export limitations](docs/export-new.md) and [merge-parent preview](docs/merge-parent-preview.md). The explicit `--raw` CLI mode writes verified original regular-file bytes only to non-terminal stdout; the consumer handles the bytes safely. See [historical file preview](docs/historical-file.md), [comparison](docs/history-compare.md) and [raw output](docs/historical-raw.md).

See [MCP setup and skill packages](docs/MCP.md). Both binaries implement pinned read-only stdio JSON-RPC. Codex registration was tested with an isolated temporary profile; raw MCP requests executed against both binaries. No claimed agent inference, OpenCode or OMP compatibility.

## Branch creation and merge preview

```sh
rit -C work branch
rit -C work branch new-local --start refs/heads/main
rit -C work merge-preview refs/remotes/demo/feature --tui
rit -C work switch-preview refs/heads/new-local
```

Branch creation is an absent-ref CAS, not a checkout. Merge preview classifies already-up-to-date / fast-forward / diverged and shows a bounded two-tip file metadata difference plus dirty/unknown status. It does **not** calculate a merge result or predict conflicts, and never updates HEAD/index/worktree.

The switch preview is a conservative read-only assessment of exact local branch tips, changed paths, dirty/index state and occupied destinations (including ignored files, case aliases and symlink/type collisions). In history TUI select a local branch and press `p`. It may refuse safe Git operations and cannot authorize a later checkout. Reopen after external changes. No multi-path checkout mutation is implemented.

## Stock pack compatibility pilot

The native HTTPS client can read a one-branch stock upload-pack v0 fixture with bounded SHA-1 PACK v2 OFS deltas. Preflight verifies checksum, object count, exact deflate consumption, decoded and reconstructed byte budgets, backward base, instruction lengths and depth (up to 16). Native Gitoxide indexes the accepted pack in the private same-filesystem clone stage, and verified object identity/closure must match the advertised tip exactly before final publication. The 8 MiB wire/raw/expanded budgets are not an overall RSS cap; the indexer uses an internal private temporary mmap and per-buffer allocation limit. No external provider, REF-delta/thin pack, sideband or network write support. Test-only stock Git generates fixture packs and serves the oracle over loopback.

## Tests and measurement

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets --locked
cargo build --locked --bins
python3 tests/tui_cli_pty.py target/debug/rit target/debug/rithost
python3 tests/tui_batch_pty.py target/debug/rit
python3 tests/tui_hunks_pty.py target/debug/rit
python3 tests/tui_lines_pty.py target/debug/rit
python3 tests/managed_tui_pty.py target/debug/rithost
python3 tests/https_cli.py target/debug/rit target/debug/rithost
python3 tests/stock_https_delta_cli.py target/debug/rit
python3 tests/mcp_cli.py target/debug/rit target/debug/rithost
python3 tests/history_cli_pty.py target/debug/rit
python3 tests/http_cli.py target/debug/rit target/debug/rithost
python3 tests/scoped_http_cli.py target/debug/rit target/debug/rithost
cargo build --release --locked --bin rit
python3 bench/local.py --rit target/release/rit --files 100 --runs 5
python3 bench/resources.py --rit target/release/rit --rithost target/release/rithost --files 1000 --runs 5
```

The [Linux CI workflow](.github/workflows/ci.yml) builds both binaries and runs the workspace tests, local quickstart, real terminal tests, loopback HTTP/TLS and MCP fixtures, and disposable Git oracles. Neither CI nor these local fixtures deploys a service. Opt-in benchmarks and the legacy two-binary comparison `tests/fuzzy_refs_pty.py` are manual; the comparison needs a separate alpha10 binary. No Git process is started by runtime code.

### TUI performance budget

| Workload | Target on the 10k-row release fixture | Prior measured reference |
| --- | --- | --- |
| Warm navigation, thread CPU p95 | ≤ 1 ms | 0.0380 ms |
| Filter and draw, thread CPU p95 | ≤ 16 ms | 6.7362 ms; separate rerun 15.6841 ms |

These are local processing targets and historical measurements, not CI pass/fail thresholds or an SSH/network latency claim. Timings exclude real terminal output, Git I/O and display latency. See the [benchmark procedure and limitations](crates/rit-ui/PERFORMANCE.md); there is no measured GitHub clone performance.

Local registry operators can run `rithost --root ROOT managed --database DB verify-head ID` for a bounded native closure check (no repair or publication). See [verify-head](docs/managed-verify-head.md).

Read-only HEAD reflog records old/new IDs without author/message fields; TUI Enter verifies the exact destination snapshot without restoring it. See [reflog](docs/reflog.md). Linux `worktrees` inspects only primary-repo linked registration slots (not checkout paths or live linked-worktree admission). See [worktree inventory](docs/worktrees.md).
Local operator `rithost --root ROOT managed --database DB verify-heads ID1 ID2` checks up to eight explicitly selected IDs and returns per-ID state, nonzero if any not verified. See [verification](docs/managed-verify-head.md).

`stash list` lists recorded IDs; `stash inspect` verifies the selected stash commit/base/index/optional untracked root tree identities and types, without applying or dropping it. See [stash inspection](docs/stash.md). In `reflog --tui`, select a snapshot file and press v or Enter for verified bounded text preview; Esc restores file and log selection. See [reflog file preview](docs/reflog-file.md).
Local operators can also select an exact non-HEAD branch for bounded verification: `rithost --root ROOT managed --database DB verify-branch ID refs/heads/NAME`; see [limits](docs/managed-verify-head.md).

Selected-branch local clone copies the verified reachable objects for one exact branch, checks out its snapshot and rechecks the source tip before publishing. A missing branch or existing destination is refused. This is a snapshot, not a lock on future source updates; no other branch is implicitly tracked. Default fetch and push retain their existing semantics. Use `rit push --branch refs/heads/topic --to refs/heads/review --expect-tip absent BARE` to create a branch locally; pass its exact old SHA instead to fast-forward. Selected push requires a simple core-only bare config (explicit bare=true) and no linked worktrees. A refusal can leave copied objects without changing the ref. The source recheck is not a cross-repository transaction.

For local repositories, `rit fetch /path/to/source --branch refs/heads/topic --tracking-ref refs/remotes/team/review` selects one source branch independently of its HEAD. Both flags are required together. Only the named remote-tracking ref can advance, and only by fast-forward or initial creation. The source tip is rechecked before the destination's compare-and-swap; these are not a cross-repository transaction. A refused fetch can leave unreferenced objects, but does not check out files. Omit both flags for the existing HEAD/alias behavior.

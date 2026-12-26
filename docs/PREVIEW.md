# First local preview: Linux x86_64

This is a source preview, not a published release or a stable Git replacement. Start with disposable local repositories. RIT is the client; RITHOST is the local operator tool. You can install either without installing the other.

Source repository: [NirussVn0/rit-rust](https://github.com/NirussVn0/rit-rust). These instructions build from source; no binary download is required.

## Run it

With Rust 1.101.0, Cargo and a native C build toolchain installed, run from the source root:

```sh
cargo install --locked --path . --bin rit --root "$HOME/.local/rit-preview"
cargo install --locked --path . --bin rithost --root "$HOME/.local/rit-preview"
export PATH="$HOME/.local/rit-preview/bin:$PATH"
rit --version
rithost --version
sh examples/local-preview.sh
```

Both version commands should print `0.20.0-alpha.20` with the respective binary name. The [runnable quickstart](../examples/local-preview.sh) creates a fresh private directory and prints its path. It commits a file, creates a topic branch, pushes it into a differently named branch in a local bare repo, clones that branch, fetches its tracking ref, and inspects a pull plan. Expect equal tips, a clean worktree and an up-to-date decision: nothing is applied. It also creates and inspects a registered repository in a separate new host root without starting a listener. The directory is kept for inspection.

For other branch names, use the script’s explicit create, push and clone sequence rather than assuming a branch already exists.

## What to expect

| Use case | Preview boundary |
|---|---|
| Local branch exchange | Explicit branch clone, fast-forward fetch and leased push to a supported bare target; no force update. An interrupted copy can leave unreferenced objects. |
| Review before acting | Read-only pull plan compares exact tips and local state; not a checkout, a merge, an authorization or a lock on later changes. |
| Keyboard review | Browse historical files, stash roles and branch relationships; graph comparisons are not promises that a checkout will succeed. |
| Hosting | Local operator registry, scoped diagnostics and restricted read-only loopback snapshot modes. Not a production Git service. |
| Not supported as stable workflows | General checkout/recovery, mutating pull, merge/rebase, SSH/HTTPS network writes, full Git interoperability or multi-host operational guarantees. |

Pull planning is graph-only: a clean status does not rule out ignored-file collisions. Status and ref checks are not atomic and hold no checkout lock. Each verified object closure is bounded to 512 objects and 8 MiB; larger repositories may be refused. These bounds are not overall memory-use guarantees.

Performance on the target i5/16 GB machine has not been established. See [compatibility](COMPATIBILITY.md) for format limits. The project's own code is [MIT licensed](../LICENSE); third-party components retain their own [declared licenses](DEPENDENCIES.md). This is a metadata inventory, not certification of binary redistribution notices or obligations. Cargo.lock pins dependency versions and registry crate checksums. It does not authenticate a source archive or executable: for an archive, compare `sha256sum FILE` to the digest obtained independently for that exact artifact. No public downloads or signed release are implied.

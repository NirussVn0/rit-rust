---
name: rit
description: Use the native RIT client for read-only Git repository inspection, verified local transfers and guarded index edits in a designated repository. Do not assume full Git parity.
---
# RIT client
- Confirm the repository path is the intended one; prefer the scoped `rit -C <repo> mcp` read-only tools for agent inspection. They expose metadata, not file contents or arbitrary paths.
- `rit -C <repo> status`, `refs`, `history`, `tree <full-ref-or-oid>` and `history-tui` are native read-only operations. Historical tree does not checkout. Select a historical file and press `v` for a safe preview or `d` for a bounded first-parent comparison (keys 1–9 choose exact numbered parent). Use `show-file --raw <full-commit-id> <path>` only with a safe non-terminal consumer; normal preview is the default.
- `rit -C <repo> tui`: s stage selected file, u unstage, S confirm marked files, v typed split diff, L select exact change rows, Space mark, s review, Enter confirm. Escape cancels. Stale or uncertain view requires reopening.
- Explicit local `fetch <source> --alias demo` changes one tracking ref only, and never force-updates. `clone` creates only a new destination; `push` is local bare fast-forward only. HTTPS supports the documented registered loopback scope, not arbitrary remote providers.
- Require specific authorization before destructive operations, external pushes, deployment or merge actions. Never substitute shell Git wrappers for unsupported RIT actions. Git is the test oracle for disposable fixtures.
- Treat tool errors as errors, verify actual index/ref state after an ambiguous result, and never retry blindly.
See README.md and docs/COMPATIBILITY.md for tested limits.

- On Linux, `show-file --export-new /absolute/output/new-file <full-commit-id> <path>` publishes only to a new name in an existing trusted directory outside repositories. Check source and destination scope first; do not retry blindly if the directory-sync error says the file was published. See docs/export-new.md.

- Use `reflog --limit 20 --tui` to inspect a recorded destination without resetting or checking out. Recorded IDs are not proof of object availability. `worktrees` is Linux registration inventory only; no external path, liveness or linked checkout support.

- `stash list --limit 20` gives recorded metadata IDs; `stash inspect <full-stash-commit-id>` verifies selected role commits and root trees; use exact role IDs for historical inspection, never apply/pop/drop. In reflog TUI use Enter snapshot, j/k file, v/Enter preview, Esc back.

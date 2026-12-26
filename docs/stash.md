# Inspecting stock Git stashes

Run `rit stash list --limit 20` to see the newest recorded IDs. The printed
ordinal is a display label, not a stable selector. Copy a full ID to
`rit stash inspect <id>`; its output is one `role commit tree` row per snapshot.
For example, `rit show-file <index-commit> README.md` shows the staged version,
not the worktree version. Missing and present-but-empty logs have distinct output;
neither implies that unreachable stash objects have been located.

Inspection is limited to the newest 256 logged entries. It verifies commit and
immediate root-tree object identity and type, requires a base, an index parent
based on that base, and optionally a parentless untracked-files snapshot. Role
names describe the conventional topology, not authorship or the presence of
every nested blob. Unsupported commits or missing objects fail rather than
falling back to HEAD. Listing verifies reflog syntax (1 MiB total, 16 KiB per
record), not object existence. No apply, pop, drop, dispatch to Git or index write.

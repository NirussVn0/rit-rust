---
name: rithost
description: Inspect and operate a designated local RITHOST managed registry with scoped repository policy. Use the read-only MCP tools for agent inspection and keep credentials private.
---
# RITHOST
- Only work in the explicit operator-owned dedicated managed root and its separate Control SQLite DB. Never adopt an unrelated directory or delete stale staging paths automatically.
- `rithost --root <root> managed --database <db> list` and `tui` are read-only; identity health is not full Git object integrity.
- `managed ... create --org <id> <name>` and `recover` require an explicit repository/operator action. Pending/foreign identity conflicts remain explicit. Use Git fsck only as an oracle in disposable tests.
- `managed ... serve <repo-id>` is a single frozen registered branch snapshot on loopback. HTTPS requires explicit TLS certificate/key and scoped token, not a public listener.
- `managed ... mcp <repo-id>` launches read-only MCP fixed to the immutable ID. Pass a valid short-lived `RIT_POLICY_TOKEN` securely through the process environment, never command arguments or logs; verify live authorization for each call.
- Never expose credentials, broaden tokens/grants, bind publicly, or change/deploy an external service without explicit authorization. Revocation cannot recall bytes already released. Legacy mode is separate and cannot serve managed roots.
See README.md and docs/MCP.md for setup and compatibility limits.

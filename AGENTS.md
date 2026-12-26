# RIT development guide
- Keep source, tests and technical docs in this repository; keep working plans, tasks, personal data, secrets and private logs elsewhere.
- Rust runtime must not wrap Git or libgit2. Stock Git is permitted as an oracle in disposable test fixtures.
- Preserve existing repository/index/ref bytes and canonical object identities. Use verified object reads, no-replace publication, locks, exact compare-and-swap and explicit unsupported states.
- Local-only prototypes are not production hosting. Keep read-only paths read-only, validate scope on each request, never log tokens, enforce explicit trust for TLS and no insecure fallback.
- Test with the committed Cargo.lock; run fmt, strict Clippy, workspace tests and actual executable PTY/HTTP/MCP fixtures before claiming a feature. Report manual/ignored tests separately.
- Stage only intended changes; document tested behavior, gaps and recovery. No external push/deployment or destructive operation without explicit owner authorization.

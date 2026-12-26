# Receive crash witness (local fixture, no transport)

Run `cargo test --locked -p rit-host --test receive_crash`. The ignored
helper is invoked explicitly as a subprocess by the one ordinary test.
It is not a second independent test.

In a disposable managed bare repository with both object closures already
present, a writer records the expected and proposed tips, syncs the intent
and its directory, then a child performs the native fast-forward CAS and
exits before recording an outcome. On reopening, the intent survives,
the proposed tip is visible, a stale retry fails and no receipt exists.
A separate repository can reach exactly the same tip via a different
writer. The tip is therefore not a receipt attributable to the intent.
An altered retry is not equivalent to the original; an independent control
database also rejects the token after revocation and reopen.

**HOLD network receive and automatic recovery.** The SQLite authorization
check and Git mutation in this fixture are deliberately separate. Neither a
positive authorization audit nor the durable intent proves completion.
This is process-exit coverage, not a power-loss test or proof of ordering
across stores. Before enabling writes a design must exclude untracked ref
writers, coordinate live revocation, bind exact request and actor to a
unique durable operation and verify the recovery decision at every crash
boundary. On an ambiguous result, withhold the success receipt and do not
move the ref again.

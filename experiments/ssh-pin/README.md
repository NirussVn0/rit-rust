# Fixed-path SSH transport experiment

This is a disposable Rust loopback fixture, not a product SSH service.
It implements Git protocol v0 for a single advertised merge tip with twelve reachable objects,
one exact command (`git-upload-pack '/fixture.git'`), one Ed25519 public key
and at most one accepted SSH session channel per connection. There is no
process execution, arbitrary path resolution, shell, PTY, forwarding, push,
incremental fetch, negotiation or provider integration. No production keys.

From this directory, with Rust 1.101.0, Git and OpenSSH:

    cargo fmt -- --check
    cargo clippy --locked --offline -- -D warnings
    cargo run --locked --offline
    python3 oracle.py
    python3 stock_ssh.py target/debug/rit-ssh-pin-fixture

Fetch dependencies before offline builds. For a custom CARGO_TARGET_DIR,
substitute its executable path. The default run checks native pinned host and
user authentication (including wrong keys), then exchanges a Git advertisement,
want, NAK and pack. The Python stdio oracle independently constructs the
synthetic Git objects and pack, verifies a stock Git v0 clone, exact tip, bytes
and fsck. The separate OpenSSH oracle generates a fresh temporary client key
and known_hosts file, pins the in-memory host key communicated by the test
process, asserts that a different repo path is refused, then runs a real stock
Git clone over loopback SSH with the allowed path. No system ssh-agent or
global trust file is required. This is not TOFU guidance for deployments.

Dependencies: russh 0.63.2 (Apache-2.0), Tokio (MIT), rand (MIT/Apache-2.0).
The separate lockfile pins transitive versions. Git is a test oracle only.

Alpha11 also exercises an in-memory synthetic read grant bound to one immutable
registration ID and authenticated client key. Revocation or path reassignment
after advertisement yields zero pack bytes. The grant lock fences enqueue, not
delivery of already queued bytes. This is not the SQLite registry, persistent
policy, or a product endpoint.

Alpha12 replaces the synthetic grant with rit-control's SQLite control plane
(disposable in-memory DB). A test-only pinned SSH principal is associated with
a scoped Read token issued to a real org member. A logical managed root and
two registered, activated repositories have distinct IDs and markers. The
session verifies the selected binding against the pinned tuple and checks
the current token policy before advertising and before enqueueing pack bytes.
Revoking the user grant or changing the selected ID after advertisement must
release zero response bytes. The oracle checks fixed-path OpenSSH clone,
wrong path, exact HEAD and file bytes, and git fsck. The fixture clock is fixed;
no disk registry, filesystem root attestation, production SSH mapping or
cross-process revocation atomicity is claimed.

### Current fixture (alpha13)
The SSH server now creates a disposable owner-private directory, a real SQLite
registry and two registered bare repos through rit-host's ManagedHost. It
seeds the fixed test content through rit-core object insertion and ref CAS,
closes the host and reopens the existing on-disk binding. It checks token
scope, repo ID, root/repo markers and HEAD at advertisement and again when
a want arrives. It builds the full pack from the registered repository using
the same bounded native pack generator as HTTP, then repeats the identity,
ref and permission checks immediately before enqueue. The checked-in pack is
not served. Native cases additionally change the disk marker or advance the
tip between advertisement and want; both must return zero pack bytes.
This is a fixed-tip isolated protocol test, not a dynamic general-purpose
service. The in-process lock fences local changes, not simultaneous external
filesystem edits, external SQLite writers or already queued bytes.
Added fixture-only dependencies: local rit-host/rit-core (MIT), tempfile
(MIT/Apache-2.0). No SSH listener is added to either product binary.

Alpha14 seeds a four-commit diamond (base, left, right, ordered two-parent
merge) with 12 reachable objects. The SSH oracle checks the shared base, both
parent versions of state.txt, selected tree paths and checked-out merge bytes.
Only the fixed main tip is advertised; this is not multi-ref negotiation.

# RIT tree UI: processing benchmark

The read-only tree projection is cached by the exact search query, collapsed
folder set and marked row set. A new view invalidates the projection. Directory
counts are accumulated while building the temporary tree, and an empty query
skips matching work. Ordinary navigation and rendering reuse the projection.
A changed query still rebuilds it; this is not a general incremental index.

The benchmark creates 1,000 and 10,000 synthetic rows in nested directories,
prewarms the projection, and takes 100 samples after 10 warm-up calls for each
operation. Rendering writes to an in-memory byte buffer; backend callbacks,
filesystem reads, actual terminals and SSH are excluded. Navigation alternates
adjacent positions near the end (not a best-case first-row lookup). Filter
samples alternate two different queries and include reconciliation and rendering.
Linux uses thread CPU time via the test-only libc dependency; elapsed wall
time is also reported. Timing-call overhead is included and affects especially
the shortest samples. This does not measure actual user-perceived latency,
memory consumption, or real-repository behavior.

## Reproduce

Run with the same release toolchain and dependencies for both versions. From
the workspace, run this three times; the test is ignored in normal unit tests:

```sh
NO_COLOR=1 cargo test -p rit-ui --release ui_processing_benchmark -- --ignored --nocapture
```

The original implementation before caching was commit
`0b60877d998a5c3d69d37f485759700c520c6eec`. To test it without checking out
or modifying your current tree, export the complete old **tracked** workspace
with its lockfile, copy the exact same benchmark source, and add its test-only
Linux dependency. Run offline (after the pinned dependencies have been cached)
and confirm the only lockfile change is the direct libc edge in the rit-ui
package. Do not compare builds with changed dependency versions.

```sh
baseline="$(mktemp -d)"
git archive 0b60877d998a5c3d69d37f485759700c520c6eec | tar -x -C "$baseline"
cp crates/rit-ui/src/benchmark.rs "$baseline/crates/rit-ui/src/"
printf '\n#[cfg(test)]\nmod benchmark;\n' >> "$baseline/crates/rit-ui/src/lib.rs"
printf '\n[target.\047cfg(target_os = "linux")\047.dev-dependencies]\nlibc = "=0.2.192"\n' >> "$baseline/crates/rit-ui/Cargo.toml"
cp "$baseline/Cargo.lock" "$baseline/Cargo.lock.before"
(cd "$baseline" && NO_COLOR=1 cargo test -p rit-ui --offline --release ui_processing_benchmark -- --ignored --nocapture)
diff -u "$baseline/Cargo.lock.before" "$baseline/Cargo.lock" || true
```

Reference crate versions: crossterm 0.28.1, unicode-width 0.2.3,
anyhow 1.0.105 and libc 0.2.192; the original pinned lock is retained in Git.

## Measured sample

Linux x86-64 cloud runner, rustc 1.101.0, crossterm 0.28.1, unicode-width
0.2.3, anyhow 1.0.105, libc 0.2.192; release profile, monochrome.
Each entry is the median of the respective p50/p95 from three runs per
implementation, in milliseconds of thread CPU. Runner contention varied.
No i5 hardware or SSH path was measured.

| Rows | Operation | Original CPU p50 / p95 | Cached CPU p50 / p95 |
|---:|---|---:|---:|
| 1,000 | Render | 1.0283 / 1.9343 | 0.0266 / 0.0320 |
| 1,000 | Navigate | 1.9720 / 2.2344 | 0.0041 / 0.0048 |
| 1,000 | Filter + render | 0.7225 / 0.8167 | 0.4675 / 0.5286 |
| 10,000 | Render | 10.1052 / 15.3203 | 0.0290 / 0.0392 |
| 10,000 | Navigate | 21.1336 / 31.6082 | 0.0266 / 0.0380 |
| 10,000 | Filter + render | 8.7968 / 11.7933 | 5.5709 / 6.7362 |

The gains concern only warmed, in-process UI workloads. The cache retains
one projection in memory and trades RAM for repeated-work reduction; memory
overhead and cold startup are not yet benchmarked. A separate reviewer rerun at 10k rows measured cached render/nav CPU p95 0.0400/0.0466 ms and filter+draw p95 15.6841 ms; the filter tail is variable and does not establish a consistent p95 improvement. Color is disabled for this
measurement, and actual patch preview/staging callbacks are not timed.

## Rendering behavior

Color is optional; nonempty NO_COLOR or TERM=dumb disables it, while text badges,
selected-row markers and diff prefixes retain their meaning. Tree and detail
sections are separated in wide windows, and narrow windows offer the detail
toggle (`d`) with compact shortcuts. The Linux PTY fixture exercises real
terminal controls, search, paste protection, focus, selected-file callback
and terminal restoration; the callback itself is deliberately a fixture, not
a Git mutation.

```sh
cargo build -p rit-ui --example tree
python3 crates/rit-ui/tests/pty_smoke.py target/debug/examples/tree
```

The benchmark's direct libc dependency is development-only (MIT OR Apache-2.0,
same version already used transitively on Linux).

# Daily CLI baseline

Run `python3 -B bench/daily.py --rit /absolute/path/to/rit --runs 21` on Linux.
The disposable fixture contains 200 numbered files, one tracked version file,
16 linear commits, one modified path and one untracked path. The status probe
checks that both changed names appear; the history probe compares ordered commit
IDs. The output format and work performed internally need not be identical.

Each sample launches a fresh CLI. Output validation primes the fixture before
measurement. Arms alternate first position; filesystem caches are not flushed.
Median and nearest-rank p95 are end-to-end wall times including process startup
and observation overhead. HWM is the median of sampled /proc process high-water
marks in KiB; short-lived processes may exit between samples. Raw per-process
wall time, CPU, wait4 RSS and observed HWM are emitted as JSON lines.

| Cloud Linux, 21 samples/arm | median ms | p95 ms | observed HWM KiB |
|---|---:|---:|---:|
| Git status --porcelain=v1 | 5.29 | 9.53 | 2296 |
| rit alpha7 status | 14.27 | 49.10 | 3864 |
| Git log (16 commits) | 3.56 | 5.89 | 2008 |
| rit alpha7 history (16 commits) | 4.23 | 14.74 | 3704 |

Historical baseline: local build of rit 0.7.0-alpha.7 (its source revision is not
included in this source preview). This run favors Git,
particularly status. Profile status before redesigning the TUI. Not a host
hardware, cold-disk, network-fetch, interactive input-latency or alpha8 speedup
claim. Use resources.py separately for local clone and startup.

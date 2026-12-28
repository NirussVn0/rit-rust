//! Synthetic UI processing benchmark. Timed operations exclude repository I/O, callbacks and PTY I/O.
use super::*;
use std::time::Instant;

#[cfg(target_os = "linux")]
fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // Test-only Linux measurement: ts points to valid writable storage for the syscall.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) },
        0
    );
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

fn sample<F: FnMut()>(name: &str, n: usize, mut f: F) {
    let mut elapsed = Vec::with_capacity(100);
    #[cfg(target_os = "linux")]
    let mut cpu = Vec::with_capacity(100);
    for _ in 0..10 {
        f();
    }
    for _ in 0..100 {
        #[cfg(target_os = "linux")]
        let c = thread_cpu_ns();
        let t = Instant::now();
        f();
        elapsed.push(t.elapsed().as_secs_f64() * 1_000.0);
        #[cfg(target_os = "linux")]
        cpu.push((thread_cpu_ns() - c) as f64 / 1_000_000.0);
    }
    elapsed.sort_by(f64::total_cmp);
    print!(
        "{n:>5} {name:>14} elapsed p50={:.4} ms p95={:.4} ms",
        elapsed[49], elapsed[94]
    );
    #[cfg(target_os = "linux")]
    {
        cpu.sort_by(f64::total_cmp);
        print!(" thread CPU p50={:.4} ms p95={:.4} ms", cpu[49], cpu[94]);
    }
    println!();
}

#[test]
#[ignore = "manual release-mode benchmark"]
fn ui_processing_benchmark() {
    for n in [1_000, 10_000] {
        let view = View {
            title: "Benchmark".into(),
            rows: (0..n)
                .map(|i| Row {
                    path: format!(
                        "project{:02}/module{:02}/file{:05}.rs",
                        i / 1000,
                        (i / 100) % 10,
                        i
                    ),
                    badge: if i % 2 == 0 { " M" } else { "A " }.into(),
                    detail: "fixture".into(),
                })
                .collect(),
        };
        let mut state = State::new(view);
        // Include navigation and draw separately, and search changes. Use in-memory
        // sink to exclude terminal / SSH I/O; no stage or preview callback.
        let mut output = Vec::with_capacity(32_768);
        state.nav(KeyCode::End, 20);
        sample("render", n, || {
            output.clear();
            draw(&mut state, &mut output, 100, 30, true).unwrap();
            std::hint::black_box(&output);
        });
        let mut direction = false;
        sample("nav", n, || {
            direction = !direction;
            state.nav(
                if direction {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                },
                20,
            );
            std::hint::black_box(&state.selected);
        });
        sample("mark+draw", n, || {
            state.nav(KeyCode::Char(' '), 20);
            output.clear();
            draw(&mut state, &mut output, 100, 30, true).unwrap();
            std::hint::black_box(&output);
        });
        let mut query = false;
        sample("filter+draw", n, || {
            query = !query;
            state.query = if query { "p0f1" } else { "p0f2" }.into();
            state.reconcile();
            output.clear();
            draw(&mut state, &mut output, 100, 30, true).unwrap();
            std::hint::black_box(&output);
        });
    }
}

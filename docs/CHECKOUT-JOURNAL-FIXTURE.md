# Checkout journal experiment

Run `cargo test --locked -p rit-core --test checkout_journal` on Unix. This integration test is not linked into either binary.

A disposable Git repository supplies the exact regular file, v2 index and symbolic HEAD bytes for two clean branch states. Synced, immutable test sidecars contain both images; the last synced intent nominates the fixed transition. The child replaces each regular file using a synced temporary and rename in its own directory, then syncs that directory. At each of three boundaries the child aborts: the parent checks the exact intermediate image, simulates a human edit and verifies that recovery refuses to change it. After restoring the known fixture bytes, a fresh process rolls forward, a repeated recovery is inert, and stock Git checks the resulting repository.

Scope: one non-executable file, trusted directories, precomputed images, one writer, no concurrent editor, no permission or metadata preservation. Equality with expected bytes is not an atomic compare-and-swap against competing filesystem writers, nor proof of operation identity (ABA). This is process-crash evidence, not power-loss evidence. No general manifest parser, rollback command, production checkout, or authorization to act on preview results.

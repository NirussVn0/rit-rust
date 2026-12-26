# Inspect a file from a reflog entry

Run `rit reflog --tui`. Select an entry with **j/k** or the arrow keys,
press **Enter** for its snapshot, select a file, then press **v** or **Enter**.
The preview reads that commit and path, not the working copy. It shows the blob
ID and byte count even when binary or terminal-unsafe content is omitted.
CRLF text is labeled and normalized for display only; long text is bounded.

**Esc** returns to the same file, then to the same reflog entry. **q** exits
from any screen. These actions do not switch branches, restore files or stage
changes. To run the interactive regression on Unix:

    cargo build --locked --bin rit
    python3 tests/reflog_file_pty.py target/debug/rit

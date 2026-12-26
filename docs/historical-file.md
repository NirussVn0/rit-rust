# Read a historical file without switching branches

Run `rit show-file <full-commit-id> <repository-relative-path>` inside the repository.
The first line is the verified blob ID and its original size. The following text
comes from that commit, never from the current index or working file. Use
`rit history` for exact commit IDs. In `rit history-tui`, open a commit's file
list and press **v** on a regular file to inspect its content.

This is a preview, not a byte-export command. Regular and executable blobs are
supported. UTF-8 text is shown up to 8192 bytes, rounded down to a code-point
boundary. CRLF is displayed as a newline. Invalid UTF-8, lone CR, other control characters except
tab/newline, and bidi formatting controls cause a metadata-only response even
if the unsafe character occurs beyond the displayed prefix. No ANSI escape
from the file is executed. Links and submodules may be listed in the browser,
but are never followed or previewed. Trees, shorthand revisions, and missing
or invalid paths fail. There is no checkout, restore, export, or overwrite.

The selected object chain is verified before the preview is returned. Existing
read limits apply (1 MiB per tree/commit, 64 MiB cumulative verified object
data, path up to 4096 bytes and 64 components). The returned preview is bounded;
verification still reads complete objects. Large tree *listings* in the TUI may
hit its inventory cap even if an exact file is independently readable by CLI.

Normal repository-open checks still apply: an unsupported active index (for
example, one containing a gitlink) prevents opening a non-bare checkout.
Historical mixed-mode trees inside an otherwise supported repository work.

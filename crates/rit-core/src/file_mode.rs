//! Effective Git mode of a regular worktree file. Only the repository-local
//! setting is in scope; don't infer executable bits from group/other access.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FileModePolicy {
    TrustOwnerBit,
    PreserveIndex,
}

impl FileModePolicy {
    pub(super) fn from_config(config: &str) -> Result<Self> {
        let mut core = false;
        let mut trust = true; // Git default if not configured.
        let mut continuation = None;
        for raw in config.lines() {
            // Continuations of unrelated values can look like a [core] section.
            // Ignore their physical lines, including quotes carried across lines.
            let previous = continuation;
            continuation = continued_quote(raw, previous.unwrap_or(false));
            let mut line = raw.trim_ascii_start();
            if previous.is_some() || line.starts_with(['#', ';']) || line.is_empty() {
                continue;
            }
            if line.starts_with('[') {
                core = line
                    .get(..6)
                    .is_some_and(|s| s.eq_ignore_ascii_case("[core]"));
                if !core {
                    continue;
                }
                // Git permits a variable directly after the section header.
                line = line[6..].trim_ascii_start();
            }
            if !core {
                continue;
            }
            let key_len = line
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
                .count();
            if !line[..key_len].eq_ignore_ascii_case("filemode") {
                continue;
            }
            if continuation.is_some() {
                return Err(invalid("continued core.fileMode values unsupported"));
            }
            let rhs = line[key_len..].trim_ascii_start();
            if rhs.is_empty() {
                trust = true; // implicit boolean, distinct from an empty value after '='
                continue;
            }
            let raw_value = rhs
                .strip_prefix('=')
                .ok_or_else(|| invalid("unsupported core.fileMode assignment"))?;
            let value = raw_value
                .split(['#', ';'])
                .next()
                .unwrap_or("")
                .trim_ascii();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            trust = match value.to_ascii_lowercase().as_str() {
                "true" | "yes" | "on" | "1" => true,
                "false" | "no" | "off" | "0" | "" => false,
                _ => return Err(invalid("unsupported core.fileMode boolean")),
            };
        }
        Ok(if trust {
            Self::TrustOwnerBit
        } else {
            Self::PreserveIndex
        })
    }

    pub(super) fn regular(self, metadata: &fs::Metadata, index_mode: Option<u32>) -> u32 {
        if self == Self::PreserveIndex {
            return index_mode.unwrap_or(0o100644);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o100 != 0 {
                return 0o100755;
            }
        }
        #[cfg(not(unix))]
        let _ = metadata;
        0o100644
    }
}

// Git joins a final unescaped backslash and newline, except inside a comment.
// Return quote state for the next physical line when it is part of this value.
fn continued_quote(line: &str, mut quoted: bool) -> Option<bool> {
    if !line.ends_with('\\') {
        return None;
    }
    let mut escaped = false;
    for b in line.bytes() {
        if escaped {
            escaped = false;
        } else {
            match b {
                b'#' | b';' if !quoted => return None,
                b'"' => quoted = !quoted,
                b'\\' => escaped = true,
                _ => {}
            }
        }
    }
    escaped.then_some(quoted)
}

//! Parse-only receive-pack pilot. This does not grant access, validate a pack,
//! authorize a ref update or enable HTTP writes. The caller supplies a trusted
//! full branch ref (never derived from this request).
#[derive(Debug, PartialEq, Eq)]
pub struct Proposal<'a> {
    pub expected: &'a str,
    pub proposed: &'a str,
    pub pack: &'a [u8],
}

/// Restricted v0: one existing branch, report-status, full SHA-1 PACK v2.
/// Pack contents and ancestry must be validated separately before any write.
pub fn parse<'a>(body: &'a [u8], permitted_ref: &str) -> Option<Proposal<'a>> {
    if body.len() > (8 << 20) + 1028 || !permitted_ref.starts_with("refs/heads/") {
        return None;
    }
    let prefix = body.get(..4)?;
    if !prefix.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let end = usize::from_str_radix(std::str::from_utf8(prefix).ok()?, 16).ok()?;
    if !(5..=1024).contains(&end) {
        return None;
    }
    let cmd = std::str::from_utf8(body.get(4..end)?).ok()?;
    let (update, caps) = cmd.strip_suffix('\n').unwrap_or(cmd).split_once('\0')?;
    if caps.trim_start_matches(' ') != "report-status" {
        return None;
    }
    let mut fields = update.split(' ');
    let expected = fields.next()?;
    let proposed = fields.next()?;
    if fields.next()? != permitted_ref || fields.next().is_some() || expected == proposed {
        return None;
    }
    for oid in [expected, proposed] {
        if oid.len() != 40
            || !oid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || oid.bytes().all(|b| b == b'0')
        {
            return None;
        }
    }
    let pack = body.get(end..)?.strip_prefix(b"0000")?;
    if !(32..=8 << 20).contains(&pack.len()) || !pack.starts_with(b"PACK\0\0\0\x02") {
        return None;
    }
    Some(Proposal {
        expected,
        proposed,
        pack,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(old: &str, new: &str, name: &str, caps: &str, flush: &[u8]) -> Vec<u8> {
        let cmd = format!("{old} {new} {name}\0 {caps}");
        let mut wire = format!("{:04x}{cmd}", cmd.len() + 4).into_bytes();
        wire.extend(flush);
        wire.extend(b"PACK\0\0\0\x02");
        wire.extend([0; 24]);
        wire
    }
    #[test]
    fn exact_single_update_only() {
        let (a, b, z) = ("1".repeat(40), "2".repeat(40), "0".repeat(40));
        let branch = "refs/heads/main";
        let wire = request(&a, &b, branch, "report-status", b"0000");
        let cmd = parse(&wire, branch).unwrap();
        assert_eq!(
            (cmd.expected, cmd.proposed, cmd.pack.len()),
            (a.as_str(), b.as_str(), 32)
        );
        assert!(parse(&wire, "refs/heads/other").is_none());
        for bad in [
            request(&z, &b, branch, "report-status", b"0000"),
            request(&a, &z, branch, "report-status", b"0000"),
            request(&a, &a, branch, "report-status", b"0000"),
            request(&a, &b, branch, "report-status push-options", b"0000"),
            request(&a, &b, branch, "report-status", b"0040"),
        ] {
            assert!(parse(&bad, branch).is_none());
        }
        for i in 0..wire.len() {
            assert!(parse(&wire[..i], branch).is_none());
        }
    }
}

//! Narrow authenticated loopback clone client. No proxies, redirects or external hosts.
//! Implements only the native server's one-branch, non-delta upload-pack subset.
use anyhow::{bail, ensure, Context, Result};
use bytes::Bytes;
use flate2::{Decompress, FlushDecompress, Status};
use http_body_util::{BodyExt, Full};
use hyper::{client::conn::http1, header, Method, Request};
use hyper_util::rt::TokioIo;
use rit_core::Repository;
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
    path::Path,
    time::Duration,
};

const MAX_PACK: usize = 8 * 1024 * 1024;
const MAX_OBJECT: usize = MAX_PACK;
const MAX_EXPANDED: usize = MAX_PACK;
const MAX_COUNT: usize = 10_000;
const TIMEOUT: Duration = Duration::from_secs(30);

fn parse_url(url: &str) -> Result<(u16, &str)> {
    let tail = url
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| url.strip_prefix("https://127.0.0.1:"))
        .context("only literal loopback HTTP(S) with explicit port is supported")?;
    let (port, repo) = tail.split_once('/').context("missing repository path")?;
    ensure!(
        !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()),
        "invalid port"
    );
    let port = port.parse::<u16>()?;
    ensure!(port != 0, "invalid port");
    let name = repo
        .strip_suffix(".git")
        .context("repository path must end in .git")?;
    if let Some(id) = name.strip_prefix("registered/") {
        ensure!(
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
            "invalid registered repository id"
        );
        let number = id.parse::<i64>()?;
        ensure!(
            number > 0 && number.to_string() == id,
            "noncanonical registered repository id"
        );
        return Ok((port, repo));
    }
    ensure!(
        !name.is_empty()
            && name.len() <= 100
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid repository name"
    );
    Ok((port, repo))
}

/// Validate the literal-loopback URL before choosing the token source.
pub fn is_registered_loopback_url(url: &str) -> Result<bool> {
    Ok(parse_url(url)?.1.starts_with("registered/"))
}

async fn exchange(
    endpoint: (u16, Option<&tokio_rustls::TlsConnector>),
    path: &str,
    token: &str,
    method: Method,
    body: Vec<u8>,
    content_type: &str,
    limit: usize,
) -> Result<Vec<u8>> {
    let (port, tls) = endpoint;
    let stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    trait Transport: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
    impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Transport for T {}
    let stream: Box<dyn Transport> = match tls {
        Some(tls) => {
            let peer =
                tokio_rustls::rustls::pki_types::ServerName::IpAddress(Ipv4Addr::LOCALHOST.into());
            Box::new(
                tls.connect(peer, stream)
                    .await
                    .context("TLS peer verification/handshake failed")?,
            )
        }
        None => Box::new(stream),
    };
    let (mut sender, conn) = http1::Builder::new()
        .max_headers(32)
        .max_buf_size(16 * 1024)
        .handshake(TokioIo::new(stream))
        .await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| anyhow::anyhow!("invalid authorization token"))?;
    auth.set_sensitive(true);
    let mut request = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(header::HOST, format!("127.0.0.1:{port}"))
        .header(header::AUTHORIZATION, auth)
        .header(header::ACCEPT, content_type);
    if method == Method::POST {
        request = request.header(
            header::CONTENT_TYPE,
            "application/x-git-upload-pack-request",
        );
    }
    let response = sender
        .send_request(request.body(Full::new(Bytes::from(body)))?)
        .await?;
    ensure!(
        response.status() == hyper::StatusCode::OK,
        "unexpected HTTP status {}",
        response.status()
    );
    ensure!(
        response
            .headers()
            .get_all(header::CONTENT_TYPE)
            .iter()
            .count()
            == 1,
        "duplicate or missing Git content type"
    );
    ensure!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            == Some(content_type),
        "unexpected Git content type"
    );
    ensure!(
        !response.headers().contains_key(header::CONTENT_ENCODING)
            && !response.headers().contains_key(header::TRANSFER_ENCODING),
        "unexpected content or transfer encoding"
    );
    let mut lengths = response.headers().get_all(header::CONTENT_LENGTH).iter();
    let length = lengths
        .next()
        .context("missing Content-Length")?
        .to_str()?
        .parse::<usize>()?;
    ensure!(
        lengths.next().is_none() && length <= limit,
        "invalid Content-Length"
    );
    let mut incoming = response.into_body();
    let mut data = Vec::new();
    while let Some(frame) = incoming.frame().await {
        let frame = frame?;
        let chunk = frame
            .into_data()
            .map_err(|_| anyhow::anyhow!("unexpected HTTP trailers"))?;
        ensure!(chunk.len() <= limit - data.len(), "response exceeds limit");
        data.extend_from_slice(&chunk);
    }
    ensure!(data.len() == length, "truncated response");
    Ok(data)
}

fn next_pkt<'a>(data: &mut &'a [u8]) -> Result<Option<&'a [u8]>> {
    ensure!(data.len() >= 4, "truncated pkt-line length");
    ensure!(
        data[..4].iter().all(u8::is_ascii_hexdigit),
        "invalid pkt-line prefix"
    );
    let len = u16::from_str_radix(std::str::from_utf8(&data[..4])?, 16)? as usize;
    if len == 0 {
        *data = &data[4..];
        return Ok(None);
    }
    ensure!(
        (4..=65520).contains(&len) && len <= data.len(),
        "invalid pkt-line length"
    );
    let payload = &data[4..len];
    *data = &data[len..];
    Ok(Some(payload))
}

fn check_oid(oid: &str) -> Result<()> {
    ensure!(
        oid.len() == 40
            && oid
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            && oid.bytes().any(|b| b != b'0'),
        "invalid advertised oid"
    );
    Ok(())
}

fn discovery(mut data: &[u8]) -> Result<(String, String)> {
    ensure!(
        next_pkt(&mut data)? == Some(b"# service=git-upload-pack\n"),
        "missing upload-pack advertisement"
    );
    ensure!(
        next_pkt(&mut data)?.is_none(),
        "missing advertisement flush"
    );
    let head = next_pkt(&mut data)?.context("empty or unborn HEAD is unsupported")?;
    let head = std::str::from_utf8(head)?
        .strip_suffix('\n')
        .context("missing ref newline")?;
    let (head, caps) = head.split_once('\0').context("missing HEAD capabilities")?;
    let (oid, name) = head.split_once(' ').context("invalid HEAD line")?;
    check_oid(oid)?;
    ensure!(name == "HEAD", "expected HEAD");
    let mut symrefs = caps
        .split(' ')
        .filter_map(|c| c.strip_prefix("symref=HEAD:"));
    let branch = symrefs.next().context("missing HEAD symref")?;
    ensure!(
        symrefs.next().is_none() && branch.starts_with("refs/heads/"),
        "invalid HEAD symref"
    );
    let branch_line = next_pkt(&mut data)?.context("missing branch ref")?;
    let expected = format!("{oid} {branch}\n");
    ensure!(
        branch_line == expected.as_bytes(),
        "branch and HEAD disagree"
    );
    ensure!(
        next_pkt(&mut data)?.is_none() && data.is_empty(),
        "extra advertised refs"
    );
    Ok((branch.to_owned(), oid.to_owned()))
}

fn pkt(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend_from_slice(format!("{:04x}", payload.len() + 4).as_bytes());
    out.extend_from_slice(payload);
}

fn delta_size(bytes: &mut &[u8]) -> Result<usize> {
    let mut result = 0usize;
    for shift in (0..28).step_by(7) {
        let (&b, tail) = bytes.split_first().context("truncated delta size")?;
        *bytes = tail;
        result |= ((b & 127) as usize) << shift;
        if b & 128 == 0 {
            ensure!(result <= MAX_OBJECT, "delta object exceeds size budget");
            return Ok(result);
        }
    }
    bail!("delta size varint exceeds limit")
}
fn validate_delta(mut bytes: &[u8], base_size: usize) -> Result<usize> {
    ensure!(
        delta_size(&mut bytes)? == base_size,
        "delta base size mismatch"
    );
    let result = delta_size(&mut bytes)?;
    let mut produced = 0usize;
    while let Some((&cmd, tail)) = bytes.split_first() {
        bytes = tail;
        let n = if cmd & 128 != 0 {
            let mut pos = 0usize;
            let mut len = 0usize;
            for bit in 0..7 {
                if cmd & (1 << bit) != 0 {
                    let (&b, tail) = bytes.split_first().context("truncated delta copy")?;
                    bytes = tail;
                    if bit < 4 {
                        pos |= (b as usize) << (bit * 8);
                    } else {
                        len |= (b as usize) << ((bit - 4) * 8);
                    }
                }
            }
            if len == 0 {
                len = 65536;
            }
            ensure!(
                pos.checked_add(len).is_some_and(|end| end <= base_size),
                "delta copy outside base"
            );
            len
        } else {
            let n = cmd as usize;
            ensure!(n > 0 && n <= bytes.len(), "invalid delta insert");
            bytes = &bytes[n..];
            n
        };
        produced = produced
            .checked_add(n)
            .filter(|v| *v <= result)
            .context("delta result exceeds budget")?;
    }
    ensure!(produced == result, "delta result size mismatch");
    Ok(result)
}

fn unpack(repo: &Repository, pack: &[u8], tip: &str) -> Result<()> {
    unpack_stage(repo, pack, tip, &BTreeSet::new())
}

// Caller owns the disposable stage. Runtime clones always pass an empty basis.
fn unpack_stage(repo: &Repository, pack: &[u8], tip: &str, basis: &BTreeSet<String>) -> Result<()> {
    ensure!(
        pack.len() >= 32 && pack.len() <= MAX_PACK && &pack[..4] == b"PACK",
        "invalid pack"
    );
    ensure!(pack[4..8] == [0, 0, 0, 2], "only PACK v2 supported");
    let count = u32::from_be_bytes(pack[8..12].try_into()?) as usize;
    ensure!((1..=MAX_COUNT).contains(&count), "invalid pack count");
    let end = pack.len() - 20;
    ensure!(
        Sha1::digest(&pack[..end])[..] == pack[end..],
        "pack checksum mismatch"
    );
    let mut offset = 12;
    let mut total = 0usize;
    let mut seen = BTreeSet::new();
    let mut entries = BTreeMap::new();
    let mut expanded = 0usize;
    let mut delta = false;
    let mut loose = Vec::new();
    for _ in 0..count {
        let start = offset;
        ensure!(offset < end, "missing object header");
        let first = pack[offset];
        offset += 1;
        let kind = match (first >> 4) & 7 {
            1 => "commit",
            2 => "tree",
            3 => "blob",
            6 => "ofs-delta",
            _ => bail!("unsupported pack object type or REF delta"),
        };
        let mut size = (first & 15) as usize;
        let mut shift = 4;
        let mut b = first;
        while b & 128 != 0 {
            ensure!(offset < end && shift < 32, "invalid object header size");
            b = pack[offset];
            offset += 1;
            size |= ((b & 127) as usize)
                .checked_shl(shift)
                .context("object size overflow")?;
            shift += 7;
            ensure!(size <= MAX_OBJECT, "object exceeds size limit");
        }
        ensure!(
            size <= MAX_OBJECT && size <= MAX_EXPANDED - total,
            "expanded pack exceeds size limit"
        );
        total += size;
        let base = if kind == "ofs-delta" {
            delta = true;
            let mut value = 0usize;
            let mut more = false;
            let mut n = 0;
            loop {
                let b = *pack
                    .get(offset)
                    .filter(|_| offset < end)
                    .context("truncated OFS delta base")?;
                offset += 1;
                n += 1;
                ensure!(n <= 5, "OFS offset too long");
                value = value
                    .checked_add(usize::from(more))
                    .and_then(|v| v.checked_mul(128))
                    .and_then(|v| v.checked_add((b & 127) as usize))
                    .context("OFS offset overflow")?;
                more = b & 128 != 0;
                if !more {
                    break;
                }
            }
            ensure!(value > 0, "zero OFS distance");
            Some(
                *entries
                    .get(&start.checked_sub(value).context("invalid OFS distance")?)
                    .context("OFS base is not an earlier object")?,
            )
        } else {
            None
        };
        let mut decoded = vec![0; size + 1];
        let mut decompressor = Decompress::new(true);
        let status =
            decompressor.decompress(&pack[offset..end], &mut decoded, FlushDecompress::Finish)?;
        ensure!(
            status == Status::StreamEnd
                && decompressor.total_out() == size as u64
                && decompressor.total_in() > 0,
            "invalid object zlib stream or size"
        );
        offset += decompressor.total_in() as usize;
        decoded.truncate(size);
        let (result_size, depth) = if let Some((base_size, depth)) = base {
            ensure!(depth < 16, "delta chain too deep");
            (validate_delta(&decoded, base_size)?, depth + 1)
        } else {
            loose.push((kind, decoded));
            (size, 0)
        };
        expanded = expanded
            .checked_add(result_size)
            .filter(|v| *v <= MAX_EXPANDED)
            .context("expanded delta pack exceeds limit")?;
        entries.insert(start, (result_size, depth));
    }
    ensure!(offset == end, "extra pack bytes");
    if delta {
        // We already validated every compressed entry, bounded aggregate decoded
        // sizes, and validated delta chains and instruction lengths. The temporary
        // pack is confined to the fresh destination stage. No external bases.
        let dir = repo.git_dir.join("objects/pack");
        let outcome = gix_pack::Bundle::write_to_directory(
            &mut std::io::Cursor::new(pack),
            Some(&dir),
            &mut gix_utils::progress::Discard,
            &std::sync::atomic::AtomicBool::new(false),
            None::<gix_object::find::Never>,
            gix_hash::Kind::Sha1,
            gix_pack::bundle::write::Options {
                thread_limit: Some(1),
                alloc_limit_bytes: Some(MAX_OBJECT),
                ..Default::default()
            },
        )?;
        ensure!(
            outcome.index.num_objects as usize == count,
            "index count mismatch"
        );
        let idx = std::fs::read(outcome.index_path.context("missing pack index")?)?;
        ensure!(
            idx.len() == 1032 + count * 28 + 40,
            "invalid pack index length"
        );
        seen = idx[1032..1032 + 20 * count]
            .as_chunks::<20>()
            .0
            .iter()
            .map(|id| id.iter().map(|x| format!("{x:02x}")).collect())
            .collect();
        ensure!(seen.len() == count, "duplicate pack object");
        // Fresh Repository instance sees the new pack. Remove temporary keep mark
        // only in this private stage; no concurrent GC is supported here.
        if let Some(path) = outcome.keep_path {
            std::fs::remove_file(path)?;
        }
    } else {
        for (kind, decoded) in loose {
            let id = repo.insert(kind, &decoded)?;
            ensure!(seen.insert(id), "duplicate pack object");
        }
    }
    let reachable: BTreeSet<_> = Repository::open(repo.work_dir.as_ref().unwrap_or(&repo.git_dir))?
        .reachable_bounded(tip, MAX_COUNT, MAX_EXPANDED)?
        .into_iter()
        .collect();
    ensure!(
        seen.is_subset(&reachable) && reachable.difference(&seen).all(|id| basis.contains(id)),
        "pack object set differs from advertised branch closure"
    );
    Ok(())
}

/// Clone the native loopback server's authenticated single HEAD branch to a fresh
/// working directory using plaintext HTTP only. Never downgrades an HTTPS URL.
pub fn clone_http_loopback(url: &str, dst: &Path, token: &str) -> Result<()> {
    ensure!(
        url.starts_with("http://"),
        "HTTP clone requires an http:// URL"
    );
    clone_transport(url, dst, token, None)
}

/// Clone over TLS with the supplied CA only. No system roots or plaintext fallback.
pub fn clone_https_loopback(url: &str, dst: &Path, token: &str, ca_path: &Path) -> Result<()> {
    use tokio_rustls::rustls::{
        pki_types::{pem::PemObject, CertificateDer},
        ClientConfig, RootCertStore,
    };
    ensure!(
        url.starts_with("https://"),
        "HTTPS clone requires an https:// URL"
    );
    parse_url(url)?;
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(ca_path)? {
        roots.add(cert?)?;
    }
    ensure!(!roots.is_empty(), "no CA certificates in supplied PEM");
    let config = ClientConfig::builder_with_provider(std::sync::Arc::new(
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    clone_transport(
        url,
        dst,
        token,
        Some(tokio_rustls::TlsConnector::from(std::sync::Arc::new(
            config,
        ))),
    )
}

/// Download a complete registered snapshot into a private temporary checkout, then
/// publish only its tracking ref via the same fast-forward gate as local fetch.
/// This intentionally is not an incremental fetch.
pub fn fetch_https_loopback(
    url: &str,
    destination: &Path,
    alias: &str,
    token: &str,
    ca_path: &Path,
) -> Result<super::transport::FetchResult> {
    ensure!(
        is_registered_loopback_url(url)?,
        "registered repository required"
    );
    let quarantine = tempfile::tempdir()?;
    let snapshot = quarantine.path().join("snapshot");
    clone_https_loopback(url, &snapshot, token, ca_path)?;
    super::transport::fetch_local(&snapshot, destination, alias)
}

fn clone_transport(
    url: &str,
    dst: &Path,
    token: &str,
    tls: Option<tokio_rustls::TlsConnector>,
) -> Result<()> {
    let (port, path) = parse_url(url)?;
    ensure!(
        (32..=128).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic()),
        "token must contain 32–128 visible ASCII bytes"
    );
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    super::real_directory(parent)?;
    super::transport::new_destination(dst, |stage| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (branch, oid, pack) = runtime.block_on(async {
            tokio::time::timeout(TIMEOUT, async {
                let info = exchange(
                    (port, tls.as_ref()),
                    &format!("/{path}/info/refs?service=git-upload-pack"),
                    token,
                    Method::GET,
                    vec![],
                    "application/x-git-upload-pack-advertisement",
                    64 * 1024,
                )
                .await?;
                let (branch, oid) = discovery(&info)?;
                let mut request = Vec::new();
                let mut advertised = info.as_slice();
                next_pkt(&mut advertised)?;
                next_pkt(&mut advertised)?;
                let head = next_pkt(&mut advertised)?.context("missing HEAD")?;
                let has_ofs =
                    std::str::from_utf8(head)?
                        .split_once('\0')
                        .is_some_and(|(_, caps)| {
                            caps.split_ascii_whitespace().any(|cap| cap == "ofs-delta")
                        });
                let want = if has_ofs {
                    format!("want {oid} ofs-delta\n")
                } else {
                    format!("want {oid}\n")
                };
                pkt(&mut request, want.as_bytes());
                request.extend_from_slice(b"0000");
                pkt(&mut request, b"done\n");
                let response = exchange(
                    (port, tls.as_ref()),
                    &format!("/{path}/git-upload-pack"),
                    token,
                    Method::POST,
                    request,
                    "application/x-git-upload-pack-result",
                    MAX_PACK + 8,
                )
                .await?;
                let mut pack = response.as_slice();
                ensure!(
                    next_pkt(&mut pack)? == Some(b"NAK\n"),
                    "expected upload-pack NAK"
                );
                Ok::<_, anyhow::Error>((branch, oid, pack.to_vec()))
            })
            .await
            .context("loopback clone timed out")?
        })?;
        let repo = Repository::init_with_branch(stage, false, &branch)?;
        unpack(&repo, &pack, &oid)?;
        let repo = Repository::open(stage)?;
        repo.cas_ref(&branch, None, &oid)?;
        repo.checkout_head()?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;

    #[test]
    fn strict_loopback_urls_and_discovery() {
        assert_eq!(
            parse_url("http://127.0.0.1:9999/foo.git").unwrap(),
            (9999, "foo.git")
        );
        assert!(is_registered_loopback_url("https://127.0.0.1:9999/registered/42.git").unwrap());
        for u in [
            "https://localhost:9999/foo.git",
            "https://192.0.2.1:9999/foo.git",
            "http://localhost:9999/foo.git",
            "http://127.0.0.1:0/foo.git",
            "http://127.0.0.1:9999/a/b.git",
            "http://127.0.0.1:9999/a%2fb.git",
            "http://127.0.0.1:9999@evil/a.git",
            "http://127.0.0.1:9999/foo.git?x",
            "http://127.0.0.1:9999/-foo.git",
            "http://127.0.0.1:9999/registered/0.git",
            "http://127.0.0.1:9999/registered/01.git",
            "http://127.0.0.1:9999/registered/12/3.git",
            "http://127.0.0.1:9999/registered/9223372036854775808.git",
        ] {
            assert!(parse_url(u).is_err(), "{u}");
        }
        assert!(is_registered_loopback_url("http://127.0.0.1:9999/registered/42.git").unwrap());
        assert!(!is_registered_loopback_url("http://127.0.0.1:9999/foo.git").unwrap());
        let oid = "a".repeat(40);
        let mut d = Vec::new();
        pkt(&mut d, b"# service=git-upload-pack\n");
        d.extend(b"0000");
        pkt(
            &mut d,
            format!("{oid} HEAD\0symref=HEAD:refs/heads/main\n").as_bytes(),
        );
        pkt(&mut d, format!("{oid} refs/heads/main\n").as_bytes());
        d.extend(b"0000");
        assert_eq!(discovery(&d).unwrap(), ("refs/heads/main".to_owned(), oid));
        d.push(b'x');
        assert!(discovery(&d).is_err());
        assert!(next_pkt(&mut &b"+008NAK\n"[..]).is_err());
    }

    fn fixture_pack(repo: &Repository, tip: &str, extra: bool) -> Vec<u8> {
        let mut ids = repo.reachable(tip).unwrap();
        if extra {
            ids.push(repo.insert("blob", b"unreachable").unwrap());
        }
        fixture_ids(repo, ids)
    }
    fn fixture_ids(repo: &Repository, ids: Vec<String>) -> Vec<u8> {
        let mut pack = b"PACK".to_vec();
        pack.extend(2_u32.to_be_bytes());
        pack.extend((ids.len() as u32).to_be_bytes());
        for id in ids {
            let object = repo.read_verified(&id).unwrap();
            let kind = match object.kind.as_str() {
                "commit" => 1,
                "tree" => 2,
                "blob" => 3,
                _ => panic!("unexpected kind"),
            };
            let mut size = object.data.len();
            let mut byte = (kind << 4) | (size as u8 & 15);
            size >>= 4;
            while size != 0 {
                pack.push(byte | 128);
                byte = size as u8 & 127;
                size >>= 7;
            }
            pack.push(byte);
            let mut enc = ZlibEncoder::new(&mut pack, Compression::fast());
            enc.write_all(&object.data).unwrap();
            enc.finish().unwrap();
        }
        pack.extend(Sha1::digest(&pack));
        pack
    }
    fn delta_fixture(base: &Path) -> (Repository, String, String) {
        let src = Repository::init(base.join("source"), false).unwrap();
        let root = src.work_dir.as_ref().unwrap();
        let mut final_data = String::new();
        let mut tip = String::new();
        for rev in 0..6 {
            final_data = (0..10000)
                .map(|i| {
                    if i == rev {
                        format!("changed-{rev}\n")
                    } else {
                        format!("common_data_{i:05} line\n")
                    }
                })
                .collect();
            std::fs::write(root.join("data"), &final_data).unwrap();
            src.add(Path::new("data")).unwrap();
            tip = src
                .commit("fixture", "Test", "test@example.invalid")
                .unwrap();
        }
        (src, tip, final_data)
    }
    #[test]
    fn stock_ofs_delta_full_pack_roundtrip_and_limits() {
        use std::process::{Command, Stdio};
        let d = tempfile::tempdir().unwrap();
        let (src, tip, final_data) = delta_fixture(d.path());
        let root = src.work_dir.as_ref().unwrap();
        let git = || {
            let mut command = Command::new("git");
            command
                .current_dir(root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_CONFIG_PARAMETERS");
            command
        };
        let mut c = git()
            .args(["pack-objects", "--revs", "--delta-base-offset", "--stdout"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(c.stdin.take().unwrap(), "{tip}").unwrap();
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success());
        let pack = out.stdout;
        let path = d.path().join("target");
        super::super::transport::new_destination(&path, |stage| {
            let repo = Repository::init_with_branch(stage, false, "refs/heads/main")?;
            unpack(&repo, &pack, &tip)?;
            let repo = Repository::open(stage)?;
            repo.cas_ref("refs/heads/main", None, &tip)?;
            repo.checkout_head()?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            std::fs::read(path.join("data")).unwrap(),
            final_data.as_bytes()
        );
        let idx = std::fs::read_dir(path.join(".git/objects/pack"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|x| x == "idx"))
            .expect("stock fixture must contain OFS deltas and use pack index");
        let verify = git().args(["verify-pack", "-v"]).arg(idx).output().unwrap();
        assert!(verify.status.success());
        assert!(String::from_utf8(verify.stdout)
            .unwrap()
            .contains("chain length ="));
        let fsck = git()
            .current_dir(&path)
            .args(["fsck", "--strict"])
            .output()
            .unwrap();
        assert!(fsck.status.success(), "{:?}", fsck.stderr);
        let mut corrupt = pack.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        let mut trailing = pack[..pack.len() - 20].to_vec();
        trailing.push(1);
        trailing.extend(Sha1::digest(&trailing));
        let mut count = pack[..pack.len() - 20].to_vec();
        count[8..12].copy_from_slice(&((MAX_COUNT + 1) as u32).to_be_bytes());
        count.extend(Sha1::digest(&count));
        for bad in [corrupt, trailing, count] {
            let target = d.path().join("bad");
            assert!(super::super::transport::new_destination(&target, |stage| {
                let r = Repository::init_with_branch(stage, false, "refs/heads/main")?;
                unpack(&r, &bad, &tip)
            })
            .is_err());
            assert!(!target.exists());
        }
        assert!(validate_delta(&[1, 1, 0], 1).is_err());
        assert!(validate_delta(&[1, 1, 0x91, 1, 1], 1).is_err());
        assert!(validate_delta(&[1, 1, 0x90, 1], 1).is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stock_smart_https_clone_ofs_delta() {
        use hyper::{
            body::Incoming, server::conn::http1 as server_http, service::service_fn, Response,
        };
        use std::{
            convert::Infallible,
            process::{Command, Stdio},
            sync::Arc,
        };
        use tokio_rustls::{
            rustls::{
                pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
                ServerConfig,
            },
            TlsAcceptor,
        };
        let d = tempfile::tempdir().unwrap();
        let (src, tip, final_data) = delta_fixture(d.path());
        let root = src.work_dir.clone().unwrap();
        std::fs::write(d.path().join("leaf.ext"),"basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1\n").unwrap();
        for args in [
            vec![
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-days",
                "2",
                "-subj",
                "/CN=RIT-test",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "keyUsage=critical,keyCertSign",
                "-out",
                "ca.pem",
                "-keyout",
                "ca.key",
            ],
            vec![
                "req",
                "-new",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-subj",
                "/CN=fixture",
                "-keyout",
                "leaf.key",
                "-out",
                "leaf.csr",
            ],
            vec![
                "x509",
                "-req",
                "-in",
                "leaf.csr",
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-extfile",
                "leaf.ext",
                "-days",
                "2",
                "-out",
                "leaf.pem",
            ],
        ] {
            assert!(Command::new("openssl")
                .current_dir(d.path())
                .args(args)
                .output()
                .unwrap()
                .status
                .success());
        }
        let certs = CertificateDer::pem_file_iter(d.path().join("leaf.pem"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let key = PrivateKeyDer::from_pem_file(d.path().join("leaf.key")).unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(
            ServerConfig::builder_with_provider(Arc::new(
                tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap(),
        ));
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        const TOKEN: &str = "synthetic-delta-fixture-token-123456789";
        let server = tokio::spawn(async move {
            for i in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let stream = acceptor.accept(stream).await.unwrap();
                let root = root.clone();
                server_http::Builder::new()
                    .keep_alive(false)
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |req: Request<Incoming>| {
                            let root = root.clone();
                            async move {
                                assert_eq!(
                                    req.headers()[header::AUTHORIZATION],
                                    format!("Bearer {TOKEN}")
                                );
                                let get = i == 0;
                                let (method, uri) = if get {
                                    (Method::GET, "/sample.git/info/refs?service=git-upload-pack")
                                } else {
                                    (Method::POST, "/sample.git/git-upload-pack")
                                };
                                assert_eq!(req.method(), method);
                                assert_eq!(req.uri().to_string(), uri);
                                let input = req.into_body().collect().await.unwrap().to_bytes();
                                let output = tokio::task::spawn_blocking(move || {
                                    let mut cmd = Command::new("git");
                                    cmd.current_dir(root)
                                        .args(["upload-pack", "--stateless-rpc"])
                                        .env("GIT_CONFIG_GLOBAL", "/dev/null")
                                        .env("GIT_CONFIG_NOSYSTEM", "1")
                                        .env_remove("GIT_CONFIG_COUNT")
                                        .env_remove("GIT_CONFIG_PARAMETERS")
                                        .env_remove("GIT_PROTOCOL");
                                    if get {
                                        cmd.arg("--advertise-refs");
                                    } else {
                                        assert!(String::from_utf8_lossy(&input)
                                            .contains(" ofs-delta\n"));
                                    }
                                    let mut child = cmd
                                        .arg(".")
                                        .stdin(Stdio::piped())
                                        .stdout(Stdio::piped())
                                        .spawn()
                                        .unwrap();
                                    child.stdin.take().unwrap().write_all(&input).unwrap();
                                    let output = child.wait_with_output().unwrap();
                                    assert!(output.status.success());
                                    let mut body = Vec::new();
                                    if get {
                                        pkt(&mut body, b"# service=git-upload-pack\n");
                                        body.extend(b"0000");
                                    }
                                    body.extend(output.stdout);
                                    body
                                })
                                .await
                                .unwrap();
                                let media = if get {
                                    "application/x-git-upload-pack-advertisement"
                                } else {
                                    "application/x-git-upload-pack-result"
                                };
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .header(header::CONTENT_TYPE, media)
                                        .body(Full::new(Bytes::from(output)))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await
                    .unwrap();
            }
        });
        let path = d.path().join("clone");
        let dst = path.clone();
        let ca = d.path().join("ca.pem");
        let result = tokio::task::spawn_blocking(move || {
            clone_https_loopback(
                &format!("https://127.0.0.1:{port}/sample.git"),
                &dst,
                TOKEN,
                &ca,
            )
        })
        .await
        .unwrap();
        result.unwrap();
        server.await.unwrap();
        let r = Repository::open(&path).unwrap();
        assert_eq!(r.head_tip().unwrap(), Some(tip));
        assert_eq!(
            std::fs::read(path.join("data")).unwrap(),
            final_data.as_bytes()
        );
        assert!(std::fs::read_dir(path.join(".git/objects/pack"))
            .unwrap()
            .any(|e| e.unwrap().path().extension().is_some_and(|x| x == "idx")));
    }

    #[test]
    fn incremental_receive_private_stage_requires_exact_basis() {
        let tmp = tempfile::tempdir().unwrap();
        let source = Repository::init(tmp.path().join("src"), false).unwrap();
        let file = source.work_dir.as_ref().unwrap().join("a");
        let commit = |bytes: &[u8]| {
            std::fs::write(&file, bytes).unwrap();
            source.add(Path::new("a")).unwrap();
            source
                .commit("test", "Test", "test@example.invalid")
                .unwrap()
        };
        let old = commit(b"old");
        let new = commit(b"new");
        let basis: BTreeSet<_> = source
            .reachable_bounded(&old, MAX_COUNT, MAX_EXPANDED)
            .unwrap()
            .into_iter()
            .collect();
        let ids: Vec<_> = source
            .reachable(&new)
            .unwrap()
            .into_iter()
            .filter(|id| !basis.contains(id))
            .collect();
        use std::process::{Command, Stdio};
        let mut child = Command::new("git")
            .current_dir(source.work_dir.as_ref().unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["pack-objects", "--stdout", "--revs", "--delta-base-offset"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{new}\n^{old}").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let pack = output.stdout;
        assert_eq!(
            u32::from_be_bytes(pack[8..12].try_into().unwrap()) as usize,
            ids.len()
        );
        let stage = Repository::init(tmp.path().join("isolated"), true).unwrap();
        let missing = Repository::init(tmp.path().join("missing"), true).unwrap();
        assert!(unpack_stage(&missing, &pack, &new, &basis).is_err());
        assert!(!missing.git_dir.join("refs/heads/main").exists());
        for id in &basis {
            let obj = source.read_verified(id).unwrap();
            assert_eq!(stage.insert(&obj.kind, &obj.data).unwrap(), *id);
        }
        unpack_stage(&stage, &pack, &new, &basis).unwrap();
        assert!(unpack(&stage, &pack, &new).is_err());
        let mut with_extra = ids;
        with_extra.push(source.insert("blob", b"stray").unwrap());
        assert!(unpack_stage(&stage, &fixture_ids(&source, with_extra), &new, &basis).is_err());
        assert!(!stage.git_dir.join("refs/heads/main").exists());
    }
    #[test]
    fn native_pack_rejects_extra_and_corrupt_data() {
        let d = tempfile::tempdir().unwrap();
        let source = Repository::init(d.path().join("source"), false).unwrap();
        let file = source.work_dir.as_ref().unwrap().join("data");
        std::fs::write(file, b"binary\0data").unwrap();
        source.add(Path::new("data")).unwrap();
        let tip = source
            .commit("fixture", "Test", "test@example.invalid")
            .unwrap();
        let clean = fixture_pack(&source, &tip, false);
        let target = Repository::init(d.path().join("target"), true).unwrap();
        unpack(&target, &clean, &tip).unwrap();
        assert!(unpack(&target, &fixture_pack(&source, &tip, true), &tip).is_err());
        let mut corrupt = clean;
        corrupt[14] ^= 1;
        assert!(unpack(&target, &corrupt, &tip).is_err());
        assert!(unpack(&target, &corrupt[..16], &tip).is_err());
    }
}

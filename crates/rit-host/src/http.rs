//! Loopback-only smart HTTP v0 snapshot for one repository.
//! Legacy shared-token and registered-repository live policy modes are distinct.
//! No receive-pack, fetch/negotiation, TLS, external binds or live Git content reads.
use crate::Host;
use anyhow::{bail, ensure, Context, Result};
use bytes::Bytes;
use flate2::{write::ZlibEncoder, Compression};
use http_body_util::{BodyExt, Full};
use hyper::{
    body::Incoming,
    header::{self, HeaderMap},
    server::conn::http1,
    service::service_fn,
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use rit_core::Repository;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::{
    convert::Infallible,
    future::Future,
    io::Write,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};

const MAX_PACK_BYTES: usize = 8 * 1024 * 1024;
const MAX_OBJECTS: usize = 10_000;
const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 8;
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(15);
const HEADER_TIMEOUT: Duration = Duration::from_secs(3);

type Authorizer = dyn Fn(&str) -> bool + Send + Sync;

#[derive(Clone)]
enum Authorization {
    Shared([u8; 32]),
    Live {
        check: Arc<Authorizer>,
        permits: Arc<Semaphore>,
    },
}

struct Snapshot {
    refresh: Option<(std::path::PathBuf, String, Arc<Semaphore>)>,
    discovery_path: String,
    upload_path: String,
    authorization: Authorization,
    tip: String,
    discovery: Bytes,
    upload: Bytes,
}

fn packet(data: &[u8]) -> Vec<u8> {
    // All callers encode bounded static server messages, not arbitrary user text.
    let mut bytes = format!("{:04x}", data.len() + 4).into_bytes();
    bytes.extend_from_slice(data);
    bytes
}
/// Build a bounded full pack from a caller-selected, verified local repository.
/// Does not authorize access or establish that the tip is current. Callers must
/// enforce repository identity, current ref, and live read permission separately.
pub fn native_pack(repo: &Repository, tip: &str) -> Result<Vec<u8>> {
    let closure = repo.reachable_bounded(tip, MAX_OBJECTS, MAX_PACK_BYTES)?;
    ensure!(
        closure.len() <= MAX_OBJECTS,
        "too many objects for a snapshot"
    );
    let mut output = b"PACK".to_vec();
    output.extend(2u32.to_be_bytes());
    output.extend((closure.len() as u32).to_be_bytes());
    let mut decoded_budget = MAX_PACK_BYTES;
    for oid in closure {
        let object = repo.read_verified(&oid)?;
        decoded_budget = decoded_budget
            .checked_sub(object.data.len())
            .context("decoded snapshot exceeds byte limit")?;
        let kind = match object.kind.as_str() {
            "commit" => 1,
            "tree" => 2,
            "blob" => 3,
            "tag" => 4,
            _ => bail!("unsupported object kind"),
        };
        let mut size = object.data.len();
        let mut first = (kind << 4) | (size as u8 & 15);
        size >>= 4;
        if size != 0 {
            first |= 128;
        }
        output.push(first);
        while size != 0 {
            let mut next = size as u8 & 127;
            size >>= 7;
            if size != 0 {
                next |= 128;
            }
            output.push(next);
        }
        let mut encoder = ZlibEncoder::new(&mut output, Compression::default());
        encoder.write_all(&object.data)?;
        encoder.finish()?;
        ensure!(
            output.len() <= MAX_PACK_BYTES - 20,
            "packed snapshot exceeds byte limit"
        );
    }
    output.extend(Sha1::digest(&output));
    Ok(output)
}

impl Snapshot {
    fn prepare(host: &Host, name: &str, token: &str) -> Result<Self> {
        ensure!(
            (32..=128).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic()),
            "RITHOST_TOKEN must contain 32–128 visible ASCII bytes"
        );
        let repo = Repository::open(host.repo_path(name)?)?;
        Self::from_repo(
            &repo,
            &format!("/{name}.git"),
            Authorization::Shared(Sha256::digest(token.as_bytes()).into()),
        )
    }
    fn from_repo(repo: &Repository, prefix: &str, authorization: Authorization) -> Result<Self> {
        let branch = repo.head_ref()?;
        let tip = repo
            .read_ref(&branch)?
            .context("repository has no commit")?;
        let packed = native_pack(repo, &tip)?;
        // This advertisement and upload body refer to the same verified tip.
        let mut discovery = packet(b"# service=git-upload-pack\n");
        discovery.extend(b"0000");
        discovery.extend(packet(
            format!("{tip} HEAD\0symref=HEAD:{branch}\n").as_bytes(),
        ));
        discovery.extend(packet(format!("{tip} {branch}\n").as_bytes()));
        discovery.extend(b"0000");
        let mut upload = packet(b"NAK\n");
        upload.extend(packed);
        Ok(Self {
            refresh: None,
            discovery_path: format!("{prefix}/info/refs?service=git-upload-pack"),
            upload_path: format!("{prefix}/git-upload-pack"),
            authorization,
            tip,
            discovery: discovery.into(),
            upload: upload.into(),
        })
    }
}

fn valid_wants(mut body: &[u8], tip: &str) -> bool {
    // Fresh clone only: one or more exact advertised wants, flush, then done.
    // No negotiation extensions have been advertised.
    let mut wants = 0;
    let mut flushed = false;
    while !body.is_empty() {
        let Some(prefix) = body.get(..4) else {
            return false;
        };
        if !prefix.iter().all(u8::is_ascii_hexdigit) {
            return false;
        }
        let Ok(length) = usize::from_str_radix(std::str::from_utf8(prefix).unwrap_or(""), 16)
        else {
            return false;
        };
        if length == 0 {
            if flushed || wants == 0 {
                return false;
            }
            flushed = true;
            body = &body[4..];
            continue;
        }
        if !(4..=65520).contains(&length) || length > body.len() {
            return false;
        }
        let Ok(line) = std::str::from_utf8(&body[4..length]) else {
            return false;
        };
        let Some(line) = line.strip_suffix('\n') else {
            return false;
        };
        body = &body[length..];
        if flushed {
            return line == "done" && body.is_empty();
        }
        let Some(want) = line.strip_prefix("want ") else {
            return false;
        };
        if want.trim_end_matches(' ') != tip {
            return false;
        }
        wants += 1;
        if wants > 8 {
            return false;
        }
    }
    false
}

fn single_header(headers: &HeaderMap, key: header::HeaderName) -> Option<&[u8]> {
    let mut values = headers.get_all(key).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    Some(first.as_bytes())
}
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = single_header(headers, header::AUTHORIZATION)?;
    let token = value.strip_prefix(b"Bearer ")?;
    if !(32..=128).contains(&token.len()) || !token.iter().all(u8::is_ascii_graphic) {
        return None;
    }
    std::str::from_utf8(token).ok()
}
fn utc_now() -> Option<i64> {
    i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}
impl Authorization {
    fn live(check: Arc<Authorizer>) -> Self {
        Self::Live {
            check,
            permits: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        }
    }
    async fn permits(&self, token: &str) -> bool {
        match self {
            Self::Shared(expected) => {
                let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
                bool::from(expected.ct_eq(&hash))
            }
            Self::Live { check, permits } => {
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    return false;
                };
                let check = check.clone();
                let token = token.to_owned();
                // Keep the permit in the blocking task even if the connection is
                // canceled or times out, so queued SQLite work stays bounded.
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    check(&token)
                })
                .await
                .unwrap_or(false)
            }
        }
    }
}

fn response(status: StatusCode, media: &'static str, content: Bytes) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, media)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONNECTION, "close")
        .body(Full::new(content))
        .expect("constant response headers")
}
fn reject(status: StatusCode) -> Response<Full<Bytes>> {
    let mut r = response(
        status,
        "text/plain",
        Bytes::from_static(b"request rejected\n"),
    );
    if status == StatusCode::UNAUTHORIZED {
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer realm=\"rithost\""),
        );
    }
    r
}
async fn handle(
    req: Request<Incoming>,
    snapshot: Arc<Snapshot>,
    host: Arc<str>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    if single_header(req.headers(), header::HOST) != Some(host.as_bytes())
        || req.uri().scheme().is_some()
        || req.uri().authority().is_some()
    {
        return Ok(reject(StatusCode::BAD_REQUEST));
    }
    let Some(token) = bearer(req.headers()).map(str::to_owned) else {
        return Ok(reject(StatusCode::UNAUTHORIZED));
    };
    if !snapshot.authorization.permits(&token).await {
        return Ok(reject(StatusCode::UNAUTHORIZED));
    }
    if req.headers().contains_key(header::TRANSFER_ENCODING)
        || req.headers().contains_key(header::CONTENT_ENCODING)
    {
        return Ok(reject(StatusCode::BAD_REQUEST));
    }
    let Some(path) = req.uri().path_and_query().map(|p| p.as_str()) else {
        return Ok(reject(StatusCode::BAD_REQUEST));
    };
    let length = match single_header(req.headers(), header::CONTENT_LENGTH) {
        Some(h) => std::str::from_utf8(h)
            .ok()
            .and_then(|s| s.parse::<usize>().ok()),
        None if !req.headers().contains_key(header::CONTENT_LENGTH) => Some(0),
        _ => None,
    };
    let Some(length) = length else {
        return Ok(reject(StatusCode::BAD_REQUEST));
    };
    if length > MAX_BODY_BYTES {
        return Ok(reject(StatusCode::PAYLOAD_TOO_LARGE));
    }
    // Registered TLS only: authorize before reading, bind advertisement and
    // pack to one immutable tip per request. A new tip between GET and POST
    // rejects an old want; clients may rediscover rather than mix snapshots.
    let snapshot = if let Some((repo_path, prefix, gate)) = &snapshot.refresh {
        if !((req.method() == Method::GET && path == snapshot.discovery_path && length == 0)
            || (req.method() == Method::POST && path == snapshot.upload_path))
        {
            return Ok(reject(StatusCode::FORBIDDEN));
        }
        let Ok(permit) = gate.clone().try_acquire_owned() else {
            return Ok(reject(StatusCode::SERVICE_UNAVAILABLE));
        };
        let repo_path = repo_path.clone();
        let prefix = prefix.clone();
        let auth = snapshot.authorization.clone();
        let fresh = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            Snapshot::from_repo(&Repository::open(&repo_path)?, &prefix, auth)
        })
        .await;
        match fresh {
            Ok(Ok(value)) if value.authorization.permits(&token).await => Arc::new(value),
            _ => return Ok(reject(StatusCode::FORBIDDEN)),
        }
    } else {
        snapshot
    };
    if req.method() == Method::GET && path == snapshot.discovery_path && length == 0 {
        return Ok(response(
            StatusCode::OK,
            "application/x-git-upload-pack-advertisement",
            snapshot.discovery.clone(),
        ));
    }
    if req.method() != Method::POST || path != snapshot.upload_path {
        return Ok(reject(StatusCode::FORBIDDEN));
    }
    if single_header(req.headers(), header::CONTENT_TYPE)
        != Some(b"application/x-git-upload-pack-request")
    {
        return Ok(reject(StatusCode::BAD_REQUEST));
    }
    let mut body = req.into_body();
    let mut bytes = Vec::with_capacity(length);
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return Ok(reject(StatusCode::BAD_REQUEST));
        };
        let Ok(data) = frame.into_data() else {
            return Ok(reject(StatusCode::BAD_REQUEST));
        };
        if bytes.len().saturating_add(data.len()) > length {
            return Ok(reject(StatusCode::PAYLOAD_TOO_LARGE));
        }
        bytes.extend(data);
    }
    if bytes.len() != length || !valid_wants(&bytes, &snapshot.tip) {
        return Ok(reject(StatusCode::BAD_REQUEST));
    }
    // A request can wait on its body while an operator revokes or expires the
    // token. Re-evaluate before release, not only upon initial headers.
    if !snapshot.authorization.permits(&token).await {
        return Ok(reject(StatusCode::UNAUTHORIZED));
    }
    Ok(response(
        StatusCode::OK,
        "application/x-git-upload-pack-result",
        snapshot.upload.clone(),
    ))
}

async fn listen(
    listener: TcpListener,
    snapshot: Arc<Snapshot>,
    tls: Option<tokio_rustls::TlsAcceptor>,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let host: Arc<str> = format!("127.0.0.1:{}", listener.local_addr()?.port()).into();
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _=&mut stop => return Ok(()),
            accepted=listener.accept() =>{
                let (stream,peer)=accepted?;
                if !peer.ip().is_loopback() {continue;}
                let Ok(permit)=permits.clone().try_acquire_owned() else{continue;};
                let snapshot=snapshot.clone();
                let host=host.clone();
                let tls = tls.clone();
                tokio::spawn(async move {
                    let _permit=permit;
                    let service=service_fn(move |req|handle(req,snapshot.clone(),host.clone()));
                    let mut builder=http1::Builder::new();
                    builder.timer(TokioTimer::new()).header_read_timeout(HEADER_TIMEOUT)
                        .keep_alive(false).max_headers(32).max_buf_size(16*1024);
                    // Bound handshake and serving together under the same admission permit.
                    let _=timeout(CONNECTION_TIMEOUT,async move {
                        if let Some(tls) = tls {
                            if let Ok(stream) = tls.accept(stream).await {
                                let _ = builder.serve_connection(TokioIo::new(stream),service).await;
                            }
                        } else {
                            let _ = builder.serve_connection(TokioIo::new(stream),service).await;
                        }
                    }).await;
                });
            }
        }
    }
}

/// Serve one frozen HEAD-branch snapshot until process termination. The callback
/// reports the actual loopback address (including an automatically chosen port).
/// Cleartext bearer token is appropriate only for local experiments; no remote
/// deployment or multi-user security claim.
pub fn serve(
    host: &Host,
    name: &str,
    port: u16,
    token: &str,
    on_listen: impl FnOnce(SocketAddr),
) -> Result<()> {
    serve_snapshot(Snapshot::prepare(host, name, token)?, port, None, on_listen)
}

/// Serve a frozen registered repository identity, requiring a live Control read
/// token for that exact immutable ID on every request. Cleartext loopback only;
/// this is not production multi-user authentication. Token revocation prevents
/// subsequent checks, not recall of bytes from an already-authorized response.
pub fn serve_scoped(
    db_path: &Path,
    root: &Path,
    repo_id: i64,
    port: u16,
    on_listen: impl FnOnce(SocketAddr),
) -> Result<()> {
    let snapshot = prepare_scoped(db_path, root, repo_id)?;
    serve_snapshot(snapshot, port, None, on_listen)
}

/// Serve a fresh live-authorized immutable snapshot per request over loopback TLS.
pub fn serve_https_scoped(
    db_path: &Path,
    root: &Path,
    repo_id: i64,
    port: u16,
    cert_path: &Path,
    key_path: &Path,
    on_listen: impl FnOnce(SocketAddr),
) -> Result<()> {
    let tls = tls_acceptor(cert_path, key_path)?;
    let snapshot = prepare_scoped_mode(db_path, root, repo_id, true)?;
    serve_snapshot(snapshot, port, Some(tls), on_listen)
}

fn tls_acceptor(cert_path: &Path, key_path: &Path) -> Result<tokio_rustls::TlsAcceptor> {
    use tokio_rustls::rustls::{
        pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
        ServerConfig,
    };
    let certs = CertificateDer::pem_file_iter(cert_path)?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(key_path)?;
    let tls = ServerConfig::builder_with_provider(std::sync::Arc::new(
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(certs, key)?;
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(tls)))
}

fn prepare_scoped(db_path: &Path, root: &Path, repo_id: i64) -> Result<Snapshot> {
    prepare_scoped_mode(db_path, root, repo_id, false)
}
fn prepare_scoped_mode(
    db_path: &Path,
    root: &Path,
    repo_id: i64,
    dynamic: bool,
) -> Result<Snapshot> {
    use crate::registry::ManagedHost;
    ensure!(repo_id > 0, "registered repository ID must be positive");
    let db_path = std::path::absolute(db_path)?;
    let root = std::path::absolute(root)?;
    let managed = ManagedHost::open_existing(&db_path, &root)?;
    let identity = managed.repo_identity(repo_id)?;
    let repo = Repository::open(&identity.0)?;
    ensure!(repo.work_dir.is_none(), "registered repository is not bare");
    let pinned_identity = identity.clone();
    let auth_db = db_path.clone();
    let auth_root = root.clone();
    let check = Arc::new(move |token: &str| {
        let live = (|| -> Result<Option<_>> {
            let mut managed = ManagedHost::open_existing(&auth_db, &auth_root)?;
            // Trusted UTC for every actual DB check, after opening the current
            // registry. No startup timestamp or caller-supplied time.
            let now = utc_now().context("system UTC unavailable")?;
            managed.authorize_repo_identity(token, repo_id, rit_control::Access::Read, now)
        })();
        matches!(live, Ok(Some(current)) if current == pinned_identity)
    });
    let mut snapshot = Snapshot::from_repo(
        &repo,
        &format!("/registered/{repo_id}.git"),
        Authorization::live(check),
    )?;
    // A trusted operator may have changed the binding during snapshot prep.
    // Check the current DB/path again before opening any listener.
    ensure!(
        ManagedHost::open_existing(&db_path, &root)?.repo_identity(repo_id)? == identity,
        "registered repository identity changed during snapshot preparation"
    );
    if dynamic {
        snapshot.refresh = Some((
            identity.0,
            format!("/registered/{repo_id}.git"),
            Arc::new(Semaphore::new(2)),
        ));
    }
    Ok(snapshot)
}
fn serve_snapshot(
    snapshot: Snapshot,
    port: u16,
    tls: Option<tokio_rustls::TlsAcceptor>,
    on_listen: impl FnOnce(SocketAddr),
) -> Result<()> {
    let snapshot = Arc::new(snapshot);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        on_listen(listener.local_addr()?);
        listen(listener, snapshot, tls, std::future::pending()).await
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
        net::TcpStream,
        path::Path,
        process::Command,
    };
    const TOKEN: &str = "synthetic-fixture-only-token-32-bytes-0123456789";
    fn git(repo: &Path, args: &[&str], headers: bool) -> Vec<u8> {
        git_with_token(repo, args, headers.then_some(TOKEN))
    }
    fn git_with_token(repo: &Path, args: &[&str], token: Option<&str>) -> Vec<u8> {
        let mut cmd = Command::new("git");
        cmd.current_dir(repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1");
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "GIT_CONFIG_PARAMETERS",
            "GIT_SSL_NO_VERIFY",
            "GIT_SSL_CAINFO",
            "GIT_SSL_CAPATH",
        ] {
            cmd.env_remove(key);
        }
        if let Some(token) = token {
            cmd.env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "http.extraHeader")
                .env(
                    "GIT_CONFIG_VALUE_0",
                    format!("Authorization: Bearer {token}"),
                );
        } else {
            cmd.env("GIT_CONFIG_COUNT", "0");
        }
        let o = cmd.output().unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            if let Some(token) = token {
                String::from_utf8_lossy(&o.stderr).replace(token, "<redacted>")
            } else {
                String::from_utf8_lossy(&o.stderr).into_owned()
            }
        );
        o.stdout
    }
    fn request(
        addr: SocketAddr,
        method: &str,
        path: &str,
        host: &str,
        authorization: Option<&str>,
        body: &[u8],
        length: Option<usize>,
    ) -> u16 {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        write!(s,"{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Type: application/x-git-upload-pack-request\r\nContent-Length: {}\r\n",length.unwrap_or(body.len())).unwrap();
        if let Some(token) = authorization {
            write!(s, "Authorization: Bearer {token}\r\n").unwrap();
        }
        s.write_all(b"\r\n").unwrap();
        s.write_all(body).unwrap();
        let mut response = Vec::new();
        s.read_to_end(&mut response).unwrap();
        let line = response.split(|b| *b == b'\n').next().unwrap();
        std::str::from_utf8(line)
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap()
    }
    #[test]
    fn valid_want_framing() {
        let oid = "f".repeat(40);
        let mut body = packet(format!("want {oid}\n").as_bytes());
        body.extend(b"00000009done\n");
        assert!(valid_wants(&body, &oid));
        body.extend(b"0000");
        assert!(!valid_wants(&body, &oid));
        assert!(!valid_wants(b"00000009done\n", &oid));
        assert!(!valid_wants(b"0003", &oid));
        assert!(!valid_wants(b"+009done\n", &oid));
    }
    // OpenSSL is a test-only certificate issuer; runtime uses Rustls and never
    // spawns a TLS, transport, or Git helper. Keys only exist in this tempdir.
    fn synthetic_ca(dir: &Path, name: &str) {
        let cert = format!("{name}.pem");
        let key = format!("{name}.key");
        let subject = format!("/CN={name}");
        let out = Command::new("openssl")
            .current_dir(dir)
            .args([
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
                &subject,
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "keyUsage=critical,keyCertSign",
                "-out",
                &cert,
                "-keyout",
                &key,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "openssl failed to generate synthetic CA"
        );
    }
    fn synthetic_leaf(dir: &Path, name: &str, san: &str) {
        let key = format!("{name}.key");
        let csr = format!("{name}.csr");
        let leaf = format!("{name}.pem");
        let ext = format!("{name}.ext");
        fs::write(dir.join(&ext),format!("basicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\nkeyUsage=critical,digitalSignature\nsubjectAltName={san}\n")).unwrap();
        for args in [
            vec![
                "req",
                "-new",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-subj",
                "/CN=synthetic",
                "-keyout",
                &key,
                "-out",
                &csr,
            ],
            vec![
                "x509",
                "-req",
                "-in",
                &csr,
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-extfile",
                &ext,
                "-days",
                "2",
                "-out",
                &leaf,
            ],
        ] {
            assert!(Command::new("openssl")
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap()
                .status
                .success());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tls_explicit_ca_ip_san_and_live_policy() {
        use crate::{
            http_client::{clone_http_loopback, clone_https_loopback},
            registry::ManagedHost,
        };
        use rit_control::{Access, Control};
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        let db = p.join("control.db");
        let root = p.join("host");
        let work = p.join("work");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"], false);
        fs::write(work.join("sample"), b"tls fixture").unwrap();
        git(&work, &["add", "sample"], false);
        git(&work, &["commit", "-qm", "tls fixture"], false);
        let tip = git(&work, &["rev-parse", "HEAD"], false);
        let mut control = Control::open(&db).unwrap();
        let org = control.create_org("fixture").unwrap();
        let user = control.create_user("reader").unwrap();
        control.add_member(org, user).unwrap();
        let mut managed = ManagedHost::open(&db, &root).unwrap();
        let id = managed.create(org, "test").unwrap();
        crate::transport::push_local(&work, &managed.repo_path(id).unwrap()).unwrap();
        control.grant_user(org, id, user, Access::Read).unwrap();
        let now = utc_now().unwrap();
        let token = control
            .issue_token(user, id, Access::Read, now - 1, now + 600)
            .unwrap();
        drop(managed);
        drop(control);
        synthetic_ca(p, "ca");
        synthetic_ca(p, "other");
        synthetic_leaf(p, "good", "IP:127.0.0.1");
        synthetic_leaf(p, "wrong-name", "DNS:localhost");
        let start = |leaf: &str| {
            let acceptor = tls_acceptor(
                &p.join(format!("{leaf}.pem")),
                &p.join(format!("{leaf}.key")),
            )
            .unwrap();
            let snapshot = Arc::new(prepare_scoped(&db, &root, id).unwrap());
            async move {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
                let addr = listener.local_addr().unwrap();
                let (tx, rx) = tokio::sync::oneshot::channel::<()>();
                let t = tokio::spawn(listen(listener, snapshot, Some(acceptor), async {
                    let _ = rx.await;
                }));
                (addr, tx, t)
            }
        };
        let (good, end_a, a) = start("good").await;
        let (wrong, end_b, b) = start("wrong-name").await;
        let p = p.to_owned();
        tokio::task::spawn_blocking(move || {
            let ca = p.join("ca.pem");
            let other = p.join("other.pem");
            let url = format!("https://{good}/registered/{id}.git");
            let native = p.join("native");
            clone_https_loopback(&url, &native, &token.secret, &ca).unwrap();
            assert_eq!(git(&native, &["rev-parse", "HEAD"], false), tip);
            let ca_config = format!("http.sslCAInfo={}", ca.display());
            git_with_token(
                &p,
                &[
                    "-c",
                    &ca_config,
                    "-c",
                    "http.sslVerify=true",
                    "clone",
                    "-q",
                    &url,
                    "stock",
                ],
                Some(&token.secret),
            );
            assert_eq!(git(&p.join("stock"), &["rev-parse", "HEAD"], false), tip);
            for (addr, trust, dst) in [(good, &other, "unknown-ca"), (wrong, &ca, "wrong-san")] {
                let dest = p.join(dst);
                let error = clone_https_loopback(
                    &format!("https://{addr}/registered/{id}.git"),
                    &dest,
                    &token.secret,
                    trust,
                )
                .unwrap_err();
                assert!(format!("{error:#}").contains("TLS peer verification/handshake failed"));
                assert!(!dest.exists());
            }
            assert!(clone_http_loopback(&url, &p.join("no-downgrade"), &token.secret).is_err());
            assert!(clone_https_loopback(
                &url.replace("https://", "http://"),
                &p.join("no-plaintext"),
                &token.secret,
                &ca
            )
            .is_err());
            Control::open(&db).unwrap().revoke_token(token.id).unwrap();
            let err =
                clone_https_loopback(&url, &p.join("revoked"), &token.secret, &ca).unwrap_err();
            assert!(format!("{err:#}").contains("401"));
            assert!(!p.join("revoked").exists());
        })
        .await
        .unwrap();
        end_a.send(()).unwrap();
        end_b.send(()).unwrap();
        a.await.unwrap().unwrap();
        b.await.unwrap().unwrap();
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stock_git_authenticated_clone_and_failure_boundaries() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        let work = p.join("work");
        fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "feature/test"], false);
        fs::create_dir(work.join("nested")).unwrap();
        for i in 0..3 {
            fs::write(work.join("binary"), [0, 0xff, i]).unwrap();
            fs::write(work.join("nested/data"), [i; 32]).unwrap();
            git(&work, &["add", "."], false);
            git(&work, &["commit", "-qm", "revision"], false);
        }
        let root = p.join("host");
        fs::create_dir(&root).unwrap();
        let host = Host::open(&root).unwrap();
        let bare = host.import_branch("sample", &work).unwrap();
        assert!(Snapshot::prepare(&host, "sample", "short").is_err());
        let snapshot = Arc::new(Snapshot::prepare(&host, "sample", TOKEN).unwrap());
        let tip = snapshot.tip.clone();
        // A later commit changes the managed source; the frozen snapshot must not
        // advertise or include it, even if a client guesses the exact new OID.
        fs::write(work.join("nested/data"), b"after-snapshot canary").unwrap();
        git(&work, &["commit", "-qam", "after snapshot"], false);
        git(
            &work,
            &[
                "push",
                "-q",
                bare.to_str().unwrap(),
                "HEAD:refs/heads/feature/test",
            ],
            false,
        );
        let bare_tip = git(&bare, &["rev-parse", "HEAD"], false);
        let later = String::from_utf8(bare_tip.clone())
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(tip, later);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert_eq!(addr.ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(listen(listener, snapshot, None, async {
            let _ = stop_rx.await;
        }));
        let url = format!("http://{addr}/sample.git");
        let host_header = addr.to_string();
        let parent = p.to_owned();
        tokio::task::spawn_blocking(move || {
            let info = "/sample.git/info/refs?service=git-upload-pack";
            let upload = "/sample.git/git-upload-pack";
            let valid = Some(TOKEN);
            assert_eq!(
                request(addr, "GET", info, &host_header, None, b"", None),
                401
            );
            assert_eq!(
                request(
                    addr,
                    "GET",
                    info,
                    &host_header,
                    Some(&"x".repeat(32)),
                    b"",
                    None
                ),
                401
            );
            assert_eq!(
                request(addr, "GET", info, "localhost", valid, b"", None),
                400
            );
            assert_eq!(
                request(
                    addr,
                    "GET",
                    "/sample.git/info/refs?service=git-receive-pack",
                    &host_header,
                    valid,
                    b"",
                    None
                ),
                403
            );
            assert_eq!(
                request(
                    addr,
                    "POST",
                    "/sample.git/git-receive-pack",
                    &host_header,
                    valid,
                    b"0000",
                    None
                ),
                403
            );
            assert_eq!(
                request(addr, "POST", upload, &host_header, valid, b"0009bad!", None),
                400
            );
            assert_eq!(
                request(
                    addr,
                    "POST",
                    upload,
                    &host_header,
                    valid,
                    b"",
                    Some(MAX_BODY_BYTES + 1)
                ),
                413
            );
            let mut unknown = packet(format!("want {later}\n").as_bytes());
            unknown.extend(b"00000009done\n");
            assert_eq!(
                request(addr, "POST", upload, &host_header, valid, &unknown, None),
                400
            );
            for (name, flags) in [
                ("forced", vec!["-c", "protocol.version=0"]),
                ("default", vec![]),
            ] {
                let mut args = flags;
                args.extend(["clone", "-q", &url, name]);
                git(&parent, &args, true);
                let dest = parent.join(name);
                assert_eq!(
                    String::from_utf8(git(&dest, &["rev-parse", "HEAD"], false))
                        .unwrap()
                        .trim(),
                    tip
                );
                assert_eq!(fs::read(dest.join("binary")).unwrap(), [0, 0xff, 2]);
                assert_eq!(fs::read(dest.join("nested/data")).unwrap(), [2; 32]);
                git(&dest, &["fsck", "--strict"], false);
                assert_eq!(
                    git(&dest, &["symbolic-ref", "HEAD"], false),
                    b"refs/heads/feature/test\n"
                );
                assert!(!Command::new("git")
                    .current_dir(&dest)
                    .args(["cat-file", "-e", &later])
                    .output()
                    .unwrap()
                    .status
                    .success());
            }
            let native = parent.join("rit-native");
            crate::http_client::clone_http_loopback(&url, &native, TOKEN).unwrap();
            assert_eq!(
                String::from_utf8(git(&native, &["rev-parse", "HEAD"], false))
                    .unwrap()
                    .trim(),
                tip
            );
            assert_eq!(fs::read(native.join("binary")).unwrap(), [0, 0xff, 2]);
            git(&native, &["fsck", "--strict"], false);
            let rejected = parent.join("wrong-token");
            assert!(
                crate::http_client::clone_http_loopback(&url, &rejected, &"x".repeat(32)).is_err()
            );
            assert!(!rejected.exists());
            assert_eq!(git(&bare, &["rev-parse", "HEAD"], false), bare_tip);
        })
        .await
        .unwrap();
        stop_tx.send(()).unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_authorization_rechecked_after_complete_upload_body() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"], false);
        fs::write(work.join("data"), b"private fixture").unwrap();
        git(&work, &["add", "data"], false);
        git(&work, &["commit", "-qm", "fixture"], false);
        let allowed = Arc::new(AtomicBool::new(true));
        let checks = Arc::new(AtomicUsize::new(0));
        let (notify, first_check) = std::sync::mpsc::channel();
        let live = Arc::new({
            let allowed = allowed.clone();
            let checks = checks.clone();
            move |token: &str| {
                assert!(utc_now().is_some_and(|now| now > 1_700_000_000));
                let permitted = token == TOKEN && allowed.load(Ordering::SeqCst);
                if checks.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = notify.send(());
                }
                permitted
            }
        });
        let repo = Repository::open(&work).unwrap();
        let snapshot = Arc::new(
            Snapshot::from_repo(&repo, "/registered/123.git", Authorization::live(live)).unwrap(),
        );
        let mut body = packet(format!("want {}\n", snapshot.tip).as_bytes());
        body.extend(b"00000009done\n");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(listen(listener, snapshot, None, async {
            let _ = stop_rx.await;
        }));
        let allowed_for_request = allowed.clone();
        tokio::task::spawn_blocking(move ||{
            let mut stream=TcpStream::connect(addr).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            write!(stream,"POST /registered/123.git/git-upload-pack HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/x-git-upload-pack-request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
            stream.write_all(&body[..1]).unwrap();
            first_check.recv_timeout(Duration::from_secs(3)).unwrap();
            // Revoke after the header check, before releasing the body.
            allowed_for_request.store(false,Ordering::SeqCst);
            stream.write_all(&body[1..]).unwrap();
            let mut response=Vec::new();
            stream.read_to_end(&mut response).unwrap();
            assert!(response.starts_with(b"HTTP/1.1 401"));
            assert!(!response.windows(4).any(|w|w==b"PACK"));
        }).await.unwrap();
        assert_eq!(checks.load(Ordering::SeqCst), 2);
        stop_tx.send(()).unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registered_snapshot_live_control_and_stock_git() {
        use crate::registry::{ManagedHost, REPO_MARKER};
        use rit_control::{Access, Control};
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        let db = p.join("policy.sqlite");
        let root = p.join("managed");
        let work = p.join("work");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"], false);
        fs::write(work.join("binary"), [0, 255, 128, 42]).unwrap();
        git(&work, &["add", "binary"], false);
        git(&work, &["commit", "-qm", "registered fixture"], false);
        let mut control = Control::open(&db).unwrap();
        let org = control.create_org("fixture").unwrap();
        let user = control.create_user("reader").unwrap();
        control.add_member(org, user).unwrap();
        let mut managed = ManagedHost::open(&db, &root).unwrap();
        let repo_id = managed.create(org, "one").unwrap();
        let other_id = managed.create(org, "two").unwrap();
        let repo_path = managed.repo_path(repo_id).unwrap();
        crate::transport::push_local(&work, &repo_path).unwrap();
        let repo = Repository::open(&repo_path).unwrap();
        let tip = repo.head_tip().unwrap().unwrap();
        let now = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap();
        control
            .grant_user(org, repo_id, user, Access::Read)
            .unwrap();
        control
            .grant_user(org, other_id, user, Access::Read)
            .unwrap();
        let live = control
            .issue_token(user, repo_id, Access::Read, now - 1, now + 600)
            .unwrap();
        let control_token = control
            .issue_token(user, repo_id, Access::Read, now - 1, now + 600)
            .unwrap();
        let cross = control
            .issue_token(user, other_id, Access::Read, now - 1, now + 600)
            .unwrap();
        let expired = control
            .issue_token(user, repo_id, Access::Read, now - 100, now - 1)
            .unwrap();
        let future = control
            .issue_token(user, repo_id, Access::Read, now + 100, now + 200)
            .unwrap();
        drop(control);
        drop(managed);
        assert!(prepare_scoped(&db, &root, 0).is_err());
        assert!(prepare_scoped(&db, &root, i64::MAX).is_err());
        assert!(
            prepare_scoped(&db, &root, other_id).is_err(),
            "unborn snapshot unsupported"
        );
        let snapshot = Arc::new(prepare_scoped(&db, &root, repo_id).unwrap());
        assert_eq!(snapshot.tip, tip);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(listen(listener, snapshot, None, async {
            let _ = stop_rx.await;
        }));
        let parent = p.to_owned();
        tokio::task::spawn_blocking(move || {
            let host = addr.to_string();
            let info = format!("/registered/{repo_id}.git/info/refs?service=git-upload-pack");
            let upload = format!("/registered/{repo_id}.git/git-upload-pack");
            let alias = "/one.git/info/refs?service=git-upload-pack";
            let other = format!("/registered/{other_id}.git/info/refs?service=git-upload-pack");
            let noncanonical =
                format!("/registered/0{repo_id}.git/info/refs?service=git-upload-pack");
            let unknown = format!("{}.{}", i64::MAX, "a".repeat(64));
            for invalid in [
                None,
                Some(TOKEN),
                Some(&cross.secret),
                Some(&expired.secret),
                Some(&future.secret),
                Some(&unknown),
            ] {
                assert_eq!(request(addr, "GET", &info, &host, invalid, b"", None), 401);
            }
            assert_eq!(
                request(addr, "GET", &info, &host, Some(&live.secret), b"", None),
                200
            );
            for denied in [alias, &other, &noncanonical] {
                assert_eq!(
                    request(addr, "GET", denied, &host, Some(&live.secret), b"", None),
                    403
                );
            }
            let url = format!("http://{addr}/registered/{repo_id}.git");
            git_with_token(
                &parent,
                &["clone", "-q", &url, "registered-clone"],
                Some(&live.secret),
            );
            let clone = parent.join("registered-clone");
            assert_eq!(fs::read(clone.join("binary")).unwrap(), [0, 255, 128, 42]);
            assert_eq!(
                String::from_utf8(git(&clone, &["rev-parse", "HEAD"], false))
                    .unwrap()
                    .trim(),
                tip
            );
            git(&clone, &["fsck", "--strict"], false);

            // A live revoke after discovery prevents transfer even with the right want.
            let mut control = Control::open(&db).unwrap();
            control.revoke_token(live.id).unwrap();
            let mut wants = packet(format!("want {tip}\n").as_bytes());
            wants.extend(b"00000009done\n");
            assert_eq!(
                request(
                    addr,
                    "POST",
                    &upload,
                    &host,
                    Some(&live.secret),
                    &wants,
                    None
                ),
                401
            );
            assert_eq!(
                request(addr, "GET", &info, &host, Some(&live.secret), b"", None),
                401
            );
            assert_eq!(
                request(
                    addr,
                    "POST",
                    &upload,
                    &host,
                    Some(&control_token.secret),
                    &wants,
                    None
                ),
                200
            );
            // Fail closed if the identity marker changes. Restore only this disposable fixture.
            let marker = repo_path.join(REPO_MARKER);
            let old_marker = fs::read(&marker).unwrap();
            let mut bad_marker = old_marker.clone();
            bad_marker[0] ^= 1;
            fs::write(&marker, bad_marker).unwrap();
            assert_eq!(
                request(
                    addr,
                    "GET",
                    &info,
                    &host,
                    Some(&control_token.secret),
                    b"",
                    None
                ),
                401
            );
            fs::write(&marker, &old_marker).unwrap();
            assert_eq!(
                request(
                    addr,
                    "GET",
                    &info,
                    &host,
                    Some(&control_token.secret),
                    b"",
                    None
                ),
                200
            );
            drop(control);
            // Missing DB must not be silently recreated to authorize requests.
            let saved = parent.join("policy.saved");
            fs::rename(&db, &saved).unwrap();
            assert_eq!(
                request(
                    addr,
                    "GET",
                    &info,
                    &host,
                    Some(&control_token.secret),
                    b"",
                    None
                ),
                401
            );
            assert!(!db.exists());
            fs::rename(saved, &db).unwrap();
        })
        .await
        .unwrap();
        stop_tx.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}

//! Isolated fixed-path SSH upload-pack test. No production endpoint.
use russh::{
    client,
    keys::{Algorithm, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate},
    server,
};
use std::{sync::Arc, time::Duration};
struct Pin(PublicKey);
impl client::Handler for Pin {
    type Error = russh::Error;
    async fn check_server_key(&mut self, k: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(matches!(k,PublicKeyOrCertificate::PublicKey{key,..} if key==&self.0))
    }
}
mod upload;
use rit_control::{Access, Binding, Control, Id};

use rit_host::registry::ManagedHost;
struct Policy {
    db: Control,
    host: ManagedHost,
    #[cfg(test)]
    root: String,
    _dir: tempfile::TempDir,
    pinned: Binding,
    selected: Id,
    other: Id,
    user: Id,
    secret: String,
}
impl Policy {
    // Both checks execute under the same fixture lock as release/revocation.
    fn current(&mut self) -> Option<rit_core::Repository> {
        if self.selected != self.pinned.repo {
            return None;
        }
        let (path, marker) = self
            .host
            .authorize_repo_identity(&self.secret, self.selected, Access::Read, 2)
            .ok()??;
        if marker != self.pinned.marker {
            return None;
        }
        let repo = rit_core::Repository::open(path).ok()?;
        (repo.work_dir.is_none()
            && repo.head_ref().ok()?.as_str() == "refs/heads/main"
            && repo.head_tip().ok()?? == upload::TIP)
            .then_some(repo)
    }
    fn allowed(&mut self) -> bool {
        self.current().is_some()
    }
    fn pack(&mut self) -> Option<Vec<u8>> {
        let bytes = rit_host::http::native_pack(&self.current()?, upload::TIP).ok()?;
        self.allowed().then_some(bytes)
    }
}
type Grant = Arc<std::sync::Mutex<Policy>>;
fn grant() -> Grant {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control.db");
    let root = dir.path().join("repos");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap().to_str().unwrap().to_owned();
    let mut db = Control::open(&path).unwrap();
    let org = db.create_org("demo").unwrap();
    let user = db.create_user("fixture").unwrap();
    db.add_member(org, user).unwrap();
    let mut host = ManagedHost::open(&path, &root).unwrap();
    let repo = host.create(org, "fixture").unwrap();
    let other = host.create(org, "other").unwrap();
    let pinned = db.managed_binding(&root, repo).unwrap().unwrap();
    let bare = rit_core::Repository::open(host.repo_path(repo).unwrap()).unwrap();
    let blob = bare.insert("blob", b"RIT SSH fixture\n").unwrap();
    let mut entry = b"100644 hello.txt\0".to_vec();
    for i in (0..40).step_by(2) {
        entry.push(u8::from_str_radix(&blob[i..i + 2], 16).unwrap());
    }
    let tree = bare.insert("tree", &entry).unwrap();
    let who = "Fixture <fixture@example.invalid> 1000000000 +0000";
    let tip = bare
        .insert(
            "commit",
            format!("tree {tree}\nauthor {who}\ncommitter {who}\n\nfixture\n").as_bytes(),
        )
        .unwrap();
    let child = |label: &str, parents: &[&str]| {
        let state = bare
            .insert("blob", format!("{label}\n").as_bytes())
            .unwrap();
        let mut nodes = entry.clone();
        nodes.extend(b"100644 state.txt\0");
        for i in (0..40).step_by(2) {
            nodes.push(u8::from_str_radix(&state[i..i + 2], 16).unwrap());
        }
        let tr = bare.insert("tree", &nodes).unwrap();
        let links: String = parents.iter().map(|x| format!("parent {x}\n")).collect();
        bare.insert(
            "commit",
            format!("tree {tr}\n{links}author {who}\ncommitter {who}\n\n{label}\n").as_bytes(),
        )
        .unwrap()
    };
    let left = child("left", &[&tip]);
    let right = child("right", &[&tip]);
    let tip = child("merged", &[&left, &right]);
    assert_eq!(tip, upload::TIP);
    bare.cas_ref("refs/heads/main", None, &tip).unwrap();
    drop(host);
    let host = ManagedHost::open_existing(&path, &root).unwrap();
    db.grant_user(org, pinned.repo, user, Access::Read).unwrap();
    let secret = db
        .issue_token(user, pinned.repo, Access::Read, 1, 10)
        .unwrap()
        .secret;
    Arc::new(std::sync::Mutex::new(Policy {
        db,
        host,
        _dir: dir,
        #[cfg(test)]
        root,
        pinned,
        selected: pinned.repo,
        other,
        user,
        secret,
    }))
}
struct Allow(PublicKey, Option<russh::ChannelId>, Vec<u8>, bool, Grant);
impl server::Handler for Allow {
    type Error = russh::Error;
    async fn channel_open_session(
        &mut self,
        ch: russh::Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.1.is_none() {
            self.1 = Some(ch.id());
            reply.accept().await;
        }
        Ok(())
    }
    async fn exec_request(
        &mut self,
        ch: russh::ChannelId,
        cmd: &[u8],
        s: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let mut policy = self.4.lock().unwrap();
        if !policy.allowed() || Some(ch) != self.1 || self.3 || cmd != upload::COMMAND {
            s.channel_failure(ch)?;
            return s.close(ch);
        }
        self.3 = true;
        s.channel_success(ch)?;
        s.data(ch, upload::advertise())
    }
    async fn data(
        &mut self,
        ch: russh::ChannelId,
        d: &[u8],
        s: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if Some(ch) != self.1 || !self.3 || d.len() > 256 - self.2.len() {
            return s.close(ch);
        }
        self.2.extend(d);
        if upload::wanted(&self.2) {
            let mut policy = self.4.lock().unwrap();
            let Some(pack) = policy.pack() else {
                return s.close(ch);
            };
            self.3 = false;
            s.data(ch, b"0008NAK\n".to_vec())?;
            s.data(ch, pack)?;
            s.exit_status_request(ch, 0)?;
            s.eof(ch)?;
            return s.close(ch);
        }
        if self.2.ends_with(b"0009done\n") {
            return s.close(ch);
        }
        Ok(())
    }
    async fn auth_publickey(
        &mut self,
        u: &str,
        k: &PublicKey,
    ) -> Result<server::Auth, Self::Error> {
        Ok(if u == "fixture" && k.key_data() == self.0.key_data() {
            server::Auth::Accept
        } else {
            server::Auth::reject()
        })
    }
}
fn key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
}
#[tokio::main]
async fn main() {
    tokio::time::timeout(Duration::from_secs(15), run())
        .await
        .unwrap();
}
async fn run() {
    let host = key();
    let user = key();
    if std::env::args().nth(1).as_deref() == Some("--oracle") {
        use std::io::{BufRead, Write};
        // Only the disposable public client key crosses this process boundary.
        let line = std::io::stdin().lock().lines().next().unwrap().unwrap();
        let public = PublicKey::from_openssh(&line).unwrap();
        assert_eq!(public.algorithm(), Algorithm::Ed25519);
        let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        println!(
            "{} {}",
            socket.local_addr().unwrap().port(),
            host.public_key().to_openssh().unwrap()
        );
        std::io::stdout().flush().unwrap();
        let cfg = server::Config {
            keys: vec![host],
            ..Default::default()
        };
        let (stream, _) = socket.accept().await.unwrap();
        let session = server::run_stream(
            Arc::new(cfg),
            stream,
            Allow(public, None, Vec::new(), false, grant()),
        )
        .await
        .unwrap();
        let _ = session.await;
        return;
    }
    let other = key();
    for case in 0..7 {
        let cfg = server::Config {
            keys: vec![host.clone()],
            auth_rejection_time: Duration::from_millis(1),
            ..Default::default()
        };
        let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = socket.local_addr().unwrap();
        let policy = grant();
        let handler = Allow(
            user.public_key().clone(),
            None,
            Vec::new(),
            false,
            policy.clone(),
        );
        let server = tokio::spawn(async move {
            let (stream, _) = socket.accept().await.unwrap();
            if let Ok(sess) = server::run_stream(Arc::new(cfg), stream, handler).await {
                let _ = sess.await;
            }
        });
        let pin = if case == 1 {
            other.public_key()
        } else {
            host.public_key()
        };
        let h = client::connect(Arc::new(client::Config::default()), addr, Pin(pin.clone())).await;
        if case == 1 {
            assert!(matches!(h, Err(russh::Error::UnknownKey)));
        } else {
            let mut h = h.unwrap();
            let k = if case == 2 { &other } else { &user };
            let ok = h
                .authenticate_publickey(
                    "fixture",
                    PrivateKeyWithHashAlg::new(Arc::new(k.clone()), None),
                )
                .await
                .unwrap()
                .success();
            assert_eq!(ok, case != 2);
            if ok {
                let mut ch = h.channel_open_session().await.unwrap();
                ch.exec(true, upload::COMMAND).await.unwrap();
                let mut response = Vec::new();
                while let Some(m) = ch.wait().await {
                    if let russh::ChannelMsg::Data { data } = m {
                        response.extend_from_slice(&data);
                        if response == upload::advertise() {
                            break;
                        }
                    }
                }
                assert_eq!(response, upload::advertise());
                if case == 3 {
                    let mut p = policy.lock().unwrap();
                    let (repo, user) = (p.selected, p.user);
                    p.db.revoke_user_grant(repo, user).unwrap();
                }
                if case == 4 {
                    let mut p = policy.lock().unwrap();
                    p.selected = p.other;
                }
                if case == 5 || case == 6 {
                    let p = policy.lock().unwrap();
                    let path = p.host.repo_path(p.selected).unwrap();
                    if case == 5 {
                        std::fs::write(path.join(".rit-managed-id"), [0u8; 32]).unwrap();
                    } else {
                        let repo = rit_core::Repository::open(path).unwrap();
                        let old = repo.read_verified(upload::TIP).unwrap();
                        let mut body = old.data;
                        body.extend(b"updated\n");
                        let next = repo.insert("commit", &body).unwrap();
                        repo.cas_ref("refs/heads/main", Some(upload::TIP), &next)
                            .unwrap();
                    }
                }
                let mut want = upload::pkt(format!("want {}\n", upload::TIP).as_bytes());
                want.extend(b"00000009done\n");
                ch.data(&want[..]).await.unwrap();
                response.clear();
                while let Some(m) = ch.wait().await {
                    match m {
                        russh::ChannelMsg::Data { data } => response.extend_from_slice(&data),
                        russh::ChannelMsg::Eof => break,
                        _ => {}
                    }
                }
                if case >= 3 {
                    assert!(response.is_empty());
                } else {
                    assert_eq!(
                        response,
                        [
                            b"0008NAK\n".as_slice(),
                            policy.lock().unwrap().pack().unwrap().as_slice()
                        ]
                        .concat()
                    );
                }
            }
            h.disconnect(russh::Disconnect::ByApplication, "done", "")
                .await
                .unwrap();
        }
        server.await.unwrap();
    }
    println!("PASS: pinned SSH handshake, key auth, wrong pin and wrong user key denial; fixed-path native Git upload-pack exchange.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_both_route_and_pin_does_not_widen_the_token() {
        let state = grant();
        let mut p = state.lock().unwrap();
        assert!(p.allowed());
        let other = p.db.managed_binding(&p.root, p.other).unwrap().unwrap();
        p.selected = other.repo;
        assert!(!p.allowed());
        p.pinned = other;
        assert!(!p.allowed());
    }

    #[test]
    fn matching_repo_number_with_wrong_marker_is_not_the_pinned_binding() {
        let state = grant();
        let mut p = state.lock().unwrap();
        p.pinned.marker[0] ^= 1;
        assert!(!p.allowed());
    }
}

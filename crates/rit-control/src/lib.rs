//! Local operator-owned control plane. No network/auth adapter or repository file
//! changes. The operator's database directory must be private and on local disk.
//! Every mutation and authorization audit is transactional. User/team/repo grants
//! and bearer scopes are checked together at authorization time.
use anyhow::{bail, ensure, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, path::Path};
use subtle::ConstantTimeEq;
mod registry;
pub use registry::{Binding, ManagedRepoInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum Access {
    Read = 1,
    Write = 2,
    Admin = 3,
}
impl Access {
    fn code(self) -> i64 {
        self as i64
    }
}
pub type Id = i64;

pub struct IssuedToken {
    pub id: Id,
    /// Returned exactly once; callers should pass directly to secret storage.
    pub secret: String,
}

pub struct Control {
    db: Connection,
}

const V1: &str = r#"
CREATE TABLE orgs(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE users(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE,
 disabled INTEGER NOT NULL DEFAULT 0 CHECK(disabled IN (0,1)));
CREATE TABLE members(org INTEGER NOT NULL REFERENCES orgs(id),
 user INTEGER NOT NULL REFERENCES users(id), PRIMARY KEY(org,user));
CREATE TABLE teams(id INTEGER PRIMARY KEY, org INTEGER NOT NULL REFERENCES orgs(id),
 name TEXT NOT NULL, UNIQUE(org,name), UNIQUE(org,id));
CREATE TABLE team_members(org INTEGER NOT NULL, team INTEGER NOT NULL, user INTEGER NOT NULL,
 PRIMARY KEY(team,user), FOREIGN KEY(org,team) REFERENCES teams(org,id),
 FOREIGN KEY(org,user) REFERENCES members(org,user) ON DELETE CASCADE);
CREATE TABLE repos(id INTEGER PRIMARY KEY, org INTEGER NOT NULL REFERENCES orgs(id),
 name TEXT NOT NULL, UNIQUE(org,name), UNIQUE(org,id));
CREATE TABLE user_grants(org INTEGER NOT NULL, repo INTEGER NOT NULL, user INTEGER NOT NULL,
 role INTEGER NOT NULL CHECK(role BETWEEN 1 AND 3), PRIMARY KEY(repo,user),
 FOREIGN KEY(org,repo) REFERENCES repos(org,id),
 FOREIGN KEY(org,user) REFERENCES members(org,user) ON DELETE CASCADE);
CREATE TABLE team_grants(org INTEGER NOT NULL, repo INTEGER NOT NULL, team INTEGER NOT NULL,
 role INTEGER NOT NULL CHECK(role BETWEEN 1 AND 3), PRIMARY KEY(repo,team),
 FOREIGN KEY(org,repo) REFERENCES repos(org,id),
 FOREIGN KEY(org,team) REFERENCES teams(org,id));
CREATE TABLE tokens(id INTEGER PRIMARY KEY, user INTEGER NOT NULL REFERENCES users(id),
 repo INTEGER NOT NULL REFERENCES repos(id), scope INTEGER NOT NULL CHECK(scope BETWEEN 1 AND 3),
 digest BLOB NOT NULL CHECK(length(digest)=32), issued INTEGER NOT NULL,
 expires INTEGER NOT NULL CHECK(expires>issued), revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0,1)));
CREATE TABLE audit(id INTEGER PRIMARY KEY, operation TEXT NOT NULL,
 occurred INTEGER NOT NULL DEFAULT (unixepoch()),
 user INTEGER, repo INTEGER, access INTEGER CHECK(access IS NULL OR access BETWEEN 1 AND 3),
 allowed INTEGER NOT NULL CHECK(allowed IN (0,1)));
PRAGMA application_id=1380533315;
PRAGMA user_version=1;
"#;

fn name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 100
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid name"
    );
    Ok(())
}

fn audit(
    tx: &Transaction<'_>,
    op: &'static str,
    user: Option<Id>,
    repo: Option<Id>,
    access: Option<Access>,
    allowed: bool,
) -> Result<()> {
    tx.execute(
        "INSERT INTO audit(operation,user,repo,access,allowed) VALUES(?,?,?,?,?)",
        params![op, user, repo, access.map(Access::code), allowed],
    )?;
    Ok(())
}

/// Returns current maximum effective repository grant; membership and disabled
/// status are checked regardless of cached/previous token scopes.
fn effective(db: &Connection, user: Id, repo: Id) -> Result<i64> {
    Ok(db.query_row(
        r#"
SELECT COALESCE(MAX(role),0) FROM (
 SELECT g.role FROM user_grants g
 JOIN repos r ON r.id=g.repo AND r.org=g.org
 JOIN members m ON m.org=r.org AND m.user=g.user
 JOIN users u ON u.id=m.user AND u.disabled=0
 WHERE g.user=?1 AND g.repo=?2
 UNION ALL
 SELECT g.role FROM team_grants g
 JOIN repos r ON r.id=g.repo AND r.org=g.org
 JOIN team_members tm ON tm.team=g.team AND tm.org=g.org
 JOIN members m ON m.org=r.org AND m.user=tm.user
 JOIN users u ON u.id=m.user AND u.disabled=0
 WHERE tm.user=?1 AND g.repo=?2
)"#,
        params![user, repo],
        |r| r.get(0),
    )?)
}

// Explicit grant revocation invalidates tokens whose scope is no longer
// covered by another active grant. Tokens fully supported by an alternate
// grant remain valid. Ordinary grant updates/team membership are live policy
// changes, not permanent token revocations; use revoke_token to invalidate
// independently of grants.
fn revoke_excess_tokens(tx: &Transaction<'_>, user: Id, repo: Id) -> Result<()> {
    let remaining = effective(tx, user, repo)?;
    tx.execute(
        "UPDATE tokens SET revoked=1 WHERE user=? AND repo=? AND scope>?",
        params![user, repo, remaining],
    )?;
    Ok(())
}

impl Control {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        ensure!(!path.as_os_str().is_empty(), "database path required");
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            ensure!(
                meta.is_file() && !meta.is_symlink(),
                "database must be a real file"
            );
        }
        // This API is only for trusted local operators. Restrict newly created DB
        // file mode on Unix; operator must restrict its parent and sidecars too.
        #[cfg(unix)]
        if !path.exists() && path != Path::new(":memory:") {
            use std::os::unix::fs::OpenOptionsExt;
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
            {
                Ok(_) => (),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    bail!("database creation raced")
                }
                Err(error) => return Err(error.into()),
            }
        }
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        db.pragma_update(None, "foreign_keys", "ON")?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let application: i64 = db.pragma_query_value(None, "application_id", |r| r.get(0))?;
        ensure!(
            (version == 0 && application == 0)
                || ((version == 1 || version == 2) && application == 1380533315),
            "not a supported RIT control database"
        );
        // Validate and migrate under the write lock *before* any persistent
        // journal-mode change. A foreign SQLite database is never converted.
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            0 => {
                let application: i64 =
                    tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
                ensure!(application == 0, "database application id mismatch");
                let tables: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                    [],
                    |r| r.get(0),
                )?;
                ensure!(tables == 0, "database is not empty");
                tx.execute_batch(V1)?;
                tx.execute_batch(registry::V2)?;
            }
            1 | 2 => {
                let application: i64 =
                    tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
                ensure!(
                    application == 1380533315,
                    "database application id mismatch"
                );
                if version == 1 {
                    tx.execute_batch(registry::V2)?;
                }
            }
            _ => bail!("unsupported control database schema version"),
        }
        tx.commit()?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        Ok(Self { db })
    }

    /// Open an initialized v2 local control database without creation or
    /// migration. For request adapters which must not initialize registry state.
    pub fn open_current(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let meta = std::fs::symlink_metadata(path)?;
        ensure!(
            meta.is_file() && !meta.is_symlink(),
            "not an existing database file"
        );
        let db = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let application: i64 = db.pragma_query_value(None, "application_id", |r| r.get(0))?;
        ensure!(
            version == 2 && application == 1380533315,
            "not a current RIT control database"
        );
        let journal: String = db.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        ensure!(journal == "wal", "control database not in WAL mode");
        db.pragma_update(None, "foreign_keys", "ON")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        Ok(Self { db })
    }

    fn mutate<T>(
        &mut self,
        op: &'static str,
        user: Option<Id>,
        repo: Option<Id>,
        role: Option<Access>,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        audit(&tx, op, user, repo, role, true)?;
        tx.commit()?;
        Ok(value)
    }
    pub fn create_org(&mut self, value: &str) -> Result<Id> {
        name(value)?;
        self.mutate("create_org", None, None, None, |tx| {
            tx.execute("INSERT INTO orgs(name) VALUES(?)", [value])?;
            Ok(tx.last_insert_rowid())
        })
    }
    pub fn create_user(&mut self, value: &str) -> Result<Id> {
        name(value)?;
        self.mutate("create_user", None, None, None, |tx| {
            tx.execute("INSERT INTO users(name) VALUES(?)", [value])?;
            Ok(tx.last_insert_rowid())
        })
    }
    pub fn add_member(&mut self, org: Id, user: Id) -> Result<()> {
        self.mutate("add_member", Some(user), None, None, |tx| {
            tx.execute(
                "INSERT INTO members(org,user) VALUES(?,?)",
                params![org, user],
            )?;
            Ok(())
        })
    }
    pub fn remove_member(&mut self, org: Id, user: Id) -> Result<()> {
        self.mutate("remove_member", Some(user), None, None, |tx| {
            ensure!(
                tx.execute(
                    "DELETE FROM members WHERE org=? AND user=?",
                    params![org, user]
                )? == 1,
                "no such member"
            );
            tx.execute("UPDATE tokens SET revoked=1 WHERE user=? AND repo IN (SELECT id FROM repos WHERE org=?)",params![user,org])?;
            Ok(())
        })
    }
    pub fn disable_user(&mut self, user: Id) -> Result<()> {
        self.mutate("disable_user", Some(user), None, None, |tx| {
            ensure!(
                tx.execute("UPDATE users SET disabled=1 WHERE id=?", [user])? == 1,
                "no such user"
            );
            Ok(())
        })
    }
    pub fn create_team(&mut self, org: Id, value: &str) -> Result<Id> {
        name(value)?;
        self.mutate("create_team", None, None, None, |tx| {
            tx.execute(
                "INSERT INTO teams(org,name) VALUES(?,?)",
                params![org, value],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }
    pub fn add_team_member(&mut self, org: Id, team: Id, user: Id) -> Result<()> {
        self.mutate("add_team_member", Some(user), None, None, |tx| {
            tx.execute(
                "INSERT INTO team_members(org,team,user) VALUES(?,?,?)",
                params![org, team, user],
            )?;
            Ok(())
        })
    }
    pub fn remove_team_member(&mut self, team: Id, user: Id) -> Result<()> {
        self.mutate("remove_team_member", Some(user), None, None, |tx| {
            ensure!(
                tx.execute(
                    "DELETE FROM team_members WHERE team=? AND user=?",
                    params![team, user]
                )? == 1,
                "no such team member"
            );
            Ok(())
        })
    }
    /// Register metadata only; no repository directory is created or inspected.
    pub fn register_repo(&mut self, org: Id, value: &str) -> Result<Id> {
        name(value)?;
        self.mutate("register_repo", None, None, None, |tx| {
            tx.execute(
                "INSERT INTO repos(org,name) VALUES(?,?)",
                params![org, value],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }
    pub fn grant_user(&mut self, org: Id, repo: Id, user: Id, role: Access) -> Result<()> {
        self.mutate("grant_user",Some(user),Some(repo),Some(role),|tx|{tx.execute("INSERT INTO user_grants(org,repo,user,role) VALUES(?,?,?,?) ON CONFLICT(repo,user) DO UPDATE SET org=excluded.org,role=excluded.role",params![org,repo,user,role.code()])?;Ok(())})
    }
    pub fn grant_team(&mut self, org: Id, repo: Id, team: Id, role: Access) -> Result<()> {
        self.mutate("grant_team",None,Some(repo),Some(role),|tx|{tx.execute("INSERT INTO team_grants(org,repo,team,role) VALUES(?,?,?,?) ON CONFLICT(repo,team) DO UPDATE SET org=excluded.org,role=excluded.role",params![org,repo,team,role.code()])?;Ok(())})
    }
    pub fn revoke_user_grant(&mut self, repo: Id, user: Id) -> Result<()> {
        self.mutate("revoke_user_grant", Some(user), Some(repo), None, |tx| {
            ensure!(
                tx.execute(
                    "DELETE FROM user_grants WHERE repo=? AND user=?",
                    params![repo, user]
                )? == 1,
                "no such grant"
            );
            revoke_excess_tokens(tx, user, repo)?;
            Ok(())
        })
    }
    pub fn revoke_team_grant(&mut self, repo: Id, team: Id) -> Result<()> {
        self.mutate("revoke_team_grant", None, Some(repo), None, |tx| {
            let users = {
                let mut query = tx.prepare("SELECT user FROM team_members WHERE team=?")?;
                let users = query
                    .query_map([team], |r| r.get::<_, Id>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                users
            };
            ensure!(
                tx.execute(
                    "DELETE FROM team_grants WHERE repo=? AND team=?",
                    params![repo, team]
                )? == 1,
                "no such grant"
            );
            for user in users {
                revoke_excess_tokens(tx, user, repo)?;
            }
            Ok(())
        })
    }
    pub fn issue_token(
        &mut self,
        user: Id,
        repo: Id,
        scope: Access,
        now: i64,
        expires: i64,
    ) -> Result<IssuedToken> {
        ensure!(now >= 0 && expires > now, "invalid token lifetime");
        let mut random = [0u8; 32];
        getrandom::fill(&mut random)
            .map_err(|_| anyhow::anyhow!("secure random generation failed"))?;
        let mut secret = String::with_capacity(64);
        for byte in random {
            write!(&mut secret, "{byte:02x}")?;
        }
        let digest = Sha256::digest(secret.as_bytes());
        self.mutate("issue_token", Some(user), Some(repo), Some(scope), |tx| {
            ensure!(
                effective(tx, user, repo)? >= scope.code(),
                "insufficient grant for token"
            );
            tx.execute(
                "INSERT INTO tokens(user,repo,scope,digest,issued,expires) VALUES(?,?,?,?,?,?)",
                params![user, repo, scope.code(), digest.as_slice(), now, expires],
            )?;
            let id = tx.last_insert_rowid();
            Ok(IssuedToken {
                id,
                secret: format!("{id}.{secret}"),
            })
        })
    }
    pub fn revoke_token(&mut self, id: Id) -> Result<()> {
        self.mutate("revoke_token", None, None, None, |tx| {
            ensure!(
                tx.execute("UPDATE tokens SET revoked=1 WHERE id=?", [id])? == 1,
                "no such token"
            );
            Ok(())
        })
    }
    /// Caller must pass trusted UTC seconds; no token payload/header is stored in
    /// audit. A valid token never substitutes for a live grant check.
    pub fn authorize(&mut self, token: &str, repo: Id, access: Access, now: i64) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let allowed = Self::authorize_in_tx(&tx, token, repo, access, now)?;
        tx.commit()?;
        Ok(allowed)
    }

    fn authorize_in_tx(
        tx: &Transaction<'_>,
        token: &str,
        repo: Id,
        access: Access,
        now: i64,
    ) -> Result<bool> {
        let mut principal = None;
        let mut allowed = false;
        if token.len() <= 85 {
            if let Some((id, secret)) = token.split_once('.') {
                if let Ok(id) = id.parse::<Id>() {
                    if id > 0
                        && secret.len() == 64
                        && secret
                            .bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                    {
                        type TokenRow = (Id, Id, i64, Vec<u8>, i64, i64, bool);
                        let row:Option<TokenRow>=tx.query_row("SELECT user,repo,scope,digest,issued,expires,revoked FROM tokens WHERE id=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional()?;
                        if let Some((user, bound_repo, scope, digest, issued, expires, revoked)) =
                            row
                        {
                            if bool::from(
                                digest.ct_eq(Sha256::digest(secret.as_bytes()).as_slice()),
                            ) {
                                principal = Some(user);
                                allowed = !revoked
                                    && bound_repo == repo
                                    && now >= issued
                                    && now < expires
                                    && scope >= access.code()
                                    && effective(tx, user, repo)? >= access.code();
                            }
                        }
                    }
                }
            }
        }
        audit(
            tx,
            "authorize",
            principal,
            Some(repo),
            Some(access),
            allowed,
        )?;
        Ok(allowed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_intersect_with_scope_and_current_membership() -> Result<()> {
        let t = tempfile::tempdir()?;
        let path = t.path().join("control.db");
        let mut c = Control::open(&path)?;
        let a = c.create_org("a")?;
        let b = c.create_org("b")?;
        let alice = c.create_user("alice")?;
        let bob = c.create_user("bob")?;
        let team = c.create_team(a, "team")?;
        let repo = c.register_repo(a, "repo")?;
        let sibling = c.register_repo(a, "sibling")?;
        let foreign = c.register_repo(b, "foreign")?;
        c.add_member(a, alice)?;
        c.add_member(b, bob)?;
        assert!(c.issue_token(alice, repo, Access::Read, 10, 20).is_err());
        assert!(c.add_team_member(a, team, bob).is_err());
        assert!(c.grant_user(a, foreign, alice, Access::Admin).is_err());
        assert!(c.grant_team(b, foreign, team, Access::Admin).is_err());
        c.add_team_member(a, team, alice)?;
        c.grant_team(a, repo, team, Access::Write)?;
        c.grant_user(a, sibling, alice, Access::Admin)?;
        assert!(c.issue_token(alice, repo, Access::Admin, 10, 20).is_err());
        let read = c.issue_token(alice, repo, Access::Read, 10, 20)?;
        let write = c.issue_token(alice, repo, Access::Write, 10, 20)?;
        assert!(c.authorize(&read.secret, repo, Access::Read, 10)?);
        assert!(!c.authorize(&read.secret, repo, Access::Write, 10)?);
        assert!(c.authorize(&write.secret, repo, Access::Write, 19)?);
        assert!(!c.authorize(&write.secret, sibling, Access::Read, 19)?);
        assert!(!c.authorize(&write.secret, foreign, Access::Read, 19)?);
        assert!(!c.authorize(&write.secret, repo, Access::Write, 20)?);
        assert!(!c.authorize(&write.secret, repo, Access::Read, 9)?);
        c.grant_user(a, repo, alice, Access::Read)?;
        c.remove_team_member(team, alice)?;
        assert!(c.authorize(&write.secret, repo, Access::Read, 10)?);
        assert!(!c.authorize(&write.secret, repo, Access::Write, 10)?);
        c.revoke_user_grant(repo, alice)?;
        assert!(!c.authorize(&write.secret, repo, Access::Read, 10)?);
        c.grant_user(a, repo, alice, Access::Admin)?;
        c.revoke_token(write.id)?;
        assert!(!c.authorize(&write.secret, repo, Access::Read, 10)?);
        let admin = c.issue_token(alice, repo, Access::Admin, 10, 20)?;
        assert!(c.authorize(&admin.secret, repo, Access::Admin, 10)?);
        drop(c);
        let mut c = Control::open(&path)?;
        assert!(c.authorize(&admin.secret, repo, Access::Admin, 11)?);
        c.disable_user(alice)?;
        assert!(!c.authorize(&admin.secret, repo, Access::Read, 11)?);
        // Reopening preserves state and never stores raw secret.
        let digest: Vec<u8> =
            c.db.query_row("SELECT digest FROM tokens WHERE id=?", [admin.id], |r| {
                r.get(0)
            })?;
        assert_eq!(digest.len(), 32);
        assert!(!c.authorize("malformed private value", repo, Access::Read, 12)?);
        drop(c);
        let bytes = std::fs::read(path)?;
        assert!(!bytes
            .windows(admin.secret.len())
            .any(|w| w == admin.secret.as_bytes()));
        Ok(())
    }
    #[test]
    fn second_connection_observes_grant_downgrade_and_revocation() -> Result<()> {
        let t = tempfile::tempdir()?;
        let path = t.path().join("control.db");
        let mut admin = Control::open(&path)?;
        let org = admin.create_org("org")?;
        let user = admin.create_user("user")?;
        admin.add_member(org, user)?;
        let repo = admin.register_repo(org, "repo")?;
        admin.grant_user(org, repo, user, Access::Admin)?;
        let issued = admin.issue_token(user, repo, Access::Admin, 1, 100)?;
        let mut check = Control::open(&path)?;
        assert!(check.authorize(&issued.secret, repo, Access::Admin, 2)?);
        admin.grant_user(org, repo, user, Access::Read)?;
        assert!(!check.authorize(&issued.secret, repo, Access::Write, 2)?);
        assert!(check.authorize(&issued.secret, repo, Access::Read, 2)?);
        admin.revoke_token(issued.id)?;
        assert!(!check.authorize(&issued.secret, repo, Access::Read, 2)?);
        let audits: i64 = check.db.query_row(
            "SELECT count(*) FROM audit WHERE operation='authorize' AND user=? AND repo=?",
            params![user, repo],
            |r| r.get(0),
        )?;
        assert_eq!(audits, 4);
        Ok(())
    }
    /// SQLite-only fixture, not a Git ref transaction. Rollback, audit
    /// failure and revocation must leave the synthetic intent unchanged.
    #[test]
    fn write_intent_local_transaction_boundaries() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("control.db");
        let mut c = Control::open(&path)?;
        let org = c.create_org("org")?;
        let user = c.create_user("user")?;
        c.add_member(org, user)?;
        let repo = c.register_repo(org, "repo")?;
        c.grant_user(org, repo, user, Access::Write)?;
        let token = c.issue_token(user, repo, Access::Write, 1, 100)?;
        c.db.execute_batch("CREATE TABLE fixture_intent (tip INTEGER NOT NULL); INSERT INTO fixture_intent VALUES(1)")?;
        let mut peer = Control::open(&path)?;
        peer.db.busy_timeout(std::time::Duration::ZERO)?;
        let mut attempt = |c: &mut Control, old: i64, new: i64, commit: bool| -> Result<bool> {
            let tx =
                c.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !Control::authorize_in_tx(&tx, &token.secret, repo, Access::Write, 2)? {
                tx.commit()?;
                return Ok(false);
            }
            let err = peer.revoke_token(token.id).unwrap_err();
            assert_eq!(
                err.downcast_ref::<rusqlite::Error>()
                    .and_then(|e| e.sqlite_error_code()),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
            let matched = tx.execute(
                "UPDATE fixture_intent SET tip=? WHERE tip=?",
                params![new, old],
            )? == 1;
            if commit {
                tx.commit()?
            }
            Ok(matched)
        };
        assert!(attempt(&mut c, 1, 2, false)?); // rollback
        c.db.execute_batch("CREATE TRIGGER fixture_deny BEFORE INSERT ON audit BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
        assert!(attempt(&mut c, 1, 2, true).is_err());
        c.db.execute_batch("DROP TRIGGER fixture_deny")?;
        assert!(attempt(&mut c, 1, 2, true)?);
        drop(c);
        let mut c = Control::open(&path)?;
        assert!(!attempt(&mut c, 1, 2, true)?); // ACK lost, stale retry after reopen
        c.revoke_token(token.id)?;
        assert!(!attempt(&mut c, 2, 3, true)?);
        assert_eq!(
            c.db.query_row("SELECT tip FROM fixture_intent", [], |r| r.get::<_, i64>(0))?,
            2
        );
        Ok(())
    }
    #[test]
    fn foreign_database_refused_without_modifying_bytes() -> Result<()> {
        let t = tempfile::tempdir()?;
        let path = t.path().join("foreign.db");
        let foreign = Connection::open(&path)?;
        foreign.pragma_update(None, "journal_mode", "DELETE")?;
        foreign.execute_batch(
            "CREATE TABLE foreign_data(value TEXT); INSERT INTO foreign_data VALUES('preserve');",
        )?;
        drop(foreign);
        let before = std::fs::read(&path)?;
        assert!(Control::open(&path).is_err());
        assert_eq!(std::fs::read(&path)?, before);
        let reopened = Connection::open(&path)?;
        assert_eq!(
            reopened.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))?,
            "delete"
        );
        assert_eq!(
            reopened.query_row("SELECT value FROM foreign_data", [], |r| r
                .get::<_, String>(0))?,
            "preserve"
        );
        Ok(())
    }
    #[test]
    fn explicit_revocation_does_not_resurrect_excess_tokens() -> Result<()> {
        let mut c = Control::open(":memory:")?;
        let org = c.create_org("org")?;
        let user = c.create_user("user")?;
        let repo = c.register_repo(org, "repo")?;
        let team = c.create_team(org, "team")?;
        c.add_member(org, user)?;
        c.add_team_member(org, team, user)?;
        c.grant_user(org, repo, user, Access::Admin)?;
        c.grant_team(org, repo, team, Access::Read)?;
        let read = c.issue_token(user, repo, Access::Read, 1, 10)?;
        let write = c.issue_token(user, repo, Access::Write, 1, 10)?;
        c.revoke_user_grant(repo, user)?;
        assert!(c.authorize(&read.secret, repo, Access::Read, 2)?); // independent grant
        assert!(!c.authorize(&write.secret, repo, Access::Read, 2)?); // excess scope revoked
        c.grant_user(org, repo, user, Access::Admin)?;
        assert!(!c.authorize(&write.secret, repo, Access::Write, 2)?); // cannot resurrect
        c.revoke_team_grant(repo, team)?;
        assert!(c.authorize(&read.secret, repo, Access::Read, 2)?); // direct grant survives
        c.revoke_user_grant(repo, user)?;
        c.grant_team(org, repo, team, Access::Read)?;
        assert!(!c.authorize(&read.secret, repo, Access::Read, 2)?);
        let fresh = c.issue_token(user, repo, Access::Read, 1, 10)?;
        c.revoke_team_grant(repo, team)?;
        c.grant_team(org, repo, team, Access::Read)?;
        assert!(!c.authorize(&fresh.secret, repo, Access::Read, 2)?);
        Ok(())
    }

    #[test]
    fn failed_mutation_rolls_back_and_unknown_version_refused() -> Result<()> {
        let t = tempfile::tempdir()?;
        let mut c = Control::open(t.path().join("control.db"))?;
        c.create_org("one")?;
        let before: i64 =
            c.db.query_row("SELECT COUNT(*) FROM audit", [], |r| r.get(0))?;
        assert!(c.create_org("one").is_err());
        assert!(c.register_repo(999, "not-created").is_err());
        // Trigger a failure *after* the mutation. Both rows must be rolled back.
        c.db.execute_batch("CREATE TRIGGER reject_audit BEFORE INSERT ON audit BEGIN SELECT RAISE(ABORT,'injected'); END;")?;
        assert!(c.create_org("two").is_err());
        assert_eq!(
            c.db.query_row("SELECT COUNT(*) FROM orgs", [], |r| r.get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            c.db.query_row("SELECT COUNT(*) FROM audit", [], |r| r.get::<_, i64>(0))?,
            before
        );
        c.db.execute_batch("DROP TRIGGER reject_audit; PRAGMA user_version=999;")?;
        drop(c);
        assert!(Control::open(t.path().join("control.db")).is_err());
        Ok(())
    }
    #[test]
    fn membership_removal_cascades_and_tenant_names_are_scoped() -> Result<()> {
        let mut c = Control::open(":memory:")?;
        let a = c.create_org("a")?;
        let b = c.create_org("b")?;
        let user = c.create_user("u")?;
        let r = c.register_repo(a, "same")?;
        assert_ne!(r, c.register_repo(b, "same")?);
        assert!(c.register_repo(a, "same").is_err());
        let team = c.create_team(a, "dev")?;
        c.add_member(a, user)?;
        c.add_team_member(a, team, user)?;
        c.grant_team(a, r, team, Access::Read)?;
        c.grant_user(a, r, user, Access::Write)?;
        let token = c.issue_token(user, r, Access::Write, 1, 10)?;
        c.remove_member(a, user)?;
        assert!(!c.authorize(&token.secret, r, Access::Read, 2)?);
        c.add_member(a, user)?;
        assert!(!c.authorize(&token.secret, r, Access::Read, 2)?);
        c.grant_user(a, r, user, Access::Write)?;
        assert!(!c.authorize(&token.secret, r, Access::Read, 2)?); // old token stays revoked
        Ok(())
    }
}

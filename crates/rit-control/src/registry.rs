//! Operator-local repository binding metadata. Filesystem effects belong to
//! rit-host; authorization remains in the common Control policy.
use super::*;

pub(super) const V2: &str = r#"
CREATE TABLE managed_root(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
 path TEXT NOT NULL, marker BLOB NOT NULL UNIQUE CHECK(length(marker)=32));
CREATE TABLE repo_bindings(repo INTEGER PRIMARY KEY REFERENCES repos(id),
 marker BLOB NOT NULL UNIQUE CHECK(length(marker)=32),
 active INTEGER NOT NULL DEFAULT 0 CHECK(active IN (0,1)));
PRAGMA user_version=2;
"#;

/// Persistent immutable repository identity; marker is not an auth secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub repo: Id,
    pub marker: [u8; 32],
    pub active: bool,
}

/// Registered metadata only; never includes marker, filesystem path or token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedRepoInfo {
    pub id: Id,
    pub org_id: Id,
    pub org_name: String,
    pub name: String,
    pub active: bool,
}

fn binding(row: &rusqlite::Row<'_>) -> rusqlite::Result<Binding> {
    Ok(Binding {
        repo: row.get(0)?,
        marker: row.get(1)?,
        active: row.get(2)?,
    })
}

fn verify_root(db: &Connection, path: &str) -> Result<[u8; 32]> {
    let bound: Option<(String, [u8; 32])> = db
        .query_row(
            "SELECT path,marker FROM managed_root WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (bound, marker) = bound.ok_or_else(|| anyhow::anyhow!("managed root not bound"))?;
    ensure!(bound == path, "managed root differs");
    Ok(marker)
}

impl Control {
    /// Binds exactly one canonical root path to the database. Caller is the
    /// trusted operator; changing the root requires a separate migration.
    pub fn bind_managed_root(&mut self, path: &str) -> Result<[u8; 32]> {
        ensure!(!path.is_empty(), "managed root required");
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut new_marker = [0; 32];
        getrandom::fill(&mut new_marker)
            .map_err(|_| anyhow::anyhow!("secure marker generation failed"))?;
        if tx.execute("INSERT INTO managed_root(singleton,path,marker) VALUES(1,?,?) ON CONFLICT(singleton) DO NOTHING",params![path,new_marker.as_slice()])?==1 {
            audit(&tx,"bind_managed_root",None,None,None,true)?;
        }
        let marker = verify_root(&tx, path)?;
        tx.commit()?;
        Ok(marker)
    }
    pub fn require_managed_root(&self, path: &str) -> Result<[u8; 32]> {
        verify_root(&self.db, path)
    }

    /// Atomically reserve a new immutable repository ID and pending binding.
    /// Repeated calls for the same org/name return the exact prior binding.
    /// Legacy metadata without a binding is never silently adopted.
    pub fn reserve_managed_repo(&mut self, root: &str, org: Id, value: &str) -> Result<Binding> {
        name(value)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_root(&tx, root)?;
        let previous: Option<Id> = tx
            .query_row(
                "SELECT id FROM repos WHERE org=? AND name=?",
                params![org, value],
                |r| r.get(0),
            )
            .optional()?;
        let result = if let Some(id) = previous {
            tx.query_row(
                "SELECT repo,marker,active FROM repo_bindings WHERE repo=?",
                [id],
                binding,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("legacy repository metadata cannot be adopted"))?
        } else {
            let mut marker = [0; 32];
            getrandom::fill(&mut marker)
                .map_err(|_| anyhow::anyhow!("secure marker generation failed"))?;
            tx.execute(
                "INSERT INTO repos(org,name) VALUES(?,?)",
                params![org, value],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO repo_bindings(repo,marker) VALUES(?,?)",
                params![id, marker.as_slice()],
            )?;
            audit(&tx, "reserve_managed_repo", None, Some(id), None, true)?;
            Binding {
                repo: id,
                marker,
                active: false,
            }
        };
        tx.commit()?;
        Ok(result)
    }

    pub fn managed_binding(&self, root: &str, id: Id) -> Result<Option<Binding>> {
        verify_root(&self.db, root)?;
        Ok(self
            .db
            .query_row(
                "SELECT repo,marker,active FROM repo_bindings WHERE repo=?",
                [id],
                binding,
            )
            .optional()?)
    }
    /// List only registry-bound rows. Legacy/unbound metadata is excluded.
    pub fn managed_repos(&self, root: &str) -> Result<Vec<ManagedRepoInfo>> {
        verify_root(&self.db, root)?;
        let mut stmt=self.db.prepare("SELECT r.id,o.id,o.name,r.name,b.active FROM repo_bindings b JOIN repos r ON r.id=b.repo JOIN orgs o ON o.id=r.org ORDER BY o.name,r.name,r.id")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ManagedRepoInfo {
                    id: r.get(0)?,
                    org_id: r.get(1)?,
                    org_name: r.get(2)?,
                    name: r.get(3)?,
                    active: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
    pub fn pending_managed_repos(&self, root: &str) -> Result<Vec<Binding>> {
        verify_root(&self.db, root)?;
        let mut stmt = self
            .db
            .prepare("SELECT repo,marker,active FROM repo_bindings WHERE active=0 ORDER BY repo")?;
        let rows = stmt
            .query_map([], binding)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Called by the trusted filesystem adapter *after* syncing the exact
    /// matching published repository. Checked marker and one-way activation
    /// make concurrent/repeated activation idempotent.
    pub fn activate_managed_repo(&mut self, root: &str, id: Id, marker: &[u8; 32]) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_root(&tx, root)?;
        let record = tx.query_row(
            "SELECT repo,marker,active FROM repo_bindings WHERE repo=?",
            [id],
            binding,
        )?;
        ensure!(&record.marker == marker, "binding marker mismatch");
        if !record.active {
            ensure!(
                tx.execute(
                    "UPDATE repo_bindings SET active=1 WHERE repo=? AND marker=? AND active=0",
                    params![id, marker.as_slice()]
                )? == 1,
                "binding changed"
            );
            audit(&tx, "activate_managed_repo", None, Some(id), None, true)?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migrate_v1_without_adopting_legacy() -> Result<()> {
        let t = tempfile::tempdir()?;
        let path = t.path().join("control.db");
        let v1 = Connection::open(&path)?;
        v1.execute_batch(V1)?;
        v1.execute_batch("INSERT INTO orgs(id,name) VALUES(1,'org'); INSERT INTO repos(id,org,name) VALUES(42,1,'legacy');")?;
        drop(v1);
        let mut c = Control::open(path)?;
        c.bind_managed_root("/trusted/root")?;
        assert!(c.bind_managed_root("/other/root").is_err());
        assert!(c
            .reserve_managed_repo("/trusted/root", 1, "legacy")
            .is_err());
        assert!(c.managed_binding("/trusted/root", 42)?.is_none());
        let b = c.reserve_managed_repo("/trusted/root", 1, "fresh")?;
        assert_eq!(b, c.reserve_managed_repo("/trusted/root", 1, "fresh")?);
        assert!(!b.active);
        assert!(c
            .activate_managed_repo("/trusted/root", b.repo, &[0; 32])
            .is_err());
        c.activate_managed_repo("/trusted/root", b.repo, &b.marker)?;
        c.activate_managed_repo("/trusted/root", b.repo, &b.marker)?;
        assert!(c.managed_binding("/trusted/root", b.repo)?.unwrap().active);
        assert!(c.pending_managed_repos("/trusted/root")?.is_empty());
        Ok(())
    }
}

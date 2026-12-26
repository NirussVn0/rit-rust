#[path = "../policy_cli.rs"]
mod policy_cli;
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rit_host::Host;
use rit_ui::{Row, View};
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    name = "rithost",
    version,
    about = "Local bare repository hosting management (experimental)"
)]
struct Args {
    /// Existing dedicated directory, not a remote URL.
    #[arg(long)]
    root: PathBuf,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Create {
        name: String,
    },
    /// Import one supported local branch into a new managed bare repository.
    Import {
        name: String,
        source: PathBuf,
    },
    /// Write a verified single-branch bare snapshot to a new directory.
    Export {
        name: String,
        destination: PathBuf,
    },
    /// Serve one immutable branch snapshot, loopback only, token required.
    Serve {
        name: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Authoritative managed repository registry (dedicated local root).
    Managed {
        #[arg(long)]
        database: PathBuf,
        #[command(subcommand)]
        operation: ManagedCommand,
    },
    /// Local operator-only policy database. Used by managed serving, not legacy snapshot serving.
    Policy {
        #[arg(long)]
        database: PathBuf,
        #[command(subcommand)]
        operation: policy_cli::PolicyCommand,
    },
    List,
    Inspect {
        name: String,
    },
    /// Browse registered repositories, read-only; no network server is started.
    Tui,
}
#[derive(Subcommand)]
enum ManagedCommand {
    Init,
    Create {
        #[arg(long)]
        org: i64,
        name: String,
    },
    Recover,
    /// Read-only registered metadata and marker health; no recovery is triggered.
    List,
    Tui,
    Inspect {
        id: i64,
    },
    /// Local operator: verify bounded objects reachable from the current HEAD.
    VerifyHeads {
        #[arg(required = true, num_args = 1..=8)]
        ids: Vec<i64>,
    },
    /// Verify a single explicitly named local branch, independently of HEAD.
    VerifyBranch {
        id: i64,
        branch: String,
        /// Require this exact lowercase SHA-1 before checking the branch closure.
        #[arg(long)]
        expect_tip: Option<String>,
        /// Require this exact commit to be the tip or one of its ancestors.
        #[arg(long)]
        contains_commit: Option<String>,
    },
    /// Compare two named tips in one registered repository, without changing refs.
    CompareBranches {
        id: i64,
        base: String,
        candidate: String,
    },
    VerifyHead {
        id: i64,
    },
    Serve {
        id: i64,
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long, requires = "tls_key")]
        tls_cert: Option<PathBuf>,
        #[arg(long, requires = "tls_cert")]
        tls_key: Option<PathBuf>,
    },
    /// Read-only MCP stdio requiring a live scoped repository token.
    Mcp {
        id: i64,
    },
}
fn managed(root: &std::path::Path, db: &std::path::Path, op: ManagedCommand) -> Result<()> {
    use rit_host::registry::ManagedHost;
    match op {
        ManagedCommand::Init => {
            ManagedHost::open(db, root)?;
            println!("Managed root initialized");
        }
        ManagedCommand::Create { org, name } => {
            let mut managed = ManagedHost::open(db, root)?;
            println!("{}", managed.create(org, &name)?);
        }
        ManagedCommand::Recover => {
            let mut managed = ManagedHost::open_existing(db, root)?;
            for id in managed.recover()? {
                println!("{id}");
            }
        }
        ManagedCommand::List => {
            let managed = ManagedHost::open_existing(db, root)?;
            for row in managed.list()? {
                println!(
                    "{}\t{}/{}\t{}\t{}",
                    row.repo.id,
                    row.repo.org_name,
                    row.repo.name,
                    if row.repo.active { "active" } else { "pending" },
                    row.health
                );
            }
        }
        ManagedCommand::Tui => {
            let managed = ManagedHost::open_existing(db, root)?;
            let rows=managed.list()?.into_iter().map(|row| Row{
                path:format!("{}/{} [{}]",row.repo.org_name,row.repo.name,row.repo.id),
                badge:if row.repo.active{"active".into()}else{"pending".into()},
                detail:format!("Immutable repository ID: {}\nOrganization ID: {}\nMarker/metadata health: {}\nPack integrity not scanned",row.repo.id,row.repo.org_id,row.health)
            }).collect();
            rit_ui::run(View {
                title: "rithost · managed registry (read-only)".into(),
                rows,
            })?;
        }
        ManagedCommand::Inspect { id } => {
            let managed = ManagedHost::open_existing(db, root)?;
            println!("{}", managed.repo_path(id)?.display());
        }
        ManagedCommand::VerifyHeads { mut ids } => {
            anyhow::ensure!(
                ids.len() <= 8 && ids.iter().all(|id| *id > 0),
                "expected 1 to 8 positive repository IDs"
            );
            ids.sort_unstable();
            anyhow::ensure!(
                ids.windows(2).all(|w| w[0] != w[1]),
                "duplicate repository ID"
            );
            let managed = ManagedHost::open_existing(db, root)?;
            let mut all_ok = true;
            for id in ids {
                let row = (|| -> Result<String> {
                    let Ok(identity) = managed.repo_identity(id) else {
                        return Ok("unavailable".into());
                    };
                    let repo = rit_core::Repository::open(&identity.0)?;
                    anyhow::ensure!(repo.work_dir.is_none(), "not bare");
                    let branch = repo.head_ref()?;
                    let tip = repo.read_ref(&branch)?;
                    let status = if let Some(oid) = &tip {
                        let objects = repo.reachable_bounded(oid, 512, 8 << 20)?;
                        format!("verified {oid} {}", objects.len())
                    } else {
                        "empty".to_owned()
                    };
                    anyhow::ensure!(
                        managed.repo_identity(id)? == identity
                            && repo.head_ref()? == branch
                            && repo.read_ref(&branch)? == tip,
                        "changed"
                    );
                    Ok(status)
                })()
                .unwrap_or_else(|_| "unverified".into());
                all_ok &= row.starts_with("verified ");
                println!("{id} {row}");
            }
            anyhow::ensure!(all_ok, "not all requested heads verified");
        }
        ManagedCommand::VerifyBranch {
            id,
            branch,
            expect_tip,
            contains_commit,
        } => {
            // No raw paths, refs, objects, or storage errors in operator output.
            anyhow::ensure!(id > 0 && branch.len() <= 255, "invalid selection");
            let checked = (|| -> anyhow::Result<_> {
                let managed = ManagedHost::open_existing(db, root)?;
                let identity = managed.repo_identity(id)?;
                let repo = rit_core::Repository::open(&identity.0)?;
                anyhow::ensure!(repo.work_dir.is_none(), "expected bare repository");
                let tip = repo.read_ref(&branch)?.context("missing branch")?;
                anyhow::ensure!(
                    expect_tip.as_ref().is_none_or(|expected| expected == &tip),
                    "unexpected tip"
                );
                let objects = repo.reachable_bounded(&tip, 512, 8 << 20)?;
                if let Some(expected) = contains_commit {
                    anyhow::ensure!(
                        objects.contains(&expected)
                            && repo.read_verified(&expected)?.kind == "commit",
                        "commit not in verified history"
                    );
                }
                let count = objects.len();
                anyhow::ensure!(
                    managed.repo_identity(id)? == identity
                        && repo.read_ref(&branch)?.as_deref() == Some(&tip),
                    "identity or ref changed"
                );
                Ok((tip, count))
            })();
            let (tip, count) = checked.map_err(|_| anyhow::anyhow!("branch not verified"))?;
            println!("{id} verified {tip} {count}");
        }
        ManagedCommand::CompareBranches {
            id,
            base,
            candidate,
        } => {
            anyhow::ensure!(
                id > 0 && base.len() <= 255 && candidate.len() <= 255,
                "invalid selection"
            );
            let checked = (|| -> anyhow::Result<_> {
                let managed = ManagedHost::open_existing(db, root)?;
                let identity = managed.repo_identity(id)?;
                let repo = rit_core::Repository::open(&identity.0)?;
                anyhow::ensure!(repo.work_dir.is_none(), "expected bare repository");
                let a = repo.read_ref(&base)?.context("missing base")?;
                let b = repo.read_ref(&candidate)?.context("missing candidate")?;
                let left = repo.reachable_bounded(&a, 512, 8 << 20)?;
                let relation = if a == b {
                    "equal"
                } else {
                    let right = repo.reachable_bounded(&b, 512, 8 << 20)?;
                    if right.contains(&a) {
                        "fast-forward"
                    } else if left.contains(&b) {
                        "rewind"
                    } else {
                        "neither-ancestor"
                    }
                };
                anyhow::ensure!(
                    managed.repo_identity(id)? == identity
                        && repo.read_ref(&base)?.as_ref() == Some(&a)
                        && repo.read_ref(&candidate)?.as_ref() == Some(&b),
                    "selection changed"
                );
                Ok((a, b, relation))
            })();
            let (a, b, relation) = checked.map_err(|_| anyhow::anyhow!("branches not verified"))?;
            println!("{id} {relation} {a} {b}");
        }
        ManagedCommand::VerifyHead { id } => {
            let managed = ManagedHost::open_existing(db, root)?;
            let identity = managed.repo_identity(id)?;
            let repo = rit_core::Repository::open(&identity.0)?;
            anyhow::ensure!(
                repo.work_dir.is_none(),
                "expected registered bare repository"
            );
            let branch = repo.head_ref()?;
            let tip = repo
                .read_ref(&branch)?
                .context("no current tip to verify")?;
            let objects = repo.reachable_bounded(&tip, 4096, 64 << 20)?;
            anyhow::ensure!(
                managed.repo_identity(id)? == identity
                    && repo.head_ref()? == branch
                    && repo.read_ref(&branch)?.as_deref() == Some(&tip),
                "registered identity or HEAD changed; retry"
            );
            println!("verified HEAD {tip} ({} reachable objects)", objects.len());
        }
        ManagedCommand::Serve {
            id,
            port,
            tls_cert,
            tls_key,
        } => match (tls_cert, tls_key) {
            (Some(cert), Some(key)) => {
                rit_host::http::serve_https_scoped(db, root, id, port, &cert, &key, |address| {
                    println!("https://{address}/registered/{id}.git");
                    let _ = io::stdout().flush();
                })?;
            }
            (None, None) => rit_host::http::serve_scoped(db, root, id, port, |address| {
                println!("http://{address}/registered/{id}.git");
                let _ = io::stdout().flush();
            })?,
            _ => anyhow::bail!("HTTPS requires both --tls-cert and --tls-key"),
        },
        ManagedCommand::Mcp { id } => rit_suite::mcp::run_host(db, root, id)?,
    }
    Ok(())
}
fn main() -> Result<()> {
    let args = Args::parse();
    let command = match args.command {
        Command::Managed {
            database,
            operation,
        } => return managed(&args.root, &database, operation),
        Command::Policy {
            database,
            operation,
        } => return policy_cli::run(&database, operation),
        other => other,
    };
    let host = Host::open(&args.root)?;
    match command {
        Command::Create { name } => println!("{}", host.create(&name)?.display()),
        Command::Import { name, source } => {
            println!("{}", host.import_branch(&name, &source)?.display())
        }
        Command::Export { name, destination } => host.export_branch(&name, &destination)?,
        Command::Serve { name, port } => {
            let token=env::var("RITHOST_TOKEN").context("Set RITHOST_TOKEN (32–128 visible ASCII characters) before starting the loopback service")?;
            rit_host::http::serve(&host, &name, port, &token, |address| {
                println!("http://{address}/{name}.git");
                let _ = io::stdout().flush();
            })?;
        }
        Command::Policy { .. } | Command::Managed { .. } => unreachable!(),
        Command::List => {
            for name in host.list()? {
                println!("{name}");
            }
        }
        Command::Inspect { name } => {
            let (branch, tip) = host.inspect(&name)?;
            println!("{name}\t{branch}\t{}", tip.as_deref().unwrap_or("(unborn)"));
        }
        Command::Tui => {
            let mut rows = Vec::new();
            for name in host.list()? {
                let (badge, detail) = match host.inspect(&name) {
                    Ok((branch, tip)) => (
                        "repo".to_owned(),
                        format!("{branch}\n{}", tip.as_deref().unwrap_or("(unborn)")),
                    ),
                    Err(err) => ("error".to_owned(), err.to_string()),
                };
                rows.push(Row {
                    path: name,
                    badge,
                    detail,
                });
            }
            rit_ui::run(View {
                title: "rithost · local repositories".into(),
                rows,
            })?;
        }
    }
    Ok(())
}

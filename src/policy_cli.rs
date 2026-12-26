//! Explicit operator-local policy tooling; not connected to the snapshot server.
use anyhow::{ensure, Context, Result};
use clap::{Subcommand, ValueEnum};
use rit_control::{Access, Control};
use std::{
    env,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, ValueEnum)]
pub enum Role {
    Read,
    Write,
    Admin,
}
impl From<Role> for Access {
    fn from(role: Role) -> Self {
        match role {
            Role::Read => Self::Read,
            Role::Write => Self::Write,
            Role::Admin => Self::Admin,
        }
    }
}
#[derive(Subcommand)]
pub enum PolicyCommand {
    Init,
    Org {
        name: String,
    },
    User {
        name: String,
    },
    MemberAdd {
        org: i64,
        user: i64,
    },
    MemberRemove {
        org: i64,
        user: i64,
    },
    DisableUser {
        user: i64,
    },
    Team {
        org: i64,
        name: String,
    },
    TeamAdd {
        org: i64,
        team: i64,
        user: i64,
    },
    TeamRemove {
        team: i64,
        user: i64,
    },
    /// Register policy metadata only, not a Git repository or filesystem mapping.
    Register {
        org: i64,
        name: String,
    },
    GrantUser {
        org: i64,
        repo: i64,
        user: i64,
        role: Role,
    },
    GrantTeam {
        org: i64,
        repo: i64,
        team: i64,
        role: Role,
    },
    RevokeUserGrant {
        repo: i64,
        user: i64,
    },
    RevokeTeamGrant {
        repo: i64,
        team: i64,
    },
    /// Issue one token to stdout once; keep it out of logs and repositories.
    IssueToken {
        user: i64,
        repo: i64,
        scope: Role,
        #[arg(long, default_value_t = 3600)]
        ttl_seconds: i64,
    },
    RevokeToken {
        id: i64,
    },
    /// Check local policy using the RIT_POLICY_TOKEN environment variable.
    CheckToken {
        repo: i64,
        access: Role,
    },
}
fn now() -> Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )?)
}

pub fn run(db: &Path, command: PolicyCommand) -> Result<()> {
    let mut c = Control::open(db)?;
    match command {
        PolicyCommand::Init => {
            println!("Local policy database initialized; HTTP server not connected")
        }
        PolicyCommand::Org { name } => println!("{}", c.create_org(&name)?),
        PolicyCommand::User { name } => println!("{}", c.create_user(&name)?),
        PolicyCommand::MemberAdd { org, user } => c.add_member(org, user)?,
        PolicyCommand::MemberRemove { org, user } => c.remove_member(org, user)?,
        PolicyCommand::DisableUser { user } => c.disable_user(user)?,
        PolicyCommand::Team { org, name } => println!("{}", c.create_team(org, &name)?),
        PolicyCommand::TeamAdd { org, team, user } => c.add_team_member(org, team, user)?,
        PolicyCommand::TeamRemove { team, user } => c.remove_team_member(team, user)?,
        PolicyCommand::Register { org, name } => println!("{}", c.register_repo(org, &name)?),
        PolicyCommand::GrantUser {
            org,
            repo,
            user,
            role,
        } => c.grant_user(org, repo, user, role.into())?,
        PolicyCommand::GrantTeam {
            org,
            repo,
            team,
            role,
        } => c.grant_team(org, repo, team, role.into())?,
        PolicyCommand::RevokeUserGrant { repo, user } => c.revoke_user_grant(repo, user)?,
        PolicyCommand::RevokeTeamGrant { repo, team } => c.revoke_team_grant(repo, team)?,
        PolicyCommand::IssueToken {
            user,
            repo,
            scope,
            ttl_seconds,
        } => {
            ensure!(
                (1..=86400 * 30).contains(&ttl_seconds),
                "token TTL must be 1 second to 30 days"
            );
            let time = now()?;
            let issued = c.issue_token(
                user,
                repo,
                scope.into(),
                time,
                time.checked_add(ttl_seconds).context("expiry overflow")?,
            )?;
            // The secret is printed only as the explicit command's local result;
            // it must never be included in application logs or audit output.
            println!("{}", issued.secret);
        }
        PolicyCommand::RevokeToken { id } => c.revoke_token(id)?,
        PolicyCommand::CheckToken { repo, access } => {
            let token = env::var("RIT_POLICY_TOKEN").context("Set RIT_POLICY_TOKEN")?;
            ensure!(c.authorize(&token, repo, access.into(), now()?)?, "denied");
            println!("allowed");
        }
    }
    Ok(())
}

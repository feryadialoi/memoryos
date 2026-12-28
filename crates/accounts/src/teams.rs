//! Teams, their members and invites. See specs/teams.md and docs/adr/0012-teams.md.
//!
//! Every change locks the team's row first, so two changes at once cannot leave it without an owner
//! or over a limit.

use std::time::Duration;

use chrono::{DateTime, Utc};
use memoryos_core::Scope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgConnection, Postgres, Transaction};
use uuid::Uuid;

use crate::{clip, one_changed, secret, token, Accounts, Error, Result, MAX_NAME_CHARS};

const TEAM_TENANT_PREFIX: &str = "t_";
const TEAM_SPACE_PREFIX: &str = "team.";
const INVITE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
const MAX_TEAMS_PER_USER: i64 = 50;
/// Each team has a memory of its own, so without this a person could have 50 times the room of one.
const MAX_OWNED_TEAMS: i64 = 5;
const MAX_MEMBERS: i64 = 200;
const MAX_OPEN_INVITES: i64 = 50;
const OWNERS_ONLY: &str = "only an owner of the team can do this";
const ADMINS_ONLY: &str = "only an owner or admin of the team can do this";
const LAST_OWNER: &str =
    "a team needs an owner: make someone else an owner first, or delete the team";

pub fn is_team_tenant(tenant: &str) -> bool {
    tenant.starts_with(TEAM_TENANT_PREFIX)
}

/// `shared:team.<anything>`: in a person's memory these names stand for teams.
pub fn is_team_scope(scope: &Scope) -> bool {
    matches!(scope, Scope::Shared(name) if name.starts_with(TEAM_SPACE_PREFIX))
}

/// Lowest first, so a comparison asks for at least a role.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::Type,
)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Role {
    Member,
    Admin,
    Owner,
}

/// One person in one team.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Membership {
    pub team_id: Uuid,
    pub slug: String,
    pub name: String,
    pub role: Role,
}

impl Membership {
    pub fn tenant(&self) -> String {
        team_tenant(self.team_id)
    }

    pub fn scope(&self) -> Scope {
        Scope::shared(format!("{TEAM_SPACE_PREFIX}{}", self.slug))
    }
}

fn team_tenant(team: Uuid) -> String {
    format!("{TEAM_TENANT_PREFIX}{}", team.simple())
}

#[derive(Debug, Serialize, FromRow)]
pub struct Team {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct TeamMember {
    pub user_id: Uuid,
    pub display_name: String,
    pub email: String,
    pub role: Role,
    pub joined_at: DateTime<Utc>,
}

/// An open invite. The link itself is shown only once, when it is made.
#[derive(Debug, Serialize, FromRow)]
pub struct Invite {
    pub id: Uuid,
    pub role: Role,
    pub invited_by: String,
    pub expires_at: DateTime<Utc>,
}

/// What a member sees of their team.
#[derive(Debug, Serialize)]
pub struct TeamPage {
    #[serde(flatten)]
    pub team: Team,
    pub role: Role,
    pub members: Vec<TeamMember>,
    /// Empty for a member who may not invite.
    pub invites: Vec<Invite>,
}

/// What the holder of an invite sees before accepting.
#[derive(Debug, Serialize, FromRow)]
pub struct InviteLook {
    pub slug: String,
    pub name: String,
    pub role: Role,
    pub invited_by: String,
    /// Already in the team, so there is nothing to accept.
    pub joined: bool,
}

/// A team whose row is locked, and the role in it of the person who asks.
struct Locked {
    team: Team,
    role: Role,
}

impl Locked {
    fn needs(&self, role: Role) -> Result<()> {
        if self.role >= role {
            return Ok(());
        }
        Err(Error::NotAllowed(if role == Role::Owner {
            OWNERS_ONLY
        } else {
            ADMINS_ONLY
        }))
    }
}

/// `NotFound` when the team does not exist or `user` is not in it.
async fn lock(tx: &mut PgConnection, slug: &str, user: Uuid) -> Result<Locked> {
    let team: Team =
        sqlx::query_as("SELECT id, slug, name, created_at FROM teams WHERE slug = $1 FOR UPDATE")
            .bind(slug)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
    // After the lock, so the role cannot change until this transaction ends.
    let role = role_of(tx, team.id, user).await?.ok_or(Error::NotFound)?;
    Ok(Locked { team, role })
}

async fn role_of(tx: &mut PgConnection, team: Uuid, user: Uuid) -> Result<Option<Role>> {
    Ok(
        sqlx::query_scalar("SELECT role FROM team_members WHERE team_id = $1 AND user_id = $2")
            .bind(team)
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?,
    )
}

/// Refuses when `user` is the only owner.
async fn keep_an_owner(tx: &mut PgConnection, team: Uuid, user: Uuid) -> Result<()> {
    let another: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM team_members \
         WHERE team_id = $1 AND user_id <> $2 AND role = 'owner')",
    )
    .bind(team)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if another {
        Ok(())
    } else {
        Err(Error::NotAllowed(LAST_OWNER))
    }
}

/// Refuses a deletion of `user` that would leave a team without an owner, and records the leaving in
/// the others. The rows themselves go with the user.
pub(crate) async fn leave_all(tx: &mut PgConnection, user: Uuid) -> Result<()> {
    lock_person(tx, user).await?;
    let teams: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT t.id, t.name FROM teams t JOIN team_members m ON m.team_id = t.id \
         WHERE m.user_id = $1 ORDER BY t.id FOR UPDATE OF t",
    )
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    for (team, name) in teams {
        if role_of(tx, team, user).await? == Some(Role::Owner)
            && keep_an_owner(tx, team, user).await.is_err()
        {
            return Err(Error::InvalidInput(format!(
                "you are the only owner of the team {name}: make someone else an owner first, or \
                 delete the team"
            )));
        }
        audit(tx, team, user, "team.leave", Some(user), json!({})).await?;
    }
    Ok(())
}

/// As the owner of the table, in the team's own log.
async fn audit(
    tx: &mut PgConnection,
    team: Uuid,
    actor: Uuid,
    action: &str,
    target: Option<Uuid>,
    detail: Value,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_events (id, tenant, actor, action, target_id, detail) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(team_tenant(team))
    .bind(format!("user:{actor}"))
    .bind(action)
    .bind(target)
    .bind(detail)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn require_room(
    tx: &mut PgConnection,
    count: &'static str,
    of: Uuid,
    limit: i64,
    problem: &str,
) -> Result<()> {
    let held: i64 = sqlx::query_scalar(count)
        .bind(of)
        .fetch_one(&mut *tx)
        .await?;
    if held < limit {
        Ok(())
    } else {
        Err(Error::InvalidInput(problem.to_owned()))
    }
}

/// Taken before any team's row, by whatever changes how many teams a person is in or owns.
async fn lock_person(tx: &mut PgConnection, user: Uuid) -> Result<()> {
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

async fn require_room_for_a_team(tx: &mut PgConnection, user: Uuid) -> Result<()> {
    lock_person(tx, user).await?;
    require_room(
        tx,
        "SELECT count(*) FROM team_members WHERE user_id = $1",
        user,
        MAX_TEAMS_PER_USER,
        "you are already in 50 teams, which is the most one person can be in",
    )
    .await
}

async fn require_few_owned(tx: &mut PgConnection, user: Uuid, problem: &'static str) -> Result<()> {
    require_room(
        tx,
        "SELECT count(*) FROM team_members WHERE user_id = $1 AND role = 'owner'",
        user,
        MAX_OWNED_TEAMS,
        problem,
    )
    .await
}

/// 2 to 40 lowercase letters, digits and single dashes between them.
fn is_slug(text: &str) -> bool {
    (2..=40).contains(&text.len())
        && text.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

const OPEN_INVITE: &str = "SELECT t.slug, t.name, i.role, u.display_name AS invited_by, \
     EXISTS (SELECT 1 FROM team_members m WHERE m.team_id = t.id AND m.user_id = $2) AS joined \
     FROM team_invites i JOIN teams t ON t.id = i.team_id JOIN users u ON u.id = i.invited_by \
     WHERE i.token_hash = $1 AND i.expires_at > now()";

impl Accounts {
    /// Read on every request of a person, so it is one indexed query.
    pub async fn memberships(&self, user: Uuid) -> Result<Vec<Membership>> {
        Ok(sqlx::query_as(
            "SELECT m.team_id, t.slug, t.name, m.role \
             FROM team_members m JOIN teams t ON t.id = m.team_id \
             WHERE m.user_id = $1 ORDER BY t.name, t.id",
        )
        .bind(user)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn create_team(&self, user: Uuid, name: &str, slug: &str) -> Result<Team> {
        let name = clip(name, MAX_NAME_CHARS);
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(Error::InvalidInput("the team needs a name".into()));
        }
        if !is_slug(slug) {
            return Err(Error::InvalidInput(
                "the short name must be 2 to 40 lowercase letters, digits and dashes".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        require_room_for_a_team(&mut tx, user).await?;
        require_few_owned(
            &mut tx,
            user,
            "you own 5 teams already, the most a person can",
        )
        .await?;
        let team: Option<Team> = sqlx::query_as(
            "INSERT INTO teams (id, slug, name) VALUES ($1, $2, $3) \
             ON CONFLICT (slug) DO NOTHING RETURNING id, slug, name, created_at",
        )
        .bind(Uuid::now_v7())
        .bind(slug)
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await?;
        let team = team.ok_or_else(|| {
            Error::InvalidInput(format!("the short name {slug} is taken, choose another"))
        })?;
        add_member(&mut tx, team.id, user, Role::Owner).await?;
        audit(&mut tx, team.id, user, "team.create", None, json!({})).await?;
        tx.commit().await?;
        Ok(team)
    }

    pub async fn team(&self, user: Uuid, slug: &str) -> Result<TeamPage> {
        // One snapshot, so the role shown is the role that decided what is shown.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?;
        let team: Team =
            sqlx::query_as("SELECT id, slug, name, created_at FROM teams WHERE slug = $1")
                .bind(slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(Error::NotFound)?;
        let role = role_of(&mut tx, team.id, user)
            .await?
            .ok_or(Error::NotFound)?;
        let members = sqlx::query_as(
            "SELECT m.user_id, u.display_name, u.email, m.role, m.joined_at \
             FROM team_members m JOIN users u ON u.id = m.user_id WHERE m.team_id = $1 \
             ORDER BY array_position(ARRAY['owner', 'admin', 'member'], m.role), \
                      m.joined_at, m.user_id",
        )
        .bind(team.id)
        .fetch_all(&mut *tx)
        .await?;
        let invites = if role >= Role::Admin {
            sqlx::query_as(
                "SELECT i.id, i.role, u.display_name AS invited_by, i.expires_at \
                 FROM team_invites i JOIN users u ON u.id = i.invited_by \
                 WHERE i.team_id = $1 AND i.expires_at > now() ORDER BY i.created_at, i.id",
            )
            .bind(team.id)
            .fetch_all(&mut *tx)
            .await?
        } else {
            Vec::new()
        };
        Ok(TeamPage {
            team,
            role,
            members,
            invites,
        })
    }

    pub async fn change_role(&self, me: Uuid, slug: &str, user: Uuid, role: Role) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        if role == Role::Owner {
            lock_person(&mut tx, user).await?;
        }
        let locked = lock(&mut tx, slug, me).await?;
        locked.needs(Role::Owner)?;
        let team = locked.team.id;
        let before = role_of(&mut tx, team, user).await?.ok_or(Error::NotFound)?;
        if before == Role::Owner && role != Role::Owner {
            keep_an_owner(&mut tx, team, user).await?;
        }
        if role == Role::Owner && before != Role::Owner {
            require_few_owned(
                &mut tx,
                user,
                "they own 5 teams already, the most a person can",
            )
            .await?;
        }
        sqlx::query("UPDATE team_members SET role = $3 WHERE team_id = $1 AND user_id = $2")
            .bind(team)
            .bind(user)
            .bind(role)
            .execute(&mut *tx)
            .await?;
        if role < Role::Admin {
            // They may not invite any more, so the links they sent end too.
            sqlx::query("DELETE FROM team_invites WHERE team_id = $1 AND invited_by = $2")
                .bind(team)
                .bind(user)
                .execute(&mut *tx)
                .await?;
        }
        let detail = json!({"from": before, "to": role});
        audit(&mut tx, team, me, "team.role", Some(user), detail).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Removes `user`, who may be the person asking. An admin removes members, an owner anyone.
    pub async fn remove_member(&self, me: Uuid, slug: &str, user: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let locked = lock(&mut tx, slug, me).await?;
        let team = locked.team.id;
        let leaving = me == user;
        if !leaving {
            locked.needs(Role::Admin)?;
        }
        let role = role_of(&mut tx, team, user).await?.ok_or(Error::NotFound)?;
        if !leaving && role >= Role::Admin {
            locked.needs(Role::Owner)?;
        }
        if role == Role::Owner {
            keep_an_owner(&mut tx, team, user).await?;
        }
        sqlx::query("DELETE FROM team_members WHERE team_id = $1 AND user_id = $2")
            .bind(team)
            .bind(user)
            .execute(&mut *tx)
            .await?;
        let action = if leaving { "team.leave" } else { "team.remove" };
        audit(&mut tx, team, me, action, Some(user), json!({})).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The team's memory, members and invites, all in one transaction.
    pub async fn delete_team(&self, me: Uuid, slug: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let locked = lock(&mut tx, slug, me).await?;
        locked.needs(Role::Owner)?;
        memoryos_store::delete_tenant(&mut tx, &team_tenant(locked.team.id))
            .await
            .map_err(|e| Error::Internal(e.to_string()))?;
        sqlx::query("DELETE FROM teams WHERE id = $1")
            .bind(locked.team.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    // ---- Invites ------------------------------------------------------------------------------

    /// Returns the secret of the link and when it stops working.
    pub async fn invite(
        &self,
        me: Uuid,
        slug: &str,
        role: Role,
    ) -> Result<(String, DateTime<Utc>)> {
        if role == Role::Owner {
            return Err(Error::InvalidInput(
                "invite someone as member or admin, then make them an owner".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let locked = lock(&mut tx, slug, me).await?;
        locked.needs(Role::Admin)?;
        let team = locked.team.id;
        sqlx::query("DELETE FROM team_invites WHERE team_id = $1 AND expires_at <= now()")
            .bind(team)
            .execute(&mut *tx)
            .await?;
        require_room(
            &mut tx,
            "SELECT count(*) FROM team_invites WHERE team_id = $1",
            team,
            MAX_OPEN_INVITES,
            "this team has 50 open invites, which is the most: withdraw one first",
        )
        .await?;
        let id = Uuid::now_v7();
        let invite = secret()?;
        let expires_at = Utc::now() + INVITE_TTL;
        sqlx::query(
            "INSERT INTO team_invites (id, team_id, invited_by, token_hash, role, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(team)
        .bind(me)
        .bind(token::hash(&invite))
        .bind(role)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        let detail = json!({"role": role});
        audit(&mut tx, team, me, "team.invite", Some(id), detail).await?;
        tx.commit().await?;
        Ok((invite, expires_at))
    }

    pub async fn withdraw_invite(&self, me: Uuid, slug: &str, invite: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let locked = lock(&mut tx, slug, me).await?;
        locked.needs(Role::Admin)?;
        let team = locked.team.id;
        let withdrawn = sqlx::query("DELETE FROM team_invites WHERE id = $1 AND team_id = $2")
            .bind(invite)
            .bind(team)
            .execute(&mut *tx)
            .await?;
        one_changed(withdrawn.rows_affected())?;
        audit(&mut tx, team, me, "team.withdraw", Some(invite), json!({})).await?;
        tx.commit().await?;
        Ok(())
    }

    /// `NotFound` for a link that was used, withdrawn, is too old or never existed.
    pub async fn look_at_invite(&self, user: Uuid, invite: &str) -> Result<InviteLook> {
        sqlx::query_as(OPEN_INVITE)
            .bind(token::hash(invite))
            .bind(user)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(Error::NotFound)
    }

    /// Joins the team and spends the invite. Someone already in the team keeps their role, and the
    /// invite stays for the person it was meant for.
    pub async fn accept_invite(&self, user: Uuid, invite: &str) -> Result<Membership> {
        let mut tx = self.pool.begin().await?;
        let hash = token::hash(invite);
        require_room_for_a_team(&mut tx, user).await?;
        let team: Team = sqlx::query_as(
            "SELECT t.id, t.slug, t.name, t.created_at FROM teams t WHERE t.id = \
             (SELECT team_id FROM team_invites WHERE token_hash = $1) FOR UPDATE",
        )
        .bind(&hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
        if let Some(role) = role_of(&mut tx, team.id, user).await? {
            return Ok(membership(team, role));
        }
        let role: Option<Role> = sqlx::query_scalar(
            "DELETE FROM team_invites WHERE token_hash = $1 AND expires_at > now() RETURNING role",
        )
        .bind(&hash)
        .fetch_optional(&mut *tx)
        .await?;
        let role = role.ok_or(Error::NotFound)?;
        require_room(
            &mut tx,
            "SELECT count(*) FROM team_members WHERE team_id = $1",
            team.id,
            MAX_MEMBERS,
            "this team has 200 people, which is the most",
        )
        .await?;
        add_member(&mut tx, team.id, user, role).await?;
        let detail = json!({"role": role});
        audit(&mut tx, team.id, user, "team.join", Some(user), detail).await?;
        tx.commit().await?;
        Ok(membership(team, role))
    }
}

fn membership(team: Team, role: Role) -> Membership {
    Membership {
        team_id: team.id,
        slug: team.slug,
        name: team.name,
        role,
    }
}

async fn add_member(
    tx: &mut Transaction<'_, Postgres>,
    team: Uuid,
    user: Uuid,
    role: Role,
) -> Result<()> {
    sqlx::query("INSERT INTO team_members (team_id, user_id, role) VALUES ($1, $2, $3)")
        .bind(team)
        .bind(user)
        .bind(role)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slug_makes_a_valid_space_and_nothing_else_passes() {
        for good in ["ab", "praja", "team-1", &"x".repeat(40)] {
            assert!(is_slug(good), "{good}");
            assert!(format!("shared:team.{good}").parse::<Scope>().is_ok());
        }
        for bad in [
            "", "a", "A1", "a b", "a.b", "-ab", "ab-", "a--b", "é1", "a*",
        ] {
            assert!(!is_slug(bad), "{bad}");
        }
        assert!(!is_slug(&"x".repeat(41)));
    }

    #[test]
    fn only_team_spaces_are_team_scopes() {
        assert!(is_team_scope(&Scope::shared("team.praja")));
        assert!(!is_team_scope(&Scope::shared("team")));
        assert!(!is_team_scope(&Scope::agent("team.praja")));
    }

    #[test]
    fn roles_are_ordered() {
        assert!(Role::Owner > Role::Admin && Role::Admin > Role::Member);
    }
}

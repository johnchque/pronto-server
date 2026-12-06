//! Account queries: users, devices, spaces.

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth;

#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    pub display_name: String,
    #[serde(skip)]
    pub password_hash: String,
    pub is_admin: bool,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    #[schema(value_type = String, format = DateTime)]
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct Device {
    pub id: Uuid,
    pub name: String,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    #[schema(value_type = String, format = DateTime)]
    pub created_at: Timestamp,
    #[sqlx(try_from = "crate::db::OptionalTimestamp")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub last_seen_at: Option<Timestamp>,
}

/// What a member may do in a space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Everything, plus managing members and the space itself.
    Owner,
    /// Create, edit and delete items.
    Editor,
    /// Create and edit items; not delete them, nor move them out of the space.
    Contributor,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Editor => "editor",
            Role::Contributor => "contributor",
        }
    }

    /// Delete items, or move them out of the space (which removes them for
    /// everyone else in it).
    pub fn can_delete(self) -> bool {
        self != Role::Contributor
    }
}

impl TryFrom<String> for Role {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        match s.as_str() {
            "owner" => Ok(Role::Owner),
            "editor" => Ok(Role::Editor),
            "contributor" => Ok(Role::Contributor),
            _ => Err(format!("unknown role {s:?}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct SpaceAccess {
    pub id: Uuid,
    pub name: String,
    /// Your role in this space.
    #[sqlx(try_from = "String")]
    pub role: Role,
    /// Your personal space: always private, only you are in it.
    pub personal: bool,
}

/// Someone in a space.
#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct Member {
    pub user_id: Uuid,
    pub username: String,
    pub display_name: String,
    #[sqlx(try_from = "String")]
    pub role: Role,
}

pub struct NewUser {
    pub username: String,
    pub display_name: String,
    pub password_hash: String,
}

#[derive(Debug)]
pub enum CreateUserError {
    UsernameTaken,
    /// `only_if_first` was set and users already exist.
    NotFirstUser,
    Other(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for CreateUserError {
    fn from(e: E) -> Self {
        CreateUserError::Other(e.into())
    }
}

/// Advisory lock key for creating users (any constant unique in the app).
const CREATE_USER_LOCK: i64 = 0x7072_6f6e_746f_0001;

pub async fn user_count(db: &PgPool) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(db).await
}

/// Create a user and their personal space.
///
/// The first user ever created becomes admin. With `only_if_first`, creation
/// fails unless there are no users yet; account creation is serialized by an
/// advisory lock, so two simultaneous first signups can't both win.
pub async fn create_user(db: &PgPool, new: NewUser, only_if_first: bool) -> Result<User, CreateUserError> {
    let user_id = Uuid::now_v7();
    let now = jiff_sqlx::Timestamp::from(Timestamp::now());
    let mut tx = db.begin().await?;
    // Serialize account creation, so two simultaneous "first" signups can't
    // both see an empty table and both become admin.
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(CREATE_USER_LOCK).execute(&mut *tx).await?;

    let inserted = sqlx::query(
        "INSERT INTO users (id, username, display_name, password_hash, is_admin, created_at)
         SELECT $1, $2, $3, $4, NOT EXISTS (SELECT 1 FROM users), $5
         WHERE NOT $6 OR NOT EXISTS (SELECT 1 FROM users)",
    )
    .bind(user_id)
    .bind(&new.username)
    .bind(&new.display_name)
    .bind(&new.password_hash)
    .bind(now)
    .bind(only_if_first)
    .execute(&mut *tx)
    .await
    .map_err(unique_violation_as_taken)?;
    if inserted.rows_affected() == 0 {
        return Err(CreateUserError::NotFirstUser);
    }

    let space_id = Uuid::now_v7();
    sqlx::query("INSERT INTO spaces (id, name, personal_of, created_at) VALUES ($1, $2, $3, $4)")
        .bind(space_id)
        .bind(&new.display_name)
        .bind(user_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unique_violation_as_taken)?;
    sqlx::query("INSERT INTO space_members (space_id, user_id, role) VALUES ($1, $2, 'owner')")
        .bind(space_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok(find_user(db, user_id).await?.expect("user was just created"))
}

fn unique_violation_as_taken(e: sqlx::Error) -> CreateUserError {
    match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => CreateUserError::UsernameTaken,
        _ => CreateUserError::Other(e.into()),
    }
}

pub async fn find_user(db: &PgPool, id: Uuid) -> sqlx::Result<Option<User>> {
    sqlx::query_as("SELECT * FROM users WHERE id = $1").bind(id).fetch_optional(db).await
}

pub async fn find_user_by_username(db: &PgPool, username: &str) -> sqlx::Result<Option<User>> {
    sqlx::query_as("SELECT * FROM users WHERE username = $1").bind(username).fetch_optional(db).await
}

pub async fn list_users(db: &PgPool) -> sqlx::Result<Vec<User>> {
    sqlx::query_as("SELECT * FROM users ORDER BY created_at").fetch_all(db).await
}

/// Register a new device for `user_id`. Returns the device and its token; the
/// token is not stored and can't be retrieved again.
pub async fn create_device(db: &PgPool, user_id: Uuid, name: &str) -> anyhow::Result<(Device, String)> {
    let token = auth::new_token()?;
    let device: Device = sqlx::query_as(
        "INSERT INTO devices (id, user_id, name, token_hash, created_at, last_seen_at)
         VALUES ($1, $2, $3, $4, $5, $5)
         RETURNING id, name, created_at, last_seen_at",
    )
    .bind(Uuid::now_v7())
    .bind(user_id)
    .bind(name)
    .bind(auth::token_hash(&token))
    .bind(jiff_sqlx::Timestamp::from(Timestamp::now()))
    .fetch_one(db)
    .await?;
    Ok((device, token))
}

/// Resolve a token hash to its user and device, and note the device as seen
/// (at most once a minute, to avoid a write on every request).
pub async fn authenticate(db: &PgPool, token_hash: &[u8]) -> sqlx::Result<Option<(User, Uuid)>> {
    let Some((device_id,)): Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM devices WHERE token_hash = $1").bind(token_hash).fetch_optional(db).await?
    else {
        return Ok(None);
    };
    let user: User = sqlx::query_as("SELECT u.* FROM users u JOIN devices d ON d.user_id = u.id WHERE d.id = $1")
        .bind(device_id)
        .fetch_one(db)
        .await?;

    let now = Timestamp::now();
    sqlx::query("UPDATE devices SET last_seen_at = $1 WHERE id = $2 AND (last_seen_at IS NULL OR last_seen_at < $3)")
        .bind(jiff_sqlx::Timestamp::from(now))
        .bind(device_id)
        .bind(jiff_sqlx::Timestamp::from(now - SignedDuration::from_mins(1)))
        .execute(db)
        .await?;
    Ok(Some((user, device_id)))
}

/// A device's display name, e.g. for naming conflict copies.
pub async fn device_name(db: &PgPool, device_id: Uuid) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT name FROM devices WHERE id = $1").bind(device_id).fetch_optional(db).await
}

pub async fn list_devices(db: &PgPool, user_id: Uuid) -> sqlx::Result<Vec<Device>> {
    sqlx::query_as("SELECT id, name, created_at, last_seen_at FROM devices WHERE user_id = $1 ORDER BY created_at")
        .bind(user_id)
        .fetch_all(db)
        .await
}

/// Revoke one of the user's devices. `false` if it doesn't exist or isn't theirs.
pub async fn delete_device(db: &PgPool, user_id: Uuid, device_id: Uuid) -> sqlx::Result<bool> {
    let result = sqlx::query("DELETE FROM devices WHERE id = $1 AND user_id = $2")
        .bind(device_id)
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Set a new password and log out every other device.
pub async fn change_password(db: &PgPool, user_id: Uuid, new_hash: &str, keep_device: Uuid) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("UPDATE users SET password_hash = $1 WHERE id = $2")
        .bind(new_hash)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM devices WHERE user_id = $1 AND id <> $2")
        .bind(user_id)
        .bind(keep_device)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

pub async fn list_spaces(db: &PgPool, user_id: Uuid) -> sqlx::Result<Vec<SpaceAccess>> {
    sqlx::query_as(
        "SELECT s.id, s.name, m.role, (s.personal_of IS NOT NULL AND s.personal_of = m.user_id) AS personal
         FROM spaces s JOIN space_members m ON m.space_id = s.id
         WHERE m.user_id = $1
         ORDER BY personal DESC, s.name",
    )
    .bind(user_id)
    .fetch_all(db)
    .await
}

/// Create a shared space; `owner` is its first member.
pub async fn create_space(db: &PgPool, owner: Uuid, name: &str) -> sqlx::Result<SpaceAccess> {
    let id = Uuid::now_v7();
    let mut tx = db.begin().await?;
    sqlx::query("INSERT INTO spaces (id, name, created_at) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(name)
        .bind(jiff_sqlx::Timestamp::from(Timestamp::now()))
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO space_members (space_id, user_id, role) VALUES ($1, $2, 'owner')")
        .bind(id)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(SpaceAccess { id, name: name.to_owned(), role: Role::Owner, personal: false })
}

pub async fn rename_space(db: &PgPool, space: Uuid, name: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE spaces SET name = $1 WHERE id = $2").bind(name).bind(space).execute(db).await?;
    Ok(())
}

/// Delete a space and its memberships (its items must be deleted first, so
/// they leave delete markers for sync).
pub async fn delete_space(db: &PgPool, space: Uuid) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM spaces WHERE id = $1").bind(space).execute(db).await?;
    Ok(())
}

pub async fn members(db: &PgPool, space: Uuid) -> sqlx::Result<Vec<Member>> {
    sqlx::query_as(
        "SELECT u.id AS user_id, u.username, u.display_name, m.role
         FROM space_members m JOIN users u ON u.id = m.user_id
         WHERE m.space_id = $1
         ORDER BY CASE m.role WHEN 'owner' THEN 0 WHEN 'editor' THEN 1 ELSE 2 END, u.username",
    )
    .bind(space)
    .fetch_all(db)
    .await
}

#[derive(Debug)]
pub enum MembershipError {
    UnknownUser,
    AlreadyMember,
    NotMember,
    /// The change would leave the space without an owner.
    LastOwner,
    Other(sqlx::Error),
}

impl From<sqlx::Error> for MembershipError {
    fn from(e: sqlx::Error) -> Self {
        MembershipError::Other(e)
    }
}

/// Add the user called `username` to `space`.
pub async fn add_member(db: &PgPool, space: Uuid, username: &str, role: Role) -> Result<Member, MembershipError> {
    let user = find_user_by_username(db, username).await?.ok_or(MembershipError::UnknownUser)?;
    let inserted =
        sqlx::query("INSERT INTO space_members (space_id, user_id, role) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
            .bind(space)
            .bind(user.id)
            .bind(role.as_str())
            .execute(db)
            .await?;
    if inserted.rows_affected() == 0 {
        return Err(MembershipError::AlreadyMember);
    }
    Ok(Member { user_id: user.id, username: user.username, display_name: user.display_name, role })
}

/// Change a member's role, or remove them (`role` = None). A space always
/// keeps at least one owner. The owner count is checked with the members'
/// rows locked, so two owners can't demote each other at the same time.
pub async fn set_member(db: &PgPool, space: Uuid, user: Uuid, role: Option<Role>) -> Result<(), MembershipError> {
    let mut tx = db.begin().await?;
    let roles: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT user_id, role FROM space_members WHERE space_id = $1 FOR UPDATE")
            .bind(space)
            .fetch_all(&mut *tx)
            .await?;
    let current = roles.iter().find(|(id, _)| *id == user).ok_or(MembershipError::NotMember)?;
    let owners = roles.iter().filter(|(_, r)| r == "owner").count();
    if current.1 == "owner" && role != Some(Role::Owner) && owners == 1 {
        return Err(MembershipError::LastOwner);
    }
    match role {
        Some(role) => {
            sqlx::query("UPDATE space_members SET role = $1 WHERE space_id = $2 AND user_id = $3")
                .bind(role.as_str())
                .bind(space)
                .bind(user)
                .execute(&mut *tx)
                .await?;
        }
        None => {
            sqlx::query("DELETE FROM space_members WHERE space_id = $1 AND user_id = $2")
                .bind(space)
                .bind(user)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// A space as an export sees it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SpaceInfo {
    pub id: Uuid,
    pub name: String,
    /// For a personal space: its owner's username.
    pub owner: Option<String>,
}

/// Every space (`user` = None), or the spaces `user` is a member of.
pub async fn spaces_for_export(db: &PgPool, user: Option<Uuid>) -> sqlx::Result<Vec<SpaceInfo>> {
    sqlx::query_as(
        "SELECT s.id, s.name, u.username AS owner
         FROM spaces s LEFT JOIN users u ON u.id = s.personal_of
         WHERE $1::uuid IS NULL OR EXISTS (SELECT 1 FROM space_members m WHERE m.space_id = s.id AND m.user_id = $1)
         ORDER BY u.username NULLS LAST, s.name, s.id",
    )
    .bind(user)
    .fetch_all(db)
    .await
}

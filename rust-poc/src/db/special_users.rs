//! Port of `database/repository/SpecialUsersRepository.java` (126 lines -> ~50).
//!
//! Differences worth knowing about:
//!  * Java's `safeQuery`/`safeTransaction` swallow every SQLException, log it, and return a default
//!    (`false`). Here the methods return `Result` and the *caller* decides. If you want the old
//!    behaviour back (e.g. "DB down => nobody is special"), it is a one-line `unwrap_or(false)` at the call site.
//!  * No singleton, no `RepositoryBase`: the repo owns a cheap-to-clone `PgPool`; the Java
//!    `query()/transaction()` helper layer is replaced by sqlx itself.
//!  * The JDA overload `isSpecialUser(User)` is dropped; callers pass `UserId`.
use crate::ids::UserId;
use sqlx::PgPool;

#[derive(Clone)]
pub struct SpecialUsersRepository { pool: PgPool }

impl SpecialUsersRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }

    pub async fn is_special_user(&self, user: UserId) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM special_users WHERE user_id = $1)")
            .bind(user.as_db())
            .fetch_one(&self.pool)
            .await
    }

    pub async fn add_or_update(&self, user: UserId, username: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO special_users (user_id, username) VALUES ($1, $2)
             ON CONFLICT (user_id) DO UPDATE SET username = EXCLUDED.username")
            .bind(user.as_db()).bind(username)
            .execute(&self.pool).await.map(drop)
    }

    pub async fn remove(&self, user: UserId) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM special_users WHERE user_id = $1")
            .bind(user.as_db()).execute(&self.pool).await.map(drop)
    }
}

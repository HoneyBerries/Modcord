//! Integration test, same spirit as the Java `TestSpecialUsersRepo`: runs against a throwaway Postgres
//! and skips (instead of failing) when none is configured. Set `MODCORD_TEST_DATABASE_URL`.
//! The schema is the project's *real* Liquibase SQL, applied by `scripts/apply_changelogs.sh`.
use modcord_rs_poc::{db::special_users::SpecialUsersRepository, ids::UserId};

#[tokio::test]
async fn special_users_roundtrip() {
    let Ok(url) = std::env::var("MODCORD_TEST_DATABASE_URL") else {
        eprintln!("skipped: MODCORD_TEST_DATABASE_URL not set");
        return;
    };
    let repo = SpecialUsersRepository::new(sqlx::PgPool::connect(&url).await.unwrap());
    let u = UserId(123_456_789_012_345_678);

    repo.remove(u).await.unwrap();
    assert!(!repo.is_special_user(u).await.unwrap());

    repo.add_or_update(u, "alice").await.unwrap();
    assert!(repo.is_special_user(u).await.unwrap());

    repo.add_or_update(u, "alice2").await.unwrap(); // upsert path, no duplicate-key error
    let name: String = sqlx::query_scalar("SELECT username FROM special_users WHERE user_id = $1")
        .bind(u.as_db()).fetch_one(&sqlx::PgPool::connect(&url).await.unwrap()).await.unwrap();
    assert_eq!(name, "alice2");

    repo.remove(u).await.unwrap();
    assert!(!repo.is_special_user(u).await.unwrap());
}

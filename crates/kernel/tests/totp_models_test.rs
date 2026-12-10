#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The stored TOTP factor and its recovery codes (B350): the statements that
//! make replay and reuse impossible, and the rule that an unconfirmed row
//! never counts. No route exists yet, so these exercise the models and the
//! service directly.
//!
//! Requires Postgres (the shared `TestApp`); runs in CI.

mod common;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::models::{UserRecoveryCode, UserTotp};
use trovato_kernel::secret_box::SecretBox;
use trovato_kernel::services::totp;
use uuid::Uuid;

/// Create a user that is deleted (cascading its TOTP rows) when the test ends.
async fn user(app: &TestApp) -> Uuid {
    let name = common::username("totp");
    app.create_test_user(
        &name,
        "correct horse battery 9",
        &format!("{name}@test.local"),
    )
    .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

/// An enrolment that was started but not confirmed is not a factor.
#[test]
fn an_unconfirmed_enrolment_never_counts() {
    run_test(async {
        let app = shared_app().await;
        let id = user(app).await;
        let sb = SecretBox::new([9u8; 32]);
        let t = totp::build_totp(None, "Trovato", "alice").unwrap();
        UserTotp::start_setup(&app.db, id, &totp::seal_secret(&sb, id, &t))
            .await
            .unwrap();

        assert!(UserTotp::find(&app.db, id).await.unwrap().is_some());
        assert!(
            UserTotp::find_confirmed(&app.db, id)
                .await
                .unwrap()
                .is_none()
        );

        assert!(UserTotp::confirm(&app.db, id).await.unwrap());
        assert!(!UserTotp::confirm(&app.db, id).await.unwrap(), "only once");
        let row = UserTotp::find_confirmed(&app.db, id)
            .await
            .unwrap()
            .unwrap();
        // The stored bytes are sealed, and open only for this user.
        assert_ne!(row.secret, t.secret().as_ref());
        assert_eq!(
            totp::unseal_secret(&sb, id, &row.secret).unwrap(),
            t.secret().as_ref()
        );
        assert!(totp::unseal_secret(&sb, Uuid::new_v4(), &row.secret).is_err());
    });
}

/// A time step is accepted once: the second attempt at the same or an earlier
/// step changes nothing.
#[test]
fn a_step_is_accepted_only_once() {
    run_test(async {
        let app = shared_app().await;
        let id = user(app).await;
        let sb = SecretBox::new([9u8; 32]);
        let t = totp::build_totp(None, "Trovato", "alice").unwrap();
        UserTotp::start_setup(&app.db, id, &totp::seal_secret(&sb, id, &t))
            .await
            .unwrap();
        UserTotp::confirm(&app.db, id).await.unwrap();

        assert!(UserTotp::advance_step(&app.db, id, 100).await.unwrap());
        assert!(!UserTotp::advance_step(&app.db, id, 100).await.unwrap());
        assert!(!UserTotp::advance_step(&app.db, id, 99).await.unwrap());
        assert!(UserTotp::advance_step(&app.db, id, 101).await.unwrap());
        let row = UserTotp::find(&app.db, id).await.unwrap().unwrap();
        assert_eq!(row.last_used_step, 101);
    });
}

/// Ten codes are issued, each spends exactly once, and a new batch replaces
/// the old one.
#[test]
fn a_recovery_code_is_single_use_and_a_new_batch_replaces_the_old() {
    run_test(async {
        let app = shared_app().await;
        let id = user(app).await;
        let sb = SecretBox::new([9u8; 32]);
        let batch = totp::generate_recovery_codes(&sb, id);
        let hashes: Vec<Vec<u8>> = batch.iter().map(|(_, h)| h.clone()).collect();
        let mut conn = app.db.acquire().await.unwrap();
        UserRecoveryCode::replace_all(&mut conn, id, &hashes)
            .await
            .unwrap();
        drop(conn);
        assert_eq!(
            UserRecoveryCode::count_unused(&app.db, id).await.unwrap(),
            10
        );

        let (code, _) = &batch[0];
        let unused = UserRecoveryCode::find_unused(&app.db, id).await.unwrap();
        let hit = unused
            .iter()
            .find(|r| totp::recovery_code_matches(&sb, id, code, &r.code_hash))
            .expect("the issued code is found");
        assert!(UserRecoveryCode::mark_used(&app.db, hit.id).await.unwrap());
        assert!(!UserRecoveryCode::mark_used(&app.db, hit.id).await.unwrap());
        assert_eq!(
            UserRecoveryCode::count_unused(&app.db, id).await.unwrap(),
            9
        );

        let fresh = totp::generate_recovery_codes(&sb, id);
        let fresh_hashes: Vec<Vec<u8>> = fresh.iter().map(|(_, h)| h.clone()).collect();
        let mut conn = app.db.acquire().await.unwrap();
        UserRecoveryCode::replace_all(&mut conn, id, &fresh_hashes)
            .await
            .unwrap();
        drop(conn);
        let now = UserRecoveryCode::find_unused(&app.db, id).await.unwrap();
        assert_eq!(now.len(), 10);
        assert!(
            !now.iter()
                .any(|r| totp::recovery_code_matches(&sb, id, code, &r.code_hash)),
            "the old batch no longer works"
        );
    });
}

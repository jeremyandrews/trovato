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

/// Start and confirm a factor for `id`, returning the sealed secret stored.
async fn confirmed_factor(app: &TestApp, sb: &SecretBox, id: Uuid) -> Vec<u8> {
    let t = totp::build_totp(None, "Trovato", "alice").unwrap();
    let sealed = totp::seal_secret(sb, id, &t);
    assert!(UserTotp::start_setup(&app.db, id, &sealed).await.unwrap());
    assert!(UserTotp::confirm(&app.db, id, &sealed).await.unwrap());
    sealed
}

/// An enrolment that was started but not confirmed is not a factor, and a
/// confirmation only counts for the secret that was set up.
#[test]
fn an_unconfirmed_enrolment_never_counts() {
    run_test(async {
        let app = shared_app().await;
        let id = user(app).await;
        let sb = SecretBox::new([9u8; 32]);
        let t = totp::build_totp(None, "Trovato", "alice").unwrap();
        let sealed = totp::seal_secret(&sb, id, &t);
        assert!(UserTotp::start_setup(&app.db, id, &sealed).await.unwrap());

        assert!(UserTotp::find(&app.db, id).await.unwrap().is_some());
        assert!(
            UserTotp::find_confirmed(&app.db, id)
                .await
                .unwrap()
                .is_none()
        );

        // A confirmation based on some other secret (a restarted setup) fails.
        let other = totp::seal_secret(&sb, id, &totp::build_totp(None, "Trovato", "a").unwrap());
        assert!(!UserTotp::confirm(&app.db, id, &other).await.unwrap());
        assert!(
            UserTotp::find_confirmed(&app.db, id)
                .await
                .unwrap()
                .is_none()
        );

        assert!(UserTotp::confirm(&app.db, id, &sealed).await.unwrap());
        assert!(
            !UserTotp::confirm(&app.db, id, &sealed).await.unwrap(),
            "only once"
        );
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

/// A time step is accepted once, only for the confirmed factor it was
/// verified against.
#[test]
fn a_step_is_accepted_only_once() {
    run_test(async {
        let app = shared_app().await;
        let id = user(app).await;
        let sb = SecretBox::new([9u8; 32]);
        let t = totp::build_totp(None, "Trovato", "alice").unwrap();
        let sealed = totp::seal_secret(&sb, id, &t);
        UserTotp::start_setup(&app.db, id, &sealed).await.unwrap();
        assert!(
            !UserTotp::advance_step(&app.db, id, &sealed, 100)
                .await
                .unwrap(),
            "an unconfirmed factor accepts no step"
        );
        UserTotp::confirm(&app.db, id, &sealed).await.unwrap();

        assert!(
            UserTotp::advance_step(&app.db, id, &sealed, 100)
                .await
                .unwrap()
        );
        assert!(
            !UserTotp::advance_step(&app.db, id, &sealed, 100)
                .await
                .unwrap()
        );
        assert!(
            !UserTotp::advance_step(&app.db, id, &sealed, 99)
                .await
                .unwrap()
        );
        assert!(
            UserTotp::advance_step(&app.db, id, &sealed, 101)
                .await
                .unwrap()
        );

        // A step verified against a factor that was replaced is not spent on
        // its successor.
        assert!(UserTotp::delete(&app.db, id).await.unwrap());
        let next = totp::seal_secret(&sb, id, &totp::build_totp(None, "Trovato", "b").unwrap());
        UserTotp::start_setup(&app.db, id, &next).await.unwrap();
        UserTotp::confirm(&app.db, id, &next).await.unwrap();
        assert!(
            !UserTotp::advance_step(&app.db, id, &sealed, 500)
                .await
                .unwrap()
        );
        let row = UserTotp::find(&app.db, id).await.unwrap().unwrap();
        assert_eq!(row.last_used_step, 0);
    });
}

/// Restarting setup replaces an unconfirmed secret and its start time, but
/// never a confirmed factor; removing a factor removes its recovery codes.
#[test]
fn restarting_setup_never_drops_a_confirmed_factor() {
    run_test(async {
        let app = shared_app().await;
        let id = user(app).await;
        let sb = SecretBox::new([9u8; 32]);

        let first = totp::seal_secret(&sb, id, &totp::build_totp(None, "T", "a").unwrap());
        assert!(UserTotp::start_setup(&app.db, id, &first).await.unwrap());
        sqlx::query(
            "UPDATE user_totp SET created_at = NOW() - INTERVAL '3 days' WHERE user_id = $1",
        )
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
        let second = totp::seal_secret(&sb, id, &totp::build_totp(None, "T", "b").unwrap());
        assert!(UserTotp::start_setup(&app.db, id, &second).await.unwrap());
        let row = UserTotp::find(&app.db, id).await.unwrap().unwrap();
        assert_eq!(row.secret, second);
        assert!(
            (chrono::Utc::now() - row.created_at).num_minutes() < 5,
            "a restarted setup records its new start"
        );

        assert!(UserTotp::confirm(&app.db, id, &second).await.unwrap());
        let third = totp::seal_secret(&sb, id, &totp::build_totp(None, "T", "c").unwrap());
        assert!(
            !UserTotp::start_setup(&app.db, id, &third).await.unwrap(),
            "a confirmed factor is not overwritten"
        );
        let kept = UserTotp::find_confirmed(&app.db, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.secret, second);

        // Recovery codes die with the factor.
        let batch = totp::generate_recovery_codes(&sb, id);
        let hashes: Vec<Vec<u8>> = batch.iter().map(|(_, h)| h.clone()).collect();
        UserRecoveryCode::replace_all(&app.db, id, &hashes)
            .await
            .unwrap();
        let unused = UserRecoveryCode::find_unused(&app.db, id).await.unwrap();
        assert_eq!(unused.len(), 10);
        let spare = unused[0].id;
        assert!(UserTotp::delete(&app.db, id).await.unwrap());
        assert!(
            UserRecoveryCode::find_unused(&app.db, id)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!UserRecoveryCode::mark_used(&app.db, spare).await.unwrap());
        assert_eq!(
            UserRecoveryCode::count_unused(&app.db, id).await.unwrap(),
            0
        );
    });
}

/// Ten codes are issued, each spends exactly once, and a new batch replaces
/// the whole old one, also under overlapping replacements.
#[test]
fn a_recovery_code_is_single_use_and_a_new_batch_replaces_the_old() {
    run_test(async {
        let app = shared_app().await;
        let id = user(app).await;
        let sb = SecretBox::new([9u8; 32]);
        confirmed_factor(app, &sb, id).await;

        let batch = totp::generate_recovery_codes(&sb, id);
        let hashes: Vec<Vec<u8>> = batch.iter().map(|(_, h)| h.clone()).collect();
        UserRecoveryCode::replace_all(&app.db, id, &hashes)
            .await
            .unwrap();
        assert_eq!(
            UserRecoveryCode::count_unused(&app.db, id).await.unwrap(),
            10
        );

        let (code, _) = &batch[0];
        let unused = UserRecoveryCode::find_unused(&app.db, id).await.unwrap();
        let at = totp::first_recovery_match(
            &sb,
            id,
            code,
            unused.iter().map(|r| r.code_hash.as_slice()),
        )
        .expect("the issued code is found");
        let hit = &unused[at];
        assert!(UserRecoveryCode::mark_used(&app.db, hit.id).await.unwrap());
        assert!(!UserRecoveryCode::mark_used(&app.db, hit.id).await.unwrap());
        assert_eq!(
            UserRecoveryCode::count_unused(&app.db, id).await.unwrap(),
            9
        );

        // Two overlapping replacements leave exactly one complete batch.
        let a = totp::generate_recovery_codes(&sb, id);
        let b = totp::generate_recovery_codes(&sb, id);
        let ha: Vec<Vec<u8>> = a.iter().map(|(_, h)| h.clone()).collect();
        let hb: Vec<Vec<u8>> = b.iter().map(|(_, h)| h.clone()).collect();
        let (ra, rb) = tokio::join!(
            UserRecoveryCode::replace_all(&app.db, id, &ha),
            UserRecoveryCode::replace_all(&app.db, id, &hb)
        );
        ra.unwrap();
        rb.unwrap();
        let now = UserRecoveryCode::find_unused(&app.db, id).await.unwrap();
        assert_eq!(now.len(), 10);
        let mut got: Vec<Vec<u8>> = now.iter().map(|r| r.code_hash.clone()).collect();
        got.sort();
        let (mut ha, mut hb) = (ha, hb);
        ha.sort();
        hb.sort();
        assert!(got == ha || got == hb, "exactly one whole batch remains");
        // None of the first batch's nine unspent codes survives.
        for (old, _) in &batch {
            assert!(
                !now.iter()
                    .any(|r| totp::recovery_code_matches(&sb, id, old, &r.code_hash)),
                "the old batch no longer works"
            );
        }
    });
}

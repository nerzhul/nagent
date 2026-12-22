//! Cross-domain integration tests for [`crate`].
//!
//! The tests run against an in-memory SQLite database per test
//! case. The migration set is applied once via
//! `Db::connect` + `Db::migrate`, so every assertion exercises the
//! same SQL the production server does.
//!
//! Postgres parity tests  live behind a feature + env
//! var so the local `cargo test` loop stays fast. A CI job with a
//! `postgres` service container sets `NAGENT_TEST_PG_URL` to a real
//! URL and runs the parity tests against both engines.

#![cfg(test)]

use uuid::Uuid;

use crate::DbEngine;
use crate::DbOptions;

#[cfg(feature = "db-sqlite")]
async fn sqlite_db() -> crate::Db {
    let opts = DbOptions {
        backend: DbEngine::Sqlite,
        // Unique per-test so concurrent test cases do not share
        // an in-memory DB. `cache=shared` lets the pool's
        // multiple connections see the same schema.
        url: format!(
            "sqlite://file:test_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: false,
    };
    let db = crate::Db::connect(&opts).await.expect("sqlite connects");
    db.migrate().await.expect("migrations apply");
    db
}

#[cfg(feature = "db-postgres")]
fn pg_url() -> Option<String> {
    std::env::var("NAGENT_TEST_PG_URL").ok()
}

#[cfg(feature = "db-postgres")]
async fn try_pg_db() -> Option<crate::Db> {
    let url = pg_url()?;
    let opts = DbOptions {
        backend: DbEngine::Postgres,
        url,
        max_connections: 1,
        auto_migrate: false,
    };
    let db = crate::Db::connect(&opts).await.ok()?;
    db.migrate().await.ok()?;
    Some(db)
}

/// Build the live Postgres `Db` for the parity tests, or short-
/// circuit with `None` when `NAGENT_TEST_PG_URL` is unset. Tests
/// that receive `None` early-return — combined with `#[ignore]` on
/// the test fn, `cargo test` reports them as "ignored" locally
/// and the CI Postgres job runs them with `--include-ignored`.
#[cfg(feature = "db-postgres")]
macro_rules! pg_or_skip {
    () => {
        match try_pg_db().await {
            Some(db) => db,
            None => return,
        }
    };
}

#[cfg(test)]
mod totp {
    use super::*;
    use crate::{CounterAdvance, NewTotpEnrollment};

    async fn user_with_pending_totp() -> (crate::Db, Uuid) {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("totp@example.com", "TOTP", "local", Some(b"hash"))
            .await
            .expect("create user");
        db.admin()
            .totp
            .start_enrollment(NewTotpEnrollment {
                user_id: user,
                secret_nonce: vec![1; 12],
                secret_ciphertext: vec![2; 32],
            })
            .await
            .expect("start enrollment");
        (db, user)
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn enrollment_activation_and_replay_protection() {
        let (db, user) = user_with_pending_totp().await;
        let pending = db.admin().totp.get(user).await.unwrap().unwrap();
        assert!(!pending.enabled);
        assert_eq!(pending.last_counter, None);

        assert!(
            db.admin()
                .totp
                .activate(user, 10, vec![[3; 32]])
                .await
                .unwrap()
        );
        assert!(!db.admin().totp.activate(user, 11, vec![]).await.unwrap());
        assert!(matches!(
            db.admin()
                .totp
                .start_enrollment(NewTotpEnrollment {
                    user_id: user,
                    secret_nonce: vec![4; 12],
                    secret_ciphertext: vec![5; 32],
                })
                .await,
            Err(crate::Error::Conflict(_))
        ));

        assert_eq!(
            db.admin()
                .totp
                .advance_counter(user, Some(10), 11)
                .await
                .unwrap(),
            CounterAdvance::Advanced
        );
        assert_eq!(
            db.admin()
                .totp
                .advance_counter(user, Some(10), 11)
                .await
                .unwrap(),
            CounterAdvance::Replayed
        );
        assert_eq!(
            db.admin()
                .totp
                .advance_counter(user, Some(11), 10)
                .await
                .unwrap(),
            CounterAdvance::Replayed
        );
        assert_eq!(
            db.admin()
                .totp
                .get(user)
                .await
                .unwrap()
                .unwrap()
                .last_counter,
            Some(11)
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn recovery_codes_are_single_use_and_disable_removes_them() {
        let (db, user) = user_with_pending_totp().await;
        let hash = [7; 32];
        assert!(db.admin().totp.activate(user, 1, vec![hash]).await.unwrap());
        assert!(
            db.admin()
                .totp
                .consume_recovery_code(user, &hash)
                .await
                .unwrap()
        );
        assert!(
            !db.admin()
                .totp
                .consume_recovery_code(user, &hash)
                .await
                .unwrap()
        );
        assert!(
            !db.admin()
                .totp
                .consume_recovery_code(user, &[8; 32])
                .await
                .unwrap()
        );

        assert!(db.admin().totp.disable(user).await.unwrap());
        assert!(db.admin().totp.get(user).await.unwrap().is_none());
        assert!(!db.admin().totp.disable(user).await.unwrap());
        assert_eq!(
            db.admin()
                .totp
                .advance_counter(user, Some(1), 2)
                .await
                .unwrap(),
            CounterAdvance::NotEnabled
        );
    }
}

#[cfg(test)]
mod users {
    use super::*;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn create_then_get_and_conflict() {
        let db = sqlite_db().await;
        let id = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"hash"))
            .await
            .expect("create");
        let fetched = db
            .admin()
            .users
            .get_by_id(id)
            .await
            .expect("get")
            .expect("row exists");
        assert_eq!(fetched.email, "alice@example.com");
        assert_eq!(fetched.provider, "local");
        let dup = db
            .admin()
            .users
            .create("ALICE@example.com", "Alice2", "local", Some(b"hash"))
            .await;
        assert!(matches!(dup, Err(crate::Error::Conflict(_))));
        let by_email = db
            .admin()
            .users
            .get_by_email("Alice@Example.COM")
            .await
            .expect("get_by_email")
            .expect("row");
        assert_eq!(by_email.id, id);
        let affected = db
            .admin()
            .users
            .set_password(id, b"new-hash")
            .await
            .expect("set");
        assert_eq!(affected, 1);
        let deleted = db.admin().users.delete(id).await.expect("delete");
        assert_eq!(deleted, 1);
        assert!(db.admin().users.get_by_id(id).await.expect("get").is_none());
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn list_and_count_by_provider() {
        let db = sqlite_db().await;
        db.admin()
            .users
            .create("a@x", "A", "local", Some(b"h"))
            .await
            .unwrap();
        db.admin()
            .users
            .create("b@x", "B", "local", Some(b"h"))
            .await
            .unwrap();
        db.admin()
            .users
            .create("c@x", "C", "oidc:foo", None)
            .await
            .unwrap();
        let all = db.admin().users.list(None).await.expect("list");
        assert_eq!(all.len(), 3);
        let locals = db
            .admin()
            .users
            .list(Some("local"))
            .await
            .expect("list locals");
        assert_eq!(locals.len(), 2);
        let local_count = db
            .admin()
            .users
            .count_by_provider("local")
            .await
            .expect("count");
        assert_eq!(local_count, 2);
    }
}

#[cfg(test)]
mod chat_sessions {
    use super::*;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_bind_and_verify() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let scoped = db.for_user(user).chat_sessions();
        let session = Uuid::new_v4();
        scoped.bind(session).await.expect("bind");
        scoped.touch_and_verify(session).await.expect("verify ok");
        let other = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let other_scoped = db.for_user(other).chat_sessions();
        let res = other_scoped.touch_and_verify(session).await;
        assert!(
            matches!(
                res,
                Err(crate::chat_sessions::ChatSessionError::NotBound(_, _))
            ),
            "wrong user must surface NotBound, got {res:?}"
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn worktree_binding_round_trips_and_is_user_scoped() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("wt-alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let scoped = db.for_user(user).chat_sessions();
        let session = Uuid::new_v4();
        scoped.bind(session).await.expect("bind");

        assert_eq!(
            scoped.get_worktree(&session.to_string()).await.unwrap(),
            None,
            "a fresh session has no worktree binding"
        );

        let row = r#"{"dest":"demo","name":"wt-session"}"#;
        let updated = scoped
            .set_worktree(&session.to_string(), Some(row))
            .await
            .unwrap();
        assert_eq!(updated, 1);
        assert_eq!(
            scoped.get_worktree(&session.to_string()).await.unwrap(),
            Some(row.to_string())
        );

        let listed = scoped.list(10).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .find(|s| s.id == session)
                .and_then(|s| s.worktree.as_deref()),
            Some(row)
        );

        let other = db
            .admin()
            .users
            .create("wt-bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let other_scoped = db.for_user(other).chat_sessions();
        assert_eq!(
            other_scoped
                .get_worktree(&session.to_string())
                .await
                .unwrap(),
            None,
            "a foreign session reads as unbound"
        );
        let updated = other_scoped
            .set_worktree(&session.to_string(), None)
            .await
            .unwrap();
        assert_eq!(updated, 0, "a foreign write must affect no row");
        assert_eq!(
            scoped.get_worktree(&session.to_string()).await.unwrap(),
            Some(row.to_string()),
            "the owner's binding must survive the foreign write"
        );

        let updated = scoped
            .set_worktree(&session.to_string(), None)
            .await
            .unwrap();
        assert_eq!(updated, 1);
        assert_eq!(
            scoped.get_worktree(&session.to_string()).await.unwrap(),
            None
        );
    }
}

#[cfg(test)]
mod preferences {
    use super::*;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_get_default_then_upsert() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let scoped = db.for_user(user).preferences();
        let prefs = scoped.get().await.expect("default prefs");
        assert!(!prefs.share_location_enabled);
        assert!(!prefs.share_timezone_enabled);
        assert!(
            prefs.reply_language.is_none(),
            "default reply_language is None (Auto)"
        );
        let updated = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: true,
                share_timezone_enabled: false,
                reply_language: None,
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(updated.share_location_enabled);
        assert!(!updated.share_timezone_enabled);
        assert!(updated.reply_language.is_none());
        assert!(updated.additional_instructions.is_none());
        assert!(updated.temperature.is_none());
        assert!(!updated.memory_enabled);
        let reread = scoped.get().await.expect("reread");
        assert!(reread.share_location_enabled);
        assert!(!reread.share_timezone_enabled);
        assert!(reread.reply_language.is_none());
        assert!(reread.additional_instructions.is_none());
        assert!(reread.temperature.is_none());
        assert!(!reread.memory_enabled);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_views_are_isolated_per_user() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        db.for_user(alice)
            .preferences()
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: true,
                share_timezone_enabled: false,
                reply_language: Some("fr".into()),
                additional_instructions: None,
                temperature: None,
                memory_enabled: true,
                ..Default::default()
            })
            .await
            .unwrap();
        db.for_user(bob)
            .preferences()
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: true,
                reply_language: None,
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .unwrap();
        let alice_prefs = db.for_user(alice).preferences().get().await.unwrap();
        let bob_prefs = db.for_user(bob).preferences().get().await.unwrap();
        assert!(alice_prefs.share_location_enabled);
        assert!(!alice_prefs.share_timezone_enabled);
        assert_eq!(alice_prefs.reply_language.as_deref(), Some("fr"));
        assert!(alice_prefs.memory_enabled);
        assert!(!bob_prefs.share_location_enabled);
        assert!(bob_prefs.share_timezone_enabled);
        assert!(bob_prefs.reply_language.is_none());
        assert!(!bob_prefs.memory_enabled);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn reply_language_round_trips_some_then_none() {
        // Confirms the new column (added in) round-trips
        // both `Some(...)` and `None` so a user can switch between
        // "Auto" and an explicit language without losing the boolean
        // opt-ins. The HTTP handler (`PutPreferencesBody`) enforces the
        // same full-triple contract; this test pins the storage side.
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("lang@example.com", "Lang", "local", Some(b"h"))
            .await
            .unwrap();
        let scoped = db.for_user(user).preferences();

        let updated = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: Some("es".into()),
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .expect("upsert with Some");
        assert_eq!(updated.reply_language.as_deref(), Some("es"));
        assert!(!updated.memory_enabled);

        let reread = scoped.get().await.expect("reread Some");
        assert_eq!(reread.reply_language.as_deref(), Some("es"));
        assert!(!reread.share_location_enabled);
        assert!(!reread.share_timezone_enabled);
        assert!(!reread.memory_enabled);

        // Clearing the language (PUT with `null`) must NOT touch the
        // boolean opt-ins — the row is a strict atomic replace of the
        // triple, not a partial update.
        let cleared = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: true,
                share_timezone_enabled: true,
                reply_language: None,
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .expect("upsert with None");
        assert!(cleared.reply_language.is_none());
        assert!(cleared.share_location_enabled);
        assert!(cleared.share_timezone_enabled);
        assert!(!cleared.memory_enabled);
        let reread = scoped.get().await.expect("reread None");
        assert!(reread.reply_language.is_none());
        assert!(reread.share_location_enabled);
        assert!(reread.share_timezone_enabled);
        assert!(!reread.memory_enabled);
    }

    #[cfg(feature = "db-postgres")]
    #[tokio::test]
    #[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
    async fn postgres_parity_reply_language_round_trip() {
        let db = pg_or_skip!();
        let user = db
            .admin()
            .users
            .create("pg-lang@example.com", "PG", "local", Some(b"h"))
            .await
            .unwrap();
        let scoped = db.for_user(user).preferences();
        let updated = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: Some("ja".into()),
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .expect("pg upsert Some");
        assert_eq!(updated.reply_language.as_deref(), Some("ja"));
        let cleared = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: None,
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .expect("pg upsert None");
        assert!(cleared.reply_language.is_none());
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn llm_settings_round_trip_some_then_none() {
        // Confirms the migration-0008 columns (`additional_instructions`,
        // `temperature`) round-trip both `Some(...)` and `None`. The HTTP
        // handler (`PutPreferencesBody`) treats both as legitimate wire
        // values — `null` JSON is the "use the proxy default" signal,
        // a non-empty string / finite number is the explicit user choice.
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("llm@example.com", "LLM", "local", Some(b"h"))
            .await
            .unwrap();
        let scoped = db.for_user(user).preferences();

        let updated = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: None,
                additional_instructions: Some("Reply concisely.".to_string()),
                temperature: Some(0.5),
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .expect("upsert with Some");
        assert_eq!(
            updated.additional_instructions.as_deref(),
            Some("Reply concisely.")
        );
        assert_eq!(updated.temperature, Some(0.5));
        assert!(!updated.memory_enabled);

        let reread = scoped.get().await.expect("reread Some");
        assert_eq!(
            reread.additional_instructions.as_deref(),
            Some("Reply concisely.")
        );
        assert_eq!(reread.temperature, Some(0.5));
        assert!(!reread.share_location_enabled);
        assert!(!reread.share_timezone_enabled);
        assert!(!reread.memory_enabled);

        // Clearing both (PUT with `null`) must NOT touch the boolean
        // opt-ins or the reply language — the row is a strict atomic
        // replace of the quintuple, not a partial update.
        let cleared = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: true,
                share_timezone_enabled: true,
                reply_language: Some("fr".into()),
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .expect("upsert with None");
        assert!(cleared.additional_instructions.is_none());
        assert!(cleared.temperature.is_none());
        assert!(cleared.share_location_enabled);
        assert!(cleared.share_timezone_enabled);
        assert!(!cleared.memory_enabled);
        assert_eq!(cleared.reply_language.as_deref(), Some("fr"));

        let reread = scoped.get().await.expect("reread None");
        assert!(reread.additional_instructions.is_none());
        assert!(reread.temperature.is_none());
        assert!(reread.share_location_enabled);
        assert!(reread.share_timezone_enabled);
        assert!(!reread.memory_enabled);
        assert_eq!(reread.reply_language.as_deref(), Some("fr"));
    }

    #[cfg(feature = "db-postgres")]
    #[tokio::test]
    #[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
    async fn postgres_parity_llm_settings_round_trip() {
        let db = pg_or_skip!();
        let user = db
            .admin()
            .users
            .create("pg-llm@example.com", "PG-LLM", "local", Some(b"h"))
            .await
            .unwrap();
        let scoped = db.for_user(user).preferences();
        let updated = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: None,
                additional_instructions: Some("Be terse.".to_string()),
                temperature: Some(0.3),
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .expect("pg upsert Some");
        assert_eq!(
            updated.additional_instructions.as_deref(),
            Some("Be terse.")
        );
        // Floating-point equality is fragile across encodings; we
        // assert on the bit-pattern via `(v - target).abs() < eps`
        // instead so a future change to `f64` doesn't break the
        // parity check.
        let t = updated.temperature.expect("temperature round-trip");
        assert!((t - 0.3_f32).abs() < 1e-5);
        assert!(!updated.memory_enabled);
        let cleared = scoped
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: None,
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                ..Default::default()
            })
            .await
            .expect("pg upsert None");
        assert!(cleared.additional_instructions.is_none());
        assert!(cleared.temperature.is_none());
        assert!(!cleared.memory_enabled);
    }
}

#[cfg(test)]
mod passkeys {
    use super::*;
    use crate::types::NewPasskeyRecord;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_list_filters_by_user() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        for i in 0..2 {
            db.admin()
                .passkeys
                .insert(NewPasskeyRecord {
                    id: Uuid::new_v4(),
                    user_id: alice,
                    credential_id: vec![i as u8, 0xaa, 0xbb],
                    public_key: vec![0x10, 0x20, 0x30],
                    counter: 0,
                    transports: "internal".to_string(),
                    aaguid: None,
                })
                .await
                .unwrap();
        }
        db.admin()
            .passkeys
            .insert(NewPasskeyRecord {
                id: Uuid::new_v4(),
                user_id: bob,
                credential_id: vec![0xff, 0xee, 0xdd],
                public_key: vec![0x40, 0x50, 0x60],
                counter: 0,
                transports: "internal".to_string(),
                aaguid: None,
            })
            .await
            .unwrap();
        let alice_keys = db.for_user(alice).passkeys().list().await.unwrap();
        let bob_keys = db.for_user(bob).passkeys().list().await.unwrap();
        assert_eq!(alice_keys.len(), 2);
        assert_eq!(bob_keys.len(), 1);
        assert!(alice_keys.iter().all(|p| p.user_id == alice));
        assert!(bob_keys.iter().all(|p| p.user_id == bob));
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_delete_all_only_removes_bound_users_rows() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        for i in 0..2 {
            db.admin()
                .passkeys
                .insert(NewPasskeyRecord {
                    id: Uuid::new_v4(),
                    user_id: alice,
                    credential_id: vec![i as u8, 0xaa, 0xbb],
                    public_key: vec![0x10, 0x20, 0x30],
                    counter: 0,
                    transports: "internal".to_string(),
                    aaguid: None,
                })
                .await
                .unwrap();
        }
        db.admin()
            .passkeys
            .insert(NewPasskeyRecord {
                id: Uuid::new_v4(),
                user_id: bob,
                credential_id: vec![0xff, 0xee, 0xdd],
                public_key: vec![0x40, 0x50, 0x60],
                counter: 0,
                transports: "internal".to_string(),
                aaguid: None,
            })
            .await
            .unwrap();
        let deleted = db.for_user(alice).passkeys().delete_all().await.unwrap();
        assert_eq!(deleted, 2, "only Alice's two rows are removed");
        let bob_keys = db.for_user(bob).passkeys().list().await.unwrap();
        assert_eq!(bob_keys.len(), 1, "Bob's row must survive");
        let alice_keys = db.for_user(alice).passkeys().list().await.unwrap();
        assert!(alice_keys.is_empty());
    }
}

#[cfg(test)]
mod sessions {
    use super::*;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_delete_all_and_count() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        for _ in 0..3 {
            db.admin()
                .sessions
                .create(alice, std::time::Duration::from_secs(60), None, None)
                .await
                .unwrap();
        }
        db.admin()
            .sessions
            .create(bob, std::time::Duration::from_secs(60), None, None)
            .await
            .unwrap();
        let alice_scoped = db.for_user(alice).sessions();
        assert_eq!(alice_scoped.count().await.unwrap(), 3);
        let deleted = alice_scoped.delete_all().await.unwrap();
        assert_eq!(deleted, 3);
        assert_eq!(alice_scoped.count().await.unwrap(), 0);
        assert_eq!(db.for_user(bob).sessions().count().await.unwrap(), 1);
    }
}

#[cfg(test)]
mod chat_tool_events {
    use super::*;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn append_round_trips_duration_ms() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let session = Uuid::new_v4();
        db.for_user(alice)
            .chat_sessions()
            .bind(session)
            .await
            .unwrap();
        let events = db.for_user(alice).chat_tool_events();

        let ran = events
            .append(
                session,
                crate::chat_tool_events::NewToolEvent {
                    id: Uuid::new_v4(),
                    tool_call_id: "call_1".into(),
                    name: "local_exec".into(),
                    ok: true,
                    content_full: "{}".into(),
                    content_llm: "{}".into(),
                    duration_ms: Some(1234),
                    decision: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(ran.duration_ms, Some(1234));
        assert_eq!(ran.decision, None);

        let refused = events
            .append(
                session,
                crate::chat_tool_events::NewToolEvent {
                    id: Uuid::new_v4(),
                    tool_call_id: "call_2".into(),
                    name: "<denied>".into(),
                    ok: false,
                    content_full: "{}".into(),
                    content_llm: "{}".into(),
                    duration_ms: None,
                    decision: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(refused.duration_ms, None);

        // N5 (P0-1): a sibling dropped by a gated round is persisted
        // with `decision: "dropped"` and round-trips through `list`.
        let dropped = events
            .append(
                session,
                crate::chat_tool_events::NewToolEvent {
                    id: Uuid::new_v4(),
                    tool_call_id: "call_3".into(),
                    name: "local_grep".into(),
                    ok: false,
                    content_full: "dropped".into(),
                    content_llm: "dropped".into(),
                    duration_ms: None,
                    decision: Some("dropped".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(dropped.decision.as_deref(), Some("dropped"));

        let listed = events.list(session).await.unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].duration_ms, Some(1234));
        assert_eq!(listed[1].duration_ms, None);
        assert_eq!(listed[2].decision.as_deref(), Some("dropped"));
    }
}

#[cfg(test)]
mod documents {
    use super::*;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_insert_list_delete() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let docs = db.for_user(user).documents();
        let session = Uuid::new_v4();
        let id = Uuid::new_v4();
        docs.insert(
            id,
            session,
            "test.txt",
            "text/plain",
            42,
            100,
            None,
            "/tmp/test.txt",
            None,
        )
        .await
        .expect("insert");
        assert_eq!(docs.count_for_session(session).await.unwrap(), 1);
        let listed = docs.list_for_session(session).await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].original_name, "test.txt");
        let other = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let other_docs = db.for_user(other).documents();
        assert_eq!(other_docs.count_for_session(session).await.unwrap(), 0);
        assert!(
            other_docs
                .get_for_session(id, session)
                .await
                .expect("get")
                .is_none()
        );
        let path = docs.delete(id, session).await.expect("delete");
        assert_eq!(path.expect("path").to_string_lossy(), "/tmp/test.txt");
        assert_eq!(docs.count_for_session(session).await.unwrap(), 0);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn find_by_original_name_session_scoped_and_most_recent_wins() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let docs = db.for_user(alice).documents();
        let session = Uuid::new_v4();
        let id_old = Uuid::new_v4();
        let id_new = Uuid::new_v4();
        // Two rows, same filename, same session. The new insert
        // wins by `created_at DESC`. We sleep briefly between the
        // two inserts so the schema's `created_at` is strictly
        // different — otherwise both rows end up with the same
        // second-precision timestamp and the SQL tie-break falls
        // on the UUID, which is random for UUIDv4 and makes the
        // test flaky.
        docs.insert(
            id_old,
            session,
            "report.pdf",
            "application/pdf",
            10,
            0,
            Some(1),
            "/tmp/old",
            None,
        )
        .await
        .expect("insert old");
        tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
        docs.insert(
            id_new,
            session,
            "report.pdf",
            "application/pdf",
            20,
            0,
            Some(2),
            "/tmp/new",
            None,
        )
        .await
        .expect("insert new");
        let hit = docs
            .find_by_original_name(session, "report.pdf")
            .await
            .expect("lookup")
            .expect("must hit");
        assert_eq!(
            hit.id, id_new,
            "most recent insert must win (got {:?}, expected {:?})",
            hit.id, id_new
        );

        let hit2 = docs
            .find_by_original_name(session, "report.pdf")
            .await
            .expect("lookup 2")
            .expect("must hit");
        assert_eq!(hit.id, hit2.id, "filename lookup must be deterministic");

        let other_session = Uuid::new_v4();
        assert!(
            docs.find_by_original_name(other_session, "report.pdf")
                .await
                .expect("lookup")
                .is_none(),
            "filename lookup must be session-scoped"
        );

        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let bob_docs = db.for_user(bob).documents();
        assert!(
            bob_docs
                .find_by_original_name(session, "report.pdf")
                .await
                .expect("lookup")
                .is_none(),
            "filename lookup must be user-scoped"
        );

        assert!(
            docs.find_by_original_name(session, "nope.pdf")
                .await
                .expect("lookup")
                .is_none()
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn sweep_older_than_is_admin_only() {
        // Sweep lives on the unscoped repository; the scoped view
        // does NOT expose it (a per-user route handler must never
        // trigger a global sweep).
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let session = Uuid::new_v4();
        let id = Uuid::new_v4();
        db.admin()
            .documents
            .insert(
                id,
                session,
                user,
                "x.txt",
                "text/plain",
                1,
                1,
                None,
                "/tmp/x",
                None,
            )
            .await
            .expect("insert");
        let swept = db
            .admin()
            .documents
            .sweep_older_than(std::time::Duration::from_nanos(1))
            .await
            .expect("sweep");
        assert_eq!(swept.len(), 1);
        assert_eq!(swept[0].id, id);
    }
}

#[cfg(test)]
mod credentials {
    use super::*;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_upsert_fetch_list_delete() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let creds = db.for_user(user).credentials();
        let nonce1 = vec![0xAA; 12];
        let nonce2 = vec![0xBB; 12];
        creds
            .upsert(
                "github",
                &[
                    ("token".to_string(), nonce1.clone(), vec![1, 2, 3]),
                    ("secret".to_string(), nonce2.clone(), vec![4, 5, 6]),
                ],
            )
            .await
            .expect("upsert");
        let keys = creds.list_field_keys("github").await.expect("list");
        assert_eq!(keys, vec!["secret".to_string(), "token".to_string()]);
        let row = creds
            .fetch("github", "token")
            .await
            .expect("fetch")
            .expect("row");
        assert_eq!(row.nonce, nonce1);
        assert_eq!(row.ciphertext, vec![1, 2, 3]);
        creds
            .upsert("github", &[("only".to_string(), nonce1.clone(), vec![9])])
            .await
            .expect("upsert 2");
        let keys = creds.list_field_keys("github").await.expect("list 2");
        assert_eq!(keys, vec!["only".to_string()]);
        let other = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let other_creds = db.for_user(other).credentials();
        assert!(
            other_creds
                .fetch("github", "only")
                .await
                .expect("fetch")
                .is_none()
        );
        let deleted = creds.delete_service("github").await.expect("delete");
        assert_eq!(deleted, 1);
        assert!(
            creds
                .fetch("github", "only")
                .await
                .expect("fetch")
                .is_none()
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn merge_fields_updates_only_listed_fields() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("carol@example.com", "Carol", "local", Some(b"h"))
            .await
            .unwrap();
        let creds = db.for_user(user).credentials();
        let n1 = vec![0x11; 12];
        creds
            .upsert(
                "shortcut",
                &[
                    ("api_token".to_string(), n1.clone(), vec![1]),
                    ("username".to_string(), vec![0x22; 12], vec![2]),
                ],
            )
            .await
            .expect("upsert");
        // merge_fields inserts the OAuth rows and leaves the
        // pre-existing rows untouched (unlike `upsert`, which
        // would have deleted them).
        creds
            .merge_fields(
                "shortcut",
                &[
                    ("access_token".to_string(), vec![0x33; 12], vec![3]),
                    ("refresh_token".to_string(), vec![0x44; 12], vec![4]),
                ],
            )
            .await
            .expect("merge");
        let mut keys = creds.list_field_keys("shortcut").await.expect("list");
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "access_token".to_string(),
                "api_token".to_string(),
                "refresh_token".to_string(),
                "username".to_string()
            ]
        );
        let row = creds
            .fetch("shortcut", "api_token")
            .await
            .expect("fetch")
            .expect("row survives");
        assert_eq!(row.ciphertext, vec![1]);
        creds
            .merge_fields(
                "shortcut",
                &[("access_token".to_string(), vec![0x55; 12], vec![5])],
            )
            .await
            .expect("merge 2");
        let row = creds
            .fetch("shortcut", "access_token")
            .await
            .expect("fetch 2")
            .expect("row");
        assert_eq!(row.ciphertext, vec![5]);
        assert_eq!(row.nonce, vec![0x55; 12]);
        assert_eq!(creds.list_field_keys("shortcut").await.expect("l").len(), 4);
        let err = creds
            .merge_fields("shortcut", &[("x".to_string(), vec![0x00; 3], vec![9])])
            .await;
        assert!(matches!(err, Err(crate::Error::BadRequest(_))));
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn delete_fields_removes_only_listed_keys() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("dave@example.com", "Dave", "local", Some(b"h"))
            .await
            .unwrap();
        let creds = db.for_user(user).credentials();
        creds
            .upsert(
                "shortcut",
                &[
                    ("api_token".to_string(), vec![0x11; 12], vec![1]),
                    ("access_token".to_string(), vec![0x22; 12], vec![2]),
                    ("refresh_token".to_string(), vec![0x33; 12], vec![3]),
                ],
            )
            .await
            .expect("upsert");
        let removed = creds
            .delete_fields(
                "shortcut",
                &["access_token".to_string(), "refresh_token".to_string()],
            )
            .await
            .expect("delete_fields");
        assert_eq!(removed, 2);
        let mut keys = creds.list_field_keys("shortcut").await.expect("list");
        keys.sort();
        assert_eq!(keys, vec!["api_token".to_string()]);
        let removed = creds
            .delete_fields("shortcut", &["nope".to_string()])
            .await
            .expect("delete_fields 2");
        assert_eq!(removed, 0);
    }
}

/// Run the full SQLite suite against Postgres when
/// `NAGENT_TEST_PG_URL` is set . Each test carries
/// `#[ignore]` so the local `cargo test` loop stays fast; the CI
/// Postgres job runs them via `cargo test -- --include-ignored`.
#[cfg(feature = "db-postgres")]
#[tokio::test]
#[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
async fn postgres_parity_create_user() {
    let db = pg_or_skip!();
    let id = db
        .admin()
        .users
        .create("pg@example.com", "PG", "local", Some(b"h"))
        .await
        .expect("pg create");
    let fetched = db
        .admin()
        .users
        .get_by_id(id)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(fetched.email, "pg@example.com");
}

#[cfg(feature = "db-postgres")]
#[tokio::test]
#[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
async fn postgres_parity_documents_scoped() {
    let db = pg_or_skip!();
    let user = db
        .admin()
        .users
        .create("pg-doc@example.com", "PG", "local", Some(b"h"))
        .await
        .unwrap();
    let docs = db.for_user(user).documents();
    let session = Uuid::new_v4();
    let id = Uuid::new_v4();
    docs.insert(
        id,
        session,
        "x.txt",
        "text/plain",
        1,
        1,
        None,
        "/tmp/x",
        None,
    )
    .await
    .expect("pg insert");
    assert_eq!(docs.count_for_session(session).await.unwrap(), 1);
    let path = docs.delete(id, session).await.expect("delete");
    assert!(path.is_some());
}

#[cfg(feature = "db-postgres")]
#[tokio::test]
#[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
async fn postgres_parity_find_by_original_name() {
    let db = pg_or_skip!();
    let user = db
        .admin()
        .users
        .create("pg-fbn@example.com", "PG", "local", Some(b"h"))
        .await
        .unwrap();
    let docs = db.for_user(user).documents();
    let session = Uuid::new_v4();
    docs.insert(
        Uuid::new_v4(),
        session,
        "report.pdf",
        "application/pdf",
        10,
        0,
        Some(1),
        "/tmp/old",
        None,
    )
    .await
    .expect("insert old");
    let id_new = Uuid::new_v4();
    docs.insert(
        id_new,
        session,
        "report.pdf",
        "application/pdf",
        20,
        0,
        Some(2),
        "/tmp/new",
        None,
    )
    .await
    .expect("insert new");
    let hit = docs
        .find_by_original_name(session, "report.pdf")
        .await
        .expect("lookup")
        .expect("hit");
    assert_eq!(hit.id, id_new);
}

#[cfg(feature = "db-postgres")]
#[tokio::test]
#[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
async fn postgres_parity_credentials_scoped() {
    let db = pg_or_skip!();
    let user = db
        .admin()
        .users
        .create("pg-cred@example.com", "PG", "local", Some(b"h"))
        .await
        .unwrap();
    let creds = db.for_user(user).credentials();
    let nonce = vec![0xCC; 12];
    creds
        .upsert("svc", &[("k".to_string(), nonce.clone(), vec![1])])
        .await
        .expect("pg upsert");
    let row = creds.fetch("svc", "k").await.expect("fetch").expect("row");
    assert_eq!(row.nonce, nonce);
}

#[cfg(test)]
mod memories {
    use super::*;

    use crate::types::NewMemoryRequest;

    fn sample(
        subject: &str,
        predicate: &str,
        value_ct: &[u8],
        confidence: f32,
        tags: &str,
    ) -> NewMemoryRequest {
        NewMemoryRequest {
            subject: subject.into(),
            predicate: predicate.into(),
            value_nonce: vec![0xAA; 12],
            value_ciphertext: value_ct.to_vec(),
            notes_nonce: None,
            notes_ciphertext: None,
            tags: tags.into(),
            confidence,
            source_session_id: None,
            source_kind: "user_stated".into(),
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_store_dedup_replaces_existing_row() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("dedup@example.com", "Dedup", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        let id1 = mem
            .upsert(sample("doctor", "name", b"first", 1.0, ""))
            .await
            .expect("first upsert");
        let id2 = mem
            .upsert(sample("doctor", "name", b"second", 0.7, ""))
            .await
            .expect("second upsert");
        assert_eq!(id1, id2, "dedup keeps the existing row id");
        let rows = mem.recall(None, None, None, 64).await.expect("recall");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].value_ciphertext, b"second");
        assert!((rows[0].confidence - 0.7).abs() < 1e-5);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_store_isolates_per_user() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        db.for_user(alice)
            .memories()
            .upsert(sample("doctor", "name", b"a-doc", 1.0, ""))
            .await
            .unwrap();
        let bob_rows = db
            .for_user(bob)
            .memories()
            .recall(None, None, None, 64)
            .await
            .unwrap();
        assert!(bob_rows.is_empty());
        let alice_rows = db
            .for_user(alice)
            .memories()
            .recall(None, None, None, 64)
            .await
            .unwrap();
        assert_eq!(alice_rows.len(), 1);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_recall_filters_subject_predicate_and_tag() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("filter@example.com", "Filter", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        mem.upsert(sample("doctor", "name", b"doc-1", 1.0, "medical"))
            .await
            .unwrap();
        mem.upsert(sample("allergy", "type", b"penicillin", 1.0, "medical"))
            .await
            .unwrap();
        mem.upsert(sample("wife", "name", b"Alice", 0.9, "family"))
            .await
            .unwrap();

        let r = mem.recall(Some("doctor"), None, None, 64).await.unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].subject, "doctor");
        let r = mem.recall(None, Some("type"), None, 64).await.unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].predicate, "type");
        let r = mem.recall(None, None, Some("family"), 64).await.unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].subject, "wife");
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_recall_respects_limit_and_orders_by_confidence() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("limit@example.com", "Limit", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        // 12 rows with distinct (subject, predicate) pairs so the
        // dedup upsert doesn't collapse — and with descending
        // confidence so the order check is meaningful. The limit
        // is enforced first (LIMIT 5).
        for i in 0..12 {
            let conf = 1.0 - (i as f32) * 0.05;
            mem.upsert(sample(
                &format!("subject-{i}"),
                "name",
                format!("v-{i}").as_bytes(),
                conf,
                "",
            ))
            .await
            .unwrap();
        }
        let rows = mem.recall(None, None, None, 5).await.unwrap();
        assert_eq!(rows.len(), 5);
        let confidences: Vec<f32> = rows.iter().map(|r| r.confidence).collect();
        let mut sorted = confidences.clone();
        sorted.sort_by(|a, b| b.partial_cmp(a).unwrap());
        assert_eq!(confidences, sorted, "recall returns confidence-DESC order");
        // And the bound: a `limit` larger than RECALL_HARD_LIMIT
        // still returns at most RECALL_HARD_LIMIT rows.
        let big = mem.recall(None, None, None, 10_000).await.unwrap();
        assert_eq!(big.len(), crate::memories::RECALL_HARD_LIMIT.min(12));
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_recall_bumps_last_used_at() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("recency@example.com", "Recency", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        mem.upsert(sample("doctor", "name", b"doc", 1.0, ""))
            .await
            .unwrap();
        let pre = mem
            .list_meta(64)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.subject == "doctor")
            .expect("row");
        assert!(pre.last_used_at.is_none());
        let _ = mem.recall(None, None, None, 64).await.unwrap();
        let post = mem
            .list_meta(64)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.subject == "doctor")
            .expect("row");
        assert!(post.last_used_at.is_some());
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_forget_scoped_to_user() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let id = db
            .for_user(alice)
            .memories()
            .upsert(sample("doctor", "name", b"x", 1.0, ""))
            .await
            .unwrap();
        // Bob forgetting Alice's row returns Ok(0): the row exists
        // but Bob cannot see / delete it.
        let deleted = db.for_user(bob).memories().forget(id).await.unwrap();
        assert_eq!(deleted, 0);
        let alice_rows = db
            .for_user(alice)
            .memories()
            .recall(None, None, None, 64)
            .await
            .unwrap();
        assert_eq!(alice_rows.len(), 1);
        let deleted = db.for_user(alice).memories().forget(id).await.unwrap();
        assert_eq!(deleted, 1);
        let after = db
            .for_user(alice)
            .memories()
            .recall(None, None, None, 64)
            .await
            .unwrap();
        assert!(after.is_empty());
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_value_round_trip_preserves_bytes() {
        // The repository stores ciphertext verbatim and returns it
        // verbatim; this test pins the bytes so a future change
        // (e.g. accidentally hashing the value) is caught.
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("roundtrip@example.com", "RT", "local", Some(b"h"))
            .await
            .unwrap();
        let payload = b"the secret of life is 42, with padding \x00\x01\x02\x03";
        let id = db
            .for_user(user)
            .memories()
            .upsert(sample("answer", "value", payload, 1.0, ""))
            .await
            .unwrap();
        let rows = db
            .for_user(user)
            .memories()
            .recall(None, None, None, 64)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].value_ciphertext, payload);
        assert_eq!(rows[0].value_nonce, vec![0xAA; 12]);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_list_all_caps_and_carries_ciphertext() {
        // PM3 consolidation scan: full rows (ciphertext included),
        // capped at the caller's limit.
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("listall@example.com", "ListAll", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        for i in 0..3 {
            mem.upsert(sample(
                "fact",
                &format!("p{i}"),
                format!("v{i}").as_bytes(),
                1.0,
                "",
            ))
            .await
            .unwrap();
        }
        let capped = mem.list_all(2).await.expect("list_all");
        assert_eq!(capped.len(), 2, "the caller's limit caps the scan");
        for row in &capped {
            assert!(!row.value_ciphertext.is_empty(), "ciphertext present");
        }
        let all = mem.list_all(10).await.expect("list_all");
        assert_eq!(all.len(), 3);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_decay_stale_leaves_recently_used_rows_alone() {
        // PM3 decay: rows never recalled (NULL `last_used_at`) decay
        // by the factor down to the floor; rows recalled since the
        // cutoff keep their confidence.
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("decay@example.com", "Decay", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        mem.upsert(sample("doctor", "name", b"alice", 1.0, ""))
            .await
            .unwrap();
        mem.upsert(sample("doctor", "nickname", b"ally", 1.0, ""))
            .await
            .unwrap();
        // Recall "name" → bumps its `last_used_at` to now.
        mem.recall(Some("doctor"), Some("name"), None, 64)
            .await
            .unwrap();

        // Cutoff one hour in the past: the recalled row is fresh, the
        // never-recalled row (NULL) is stale.
        let cutoff = (chrono::Utc::now() - chrono::Duration::hours(1))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        let decayed = mem.decay_stale(0.9, 0.05, &cutoff).await.expect("decay");
        assert_eq!(decayed, 1, "only the stale row decays");

        let rows = mem.list_all(10).await.expect("list_all");
        let fresh = rows.iter().find(|r| r.predicate == "name").unwrap();
        let stale = rows.iter().find(|r| r.predicate == "nickname").unwrap();
        assert!(
            (fresh.confidence - 1.0).abs() < 1e-5,
            "recently used row keeps its confidence"
        );
        assert!(
            (stale.confidence - 0.9).abs() < 1e-5,
            "stale row decayed by the factor"
        );

        // The floor clamps: 0.9 * 0.4 = 0.36 < 0.5, so the second
        // pass lands exactly on the floor.
        mem.decay_stale(0.4, 0.5, &cutoff).await.expect("decay 2");
        let rows = mem.list_all(10).await.expect("list_all");
        let stale = rows.iter().find(|r| r.predicate == "nickname").unwrap();
        assert!(
            (stale.confidence - 0.5).abs() < 1e-5,
            "decay never goes below the floor, got {}",
            stale.confidence
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_revision_round_trip_and_stale_edit() {
        use crate::types::MemoryUpdateRequest;
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("rev@example.com", "Rev", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        let id = mem
            .upsert(sample("doctor", "name", b"Dr. Alice", 1.0, ""))
            .await
            .expect("upsert");

        // The fresh row's revision is its raw created_at token.
        let detail = mem.get_detail(id).await.expect("detail").expect("row");
        assert!(detail.updated_at.is_none());
        let revision = detail.revision.clone();
        assert!(!revision.is_empty());

        // An edit with the current revision succeeds and returns the
        // fresh token; the old token is now stale.
        let new_revision = mem
            .update(
                id,
                MemoryUpdateRequest {
                    subject: "doctor".into(),
                    predicate: "name".into(),
                    tags: "medical".into(),
                    value_nonce: vec![0xBB; 12],
                    value_ciphertext: b"Dr. Alice Bobson".to_vec(),
                    notes_nonce: None,
                    notes_ciphertext: None,
                    confidence: 0.8,
                },
                &revision,
            )
            .await
            .expect("update")
            .expect("fresh revision must update");
        assert_ne!(new_revision, revision);

        // The stale revision is refused (Ok(None)), the row keeps the
        // edited content.
        let stale = mem
            .update(
                id,
                MemoryUpdateRequest {
                    subject: "doctor".into(),
                    predicate: "name".into(),
                    tags: String::new(),
                    value_nonce: vec![0xCC; 12],
                    value_ciphertext: b"overwrite".to_vec(),
                    notes_nonce: None,
                    notes_ciphertext: None,
                    confidence: 1.0,
                },
                &revision,
            )
            .await
            .expect("stale update");
        assert!(stale.is_none(), "a stale revision must not write");
        let after = mem.get_detail(id).await.expect("detail").expect("row");
        assert_eq!(after.value_ciphertext, b"Dr. Alice Bobson");
        assert_eq!(after.revision, new_revision);
        assert!(after.updated_at.is_some());

        // A foreign id is indistinguishable from a missing one.
        let other = db
            .admin()
            .users
            .create("rev2@example.com", "Rev2", "local", Some(b"h"))
            .await
            .unwrap();
        assert!(
            db.for_user(other)
                .memories()
                .get_detail(id)
                .await
                .expect("foreign detail")
                .is_none()
        );
        assert!(
            db.for_user(other)
                .memories()
                .update(
                    id,
                    MemoryUpdateRequest {
                        subject: "x".into(),
                        predicate: "y".into(),
                        tags: String::new(),
                        value_nonce: vec![0xAA; 12],
                        value_ciphertext: b"z".to_vec(),
                        notes_nonce: None,
                        notes_ciphertext: None,
                        confidence: 1.0,
                    },
                    &new_revision,
                )
                .await
                .expect("foreign update")
                .is_none()
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_list_meta_page_filters_and_paginates_deterministically() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("page@example.com", "Page", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        mem.upsert(sample("doctor", "name", b"doc-1", 1.0, "medical"))
            .await
            .unwrap();
        mem.upsert(sample("allergy", "type", b"penicillin", 1.0, "medical"))
            .await
            .unwrap();
        mem.upsert(sample("wife", "name", b"Alice", 0.9, "family"))
            .await
            .unwrap();

        // No query: everything, newest first, stable pagination.
        let page1 = mem.list_meta_page(None, 2, 0).await.expect("page 1");
        assert_eq!(page1.len(), 2);
        let page2 = mem.list_meta_page(None, 2, 2).await.expect("page 2");
        assert_eq!(page2.len(), 1);
        let ids: Vec<Uuid> = page1.iter().chain(page2.iter()).map(|m| m.id).collect();
        assert_eq!(ids.len(), 3);
        // Every row carries a non-empty opaque revision token.
        assert!(
            page1
                .iter()
                .chain(page2.iter())
                .all(|m| !m.revision.is_empty())
        );

        // Taxonomy query: only the `medical` subject/predicate/tag
        // matches.
        let medical = mem
            .list_meta_page(Some("medical"), 10, 0)
            .await
            .expect("medical page");
        assert_eq!(medical.len(), 2);
        assert!(medical.iter().all(|m| m.tags == "medical"));

        // A query matching nothing returns nothing.
        let none = mem
            .list_meta_page(Some("zzz-no-match"), 10, 0)
            .await
            .expect("none page");
        assert!(none.is_empty());
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn memories_list_rows_capped_is_bounded_and_newest_first() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("cap@example.com", "Cap", "local", Some(b"h"))
            .await
            .unwrap();
        let mem = db.for_user(user).memories();
        for i in 0..5 {
            mem.upsert(sample(
                &format!("s{i}"),
                "p",
                format!("v{i}").as_bytes(),
                1.0,
                "",
            ))
            .await
            .unwrap();
        }
        // The repository caps at SEARCH_CANDIDATE_HARD_LIMIT.
        let rows = mem.list_rows_capped(usize::MAX).await.expect("capped rows");
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().all(|r| !r.revision.is_empty()));
        let rows = mem.list_rows_capped(3).await.expect("cap 3");
        assert_eq!(rows.len(), 3, "the cap bounds the candidate set");
    }
}

#[cfg(test)]
mod project_memories {
    use super::*;

    use crate::types::{NewAutomaticDigest, NewProjectMemory, ProjectMemoryUpdateRequest};

    const KEY: &str = "git:github.com/acme/widget";

    fn sample(
        project_key: &str,
        kind: &str,
        content_ct: &[u8],
        confidence: f32,
    ) -> NewProjectMemory {
        NewProjectMemory {
            project_key: project_key.into(),
            kind: kind.into(),
            content_nonce: vec![0xAA; 12],
            content_ciphertext: content_ct.to_vec(),
            confidence,
            source_session_id: None,
            expires_at: None,
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_memories_store_and_recall_round_trip() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("pm@example.com", "PM", "local", Some(b"h"))
            .await
            .unwrap();
        let pm = db.for_user(user).project_memories();
        let id = pm
            .store(sample(KEY, "gotcha", b"build needs MAKEFLAGS=-j4", 1.0))
            .await
            .expect("store");
        let rows = pm.recall(KEY, None, 64).await.expect("recall");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].project_key, KEY);
        assert_eq!(rows[0].kind, "gotcha");
        assert_eq!(rows[0].content_ciphertext, b"build needs MAKEFLAGS=-j4");
        assert_eq!(rows[0].content_nonce, vec![0xAA; 12]);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_memories_isolates_per_user() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        db.for_user(alice)
            .project_memories()
            .store(sample(KEY, "fact", b"a-doc", 1.0))
            .await
            .unwrap();
        let bob_rows = db
            .for_user(bob)
            .project_memories()
            .recall(KEY, None, 64)
            .await
            .unwrap();
        assert!(bob_rows.is_empty(), "bob must not see alice's memory");
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_memories_isolates_per_project_key() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("keys@example.com", "Keys", "local", Some(b"h"))
            .await
            .unwrap();
        let pm = db.for_user(user).project_memories();
        pm.store(sample("git:github.com/acme/one", "fact", b"one", 1.0))
            .await
            .unwrap();
        pm.store(sample("git:github.com/acme/two", "fact", b"two", 1.0))
            .await
            .unwrap();
        let one = pm
            .recall("git:github.com/acme/one", None, 64)
            .await
            .unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].content_ciphertext, b"one");
        let two = pm
            .recall("git:github.com/acme/two", None, 64)
            .await
            .unwrap();
        assert_eq!(two.len(), 1);
        assert_eq!(two[0].content_ciphertext, b"two");
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_memories_recall_filters_kind() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("kind@example.com", "Kind", "local", Some(b"h"))
            .await
            .unwrap();
        let pm = db.for_user(user).project_memories();
        pm.store(sample(KEY, "fact", b"f", 1.0)).await.unwrap();
        pm.store(sample(KEY, "gotcha", b"g", 1.0)).await.unwrap();
        pm.store(sample(KEY, "decision", b"d", 1.0)).await.unwrap();
        let facts = pm.recall(KEY, Some("fact"), 64).await.unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].content_ciphertext, b"f");
        let all = pm.recall(KEY, None, 64).await.unwrap();
        assert_eq!(all.len(), 3);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_memories_recall_orders_by_confidence_and_respects_limit() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("order@example.com", "Order", "local", Some(b"h"))
            .await
            .unwrap();
        let pm = db.for_user(user).project_memories();
        for i in 0..8 {
            let conf = 1.0 - (i as f32) * 0.1;
            pm.store(sample(KEY, "fact", format!("v-{i}").as_bytes(), conf))
                .await
                .unwrap();
        }
        let rows = pm.recall(KEY, None, 3).await.unwrap();
        assert_eq!(rows.len(), 3);
        let confidences: Vec<f32> = rows.iter().map(|r| r.confidence).collect();
        let mut sorted = confidences.clone();
        sorted.sort_by(|a, b| b.partial_cmp(a).unwrap());
        assert_eq!(confidences, sorted, "recall returns confidence-DESC order");
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_memories_forget_scoped_to_user() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let id = db
            .for_user(alice)
            .project_memories()
            .store(sample(KEY, "fact", b"x", 1.0))
            .await
            .unwrap();
        // Bob forgetting Alice's row returns Ok(0): indistinguishable
        // from a non-existent id.
        let deleted = db
            .for_user(bob)
            .project_memories()
            .forget(id)
            .await
            .unwrap();
        assert_eq!(deleted, 0);
        let alice_rows = db
            .for_user(alice)
            .project_memories()
            .recall(KEY, None, 64)
            .await
            .unwrap();
        assert_eq!(alice_rows.len(), 1);
        let deleted = db
            .for_user(alice)
            .project_memories()
            .forget(id)
            .await
            .unwrap();
        assert_eq!(deleted, 1);
    }

    fn digest(project_key: &str, content_ct: &[u8], session: Uuid) -> NewAutomaticDigest {
        NewAutomaticDigest {
            project_key: project_key.into(),
            content_nonce: vec![0xAA; 12],
            content_ciphertext: content_ct.to_vec(),
            confidence: 1.0,
            source_session_id: session,
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn automatic_digest_upsert_is_idempotent_per_session() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("dg@example.com", "Dg", "local", Some(b"h"))
            .await
            .unwrap();
        let session = Uuid::new_v4();
        let pm = db.for_user(user).project_memories();

        let id1 = pm
            .upsert_automatic_digest(digest(KEY, b"v1", session))
            .await
            .expect("upsert 1");
        let id2 = pm
            .upsert_automatic_digest(digest(KEY, b"v2", session))
            .await
            .expect("upsert 2");
        assert_eq!(id1, id2, "a refresh keeps the row identity");

        // Exactly one row, and it carries the latest ciphertext.
        let all = pm.list_meta(None, None, 10, 0).await.expect("list");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].kind, "digest");
        assert_eq!(all[0].origin, "automatic");
        assert!(all[0].updated_at.is_some(), "the refresh stamps updated_at");
        let detail = pm.get_detail(id1).await.expect("detail").expect("row");
        assert_eq!(detail.content_ciphertext, b"v2");
        assert_eq!(detail.source_session_id, Some(session.to_string()));

        // A different session gets its own digest row.
        let other = Uuid::new_v4();
        let id3 = pm
            .upsert_automatic_digest(digest(KEY, b"other", other))
            .await
            .expect("upsert 3");
        assert_ne!(id1, id3);
        let all = pm.list_meta(None, None, 10, 0).await.expect("list");
        assert_eq!(all.len(), 2);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn concurrent_automatic_upserts_keep_one_row() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("dcc@example.com", "Dcc", "local", Some(b"h"))
            .await
            .unwrap();
        let session = Uuid::new_v4();
        let pm = db.for_user(user).project_memories();
        // Two concurrent refreshes of the same (user, project,
        // session): the partial unique index must collapse them into
        // one row instead of a duplicate or a constraint error.
        let (r1, r2) = tokio::join!(
            pm.upsert_automatic_digest(digest(KEY, b"a", session)),
            pm.upsert_automatic_digest(digest(KEY, b"b", session)),
        );
        r1.expect("upsert a");
        r2.expect("upsert b");
        let all = pm.list_meta(None, None, 10, 0).await.expect("list");
        assert_eq!(all.len(), 1, "concurrent refreshes collapse to one row");
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn manual_digest_coexists_with_automatic_and_edit_flips_origin() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("mcd@example.com", "Mcd", "local", Some(b"h"))
            .await
            .unwrap();
        let session = Uuid::new_v4();
        let pm = db.for_user(user).project_memories();

        // A pre-existing manual digest row (the PM1 agent path) for
        // the SAME session must not collide with the automatic upsert:
        // the partial index only covers `origin = 'automatic'`.
        let manual_id = pm
            .store(sample(KEY, "digest", b"curated", 1.0))
            .await
            .expect("manual store");
        let auto_id = pm
            .upsert_automatic_digest(digest(KEY, b"auto", session))
            .await
            .expect("automatic upsert");
        assert_ne!(manual_id, auto_id);
        let all = pm
            .list_meta(Some(KEY), Some("digest"), 10, 0)
            .await
            .unwrap();
        assert_eq!(all.len(), 2, "manual + automatic digests coexist");

        // Editing the automatic digest flips it to `manual`; a later
        // automatic refresh then INSERTS a fresh row instead of
        // overwriting the curated edit.
        let auto_row = pm.get_detail(auto_id).await.unwrap().expect("row");
        let new_rev = pm
            .update(
                auto_id,
                ProjectMemoryUpdateRequest {
                    kind: "digest".into(),
                    content_nonce: vec![0xAA; 12],
                    content_ciphertext: b"curated edit".to_vec(),
                    confidence: 1.0,
                },
                &auto_row.revision,
            )
            .await
            .expect("edit")
            .expect("fresh revision");
        let edited = pm.get_detail(auto_id).await.unwrap().expect("row");
        assert_eq!(edited.origin, "manual");
        assert_eq!(edited.content_ciphertext, b"curated edit");
        assert_eq!(edited.revision, new_rev);

        let auto_id2 = pm
            .upsert_automatic_digest(digest(KEY, b"auto v2", session))
            .await
            .expect("upsert after edit");
        assert_ne!(auto_id, auto_id2, "the refresh creates a fresh row");
        let all = pm
            .list_meta(Some(KEY), Some("digest"), 10, 0)
            .await
            .unwrap();
        assert_eq!(all.len(), 3, "curated edit + fresh automatic + manual");
        let curated = all.iter().find(|m| m.id == auto_id).unwrap();
        assert_eq!(curated.origin, "manual", "the curated edit survives");
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_digest_revision_mismatch_is_refused() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("pdr@example.com", "Pdr", "local", Some(b"h"))
            .await
            .unwrap();
        let pm = db.for_user(user).project_memories();
        let id = pm
            .store(sample(KEY, "fact", b"f", 1.0))
            .await
            .expect("store");
        let row = pm.get_detail(id).await.unwrap().expect("row");
        assert!(row.updated_at.is_none());
        // A wrong expected_revision affects zero rows.
        let out = pm
            .update(
                id,
                ProjectMemoryUpdateRequest {
                    kind: "fact".into(),
                    content_nonce: vec![0xAA; 12],
                    content_ciphertext: b"g".to_vec(),
                    confidence: 1.0,
                },
                "not-the-revision",
            )
            .await
            .expect("update");
        assert!(out.is_none());
        let after = pm.get_detail(id).await.unwrap().expect("row");
        assert_eq!(after.content_ciphertext, b"f");
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn recall_injectable_excludes_digests_and_latest_digest_excludes_session() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("inj@example.com", "Inj", "local", Some(b"h"))
            .await
            .unwrap();
        let pm = db.for_user(user).project_memories();
        let s1 = Uuid::new_v4();
        let s2 = Uuid::new_v4();
        pm.store(sample(KEY, "fact", b"fact-1", 1.0)).await.unwrap();
        pm.upsert_automatic_digest(digest(KEY, b"digest-s1", s1))
            .await
            .unwrap();
        pm.upsert_automatic_digest(digest(KEY, b"digest-s2", s2))
            .await
            .unwrap();

        // The injectable recall drops the digests, keeps the fact.
        let injectable = pm.recall_injectable(KEY, 10).await.expect("injectable");
        assert_eq!(injectable.len(), 1);
        assert_eq!(injectable[0].kind, "fact");
        // The plain recall still sees everything.
        let all = pm.recall(KEY, None, 10).await.expect("recall");
        assert_eq!(all.len(), 3);

        // Handoff lookup: excluding s1 returns the s2 digest (the
        // latest by revision); excluding s2 returns s1's.
        let from_s1 = pm
            .latest_digest_excluding(KEY, Some(&s1.to_string()))
            .await
            .expect("latest")
            .expect("row");
        assert_eq!(from_s1.source_session_id, Some(s2.to_string()));
        let from_s2 = pm
            .latest_digest_excluding(KEY, Some(&s2.to_string()))
            .await
            .expect("latest")
            .expect("row");
        assert_eq!(from_s2.source_session_id, Some(s1.to_string()));
        // No exclusion: the latest of any session.
        let any = pm
            .latest_digest_excluding(KEY, None)
            .await
            .expect("latest")
            .expect("row");
        assert!(any.kind == "digest");
        // A project with no digests returns None.
        let none = pm
            .latest_digest_excluding("git:github.com/other/proj", None)
            .await
            .expect("latest none");
        assert!(none.is_none());
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_summaries_and_list_filters_scope_to_user_and_project() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("sa@example.com", "Sa", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("sb@example.com", "Sb", "local", Some(b"h"))
            .await
            .unwrap();
        let key2 = "git:github.com/acme/other";
        let pm_a = db.for_user(alice).project_memories();
        pm_a.store(sample(KEY, "fact", b"a1", 1.0)).await.unwrap();
        pm_a.store(sample(KEY, "gotcha", b"a2", 1.0)).await.unwrap();
        pm_a.store(sample(key2, "fact", b"a3", 1.0)).await.unwrap();
        db.for_user(bob)
            .project_memories()
            .store(sample(KEY, "fact", b"b1", 1.0))
            .await
            .unwrap();

        let summaries = pm_a.project_summaries().await.expect("summaries");
        assert_eq!(summaries.len(), 2);
        assert!(
            summaries
                .iter()
                .any(|s| s.project_key == KEY && s.count == 2)
        );
        assert!(
            summaries
                .iter()
                .any(|s| s.project_key == key2 && s.count == 1)
        );
        // Bob sees only his own project.
        let bob_summaries = db
            .for_user(bob)
            .project_memories()
            .project_summaries()
            .await
            .expect("bob summaries");
        assert_eq!(bob_summaries.len(), 1);

        // Kind filter + project filter on the metadata list.
        let gotchas = pm_a
            .list_meta(Some(KEY), Some("gotcha"), 10, 0)
            .await
            .expect("gotchas");
        assert_eq!(gotchas.len(), 1);
        let no_key = pm_a.list_meta(None, None, 10, 0).await.expect("all");
        assert_eq!(no_key.len(), 3);
        // Pagination is deterministic: page sizes tile the full set.
        let p1 = pm_a.list_meta(None, None, 2, 0).await.unwrap();
        let p2 = pm_a.list_meta(None, None, 2, 2).await.unwrap();
        assert_eq!(p1.len() + p2.len(), 3);
        // Cross-project search candidates are bounded and scoped.
        let capped = pm_a
            .list_rows_capped(Some(KEY), usize::MAX)
            .await
            .expect("capped");
        assert_eq!(capped.len(), 2);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn project_decay_stale_respects_cutoff_and_floor() {
        let db = sqlite_db().await;
        let user = db
            .admin()
            .users
            .create("pdecay@example.com", "Pdecay", "local", Some(b"h"))
            .await
            .unwrap();
        let pm = db.for_user(user).project_memories();
        let key2 = "git:github.com/acme/other";
        pm.store(sample(KEY, "fact", b"stale", 1.0)).await.unwrap();
        pm.store(sample(key2, "fact", b"fresh", 1.0)).await.unwrap();
        // Recall the second project so its row carries a fresh
        // `last_used_at` — the decay cutoff must leave it alone.
        pm.recall(key2, None, 10).await.expect("recall fresh");

        let cutoff = (chrono::Utc::now() - chrono::Duration::hours(1))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        let decayed = pm.decay_stale(0.9, 0.05, &cutoff).await.expect("decay");
        assert_eq!(decayed, 1, "only the never-recalled row is stale");
        // `list_meta` (not `recall`) for the assertions — recall
        // bumps `last_used_at`, which would mask the second pass.
        let metas = pm.list_meta(Some(KEY), None, 10, 0).await.expect("metas");
        assert!(
            (metas[0].confidence - 0.9).abs() < 1e-5,
            "the stale row decayed by the factor, got {}",
            metas[0].confidence
        );
        // The floor clamps on a second pass.
        pm.decay_stale(0.4, 0.5, &cutoff).await.expect("decay 2");
        let metas = pm.list_meta(Some(KEY), None, 10, 0).await.expect("metas");
        assert!((metas[0].confidence - 0.5).abs() < 1e-5);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn last_migration_reverts_and_reapplies() {
        let db = sqlite_db().await;
        // Every test DB applies the full migration set (baseline +
        // incrementals); reverting to 10 must drop the last
        // incremental (0011, the old 0050 pm2 digests) and re-applying
        // must restore it.
        db.revert_to(10).await.expect("revert 0011");
        let status = db.migration_status().await.expect("status");
        assert!(
            status.pending.iter().any(|m| m.version == 11),
            "0011 must be pending after the revert"
        );
        db.migrate().await.expect("re-apply");
        let status = db.migration_status().await.expect("status");
        assert!(
            status.applied.iter().any(|m| m.version == 11),
            "0011 must be applied again"
        );
    }

    /// C1 squash: a fresh database applies the baseline + the twelve
    /// incrementals (versions 1..=13) and ends with no pending work.
    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn fresh_db_applies_baseline_and_incrementals() {
        let db = sqlite_db().await;
        let status = db.migration_status().await.expect("status");
        assert!(status.pending.is_empty(), "nothing may stay pending");
        assert_eq!(status.highest_applied, Some(13));
        assert_eq!(status.applied.len(), 13);
        let versions: Vec<i64> = status.applied.iter().map(|r| r.version).collect();
        assert_eq!(versions, (1..=13).collect::<Vec<_>>());
        // The baseline owns the whole pre-squash schema — spot-check
        // a table from the old 0001 and one from the old 0040.
        let tables = db
            .raw_query_text_vec(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )
            .await
            .expect("sqlite_master");
        assert!(tables.iter().any(|t| t == "users"), "baseline table");
        assert!(
            tables.iter().any(|t| t == "chat_sessions"),
            "baseline table (chat_sessions_archived target)"
        );
    }
}

#[cfg(test)]
mod github_cache {
    use super::*;
    use crate::types::NewGithubCacheEntry;

    fn entry(
        user: Uuid,
        account: &str,
        tool: &str,
        hash: &str,
        payload: &str,
    ) -> NewGithubCacheEntry {
        NewGithubCacheEntry {
            user_id: user,
            account: account.to_string(),
            tool: tool.to_string(),
            args_hash: hash.to_string(),
            payload: payload.to_string(),
            etag: Some("\"v1\"".to_string()),
            fetched_at: chrono::Utc::now(),
            expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn put_get_upsert_touch_and_scoping() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let cache = &db.admin().github_cache;

        assert!(
            cache
                .get(alice, "default", "github_me", "h1")
                .await
                .unwrap()
                .is_none()
        );

        cache
            .put(&entry(alice, "default", "github_me", "h1", "{\"ok\":true}"))
            .await
            .unwrap();
        let row = cache
            .get(alice, "default", "github_me", "h1")
            .await
            .unwrap()
            .expect("row after put");
        assert_eq!(row.payload, "{\"ok\":true}");
        assert_eq!(row.etag.as_deref(), Some("\"v1\""));
        assert_eq!(row.account, "default");

        let mut e2 = entry(alice, "default", "github_me", "h1", "{\"ok\":2}");
        e2.etag = Some("\"v2\"".to_string());
        cache.put(&e2).await.unwrap();
        let row = cache
            .get(alice, "default", "github_me", "h1")
            .await
            .unwrap()
            .expect("row after upsert");
        assert_eq!(row.payload, "{\"ok\":2}");
        assert_eq!(row.etag.as_deref(), Some("\"v2\""));

        cache
            .put(&entry(alice, "work", "github_me", "h1", "{\"ok\":3}"))
            .await
            .unwrap();
        cache
            .put(&entry(bob, "default", "github_me", "h1", "{\"ok\":4}"))
            .await
            .unwrap();
        assert_eq!(
            cache
                .get(alice, "work", "github_me", "h1")
                .await
                .unwrap()
                .unwrap()
                .payload,
            "{\"ok\":3}"
        );
        assert_eq!(
            cache
                .get(bob, "default", "github_me", "h1")
                .await
                .unwrap()
                .unwrap()
                .payload,
            "{\"ok\":4}"
        );
        assert!(
            cache
                .get(bob, "work", "github_me", "h1")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            cache
                .get(alice, "default", "github_list_repos", "h1")
                .await
                .unwrap()
                .is_none()
        );

        let later = chrono::Utc::now() + chrono::Duration::minutes(30);
        let touched = cache
            .touch(
                alice,
                "default",
                "github_me",
                "h1",
                later,
                later + chrono::Duration::hours(1),
            )
            .await
            .unwrap();
        assert_eq!(touched, 1);
        let row = cache
            .get(alice, "default", "github_me", "h1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.payload, "{\"ok\":2}",
            "touch must not rewrite the payload"
        );
        assert!(row.fetched_at >= later - chrono::Duration::seconds(2));
        let touched_missing = cache
            .touch(alice, "default", "nope", "nope", later, later)
            .await
            .unwrap();
        assert_eq!(touched_missing, 0);

        let mut expired = entry(alice, "default", "github_list_repos", "h9", "old");
        expired.expires_at = chrono::Utc::now() - chrono::Duration::seconds(1);
        cache.put(&expired).await.unwrap();
        let removed = cache.delete_expired(chrono::Utc::now()).await.unwrap();
        assert_eq!(removed, 1);
        assert!(
            cache
                .get(alice, "default", "github_list_repos", "h9")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            cache
                .get(alice, "default", "github_me", "h1")
                .await
                .unwrap()
                .is_some()
        );
    }
}

mod mcp_servers {
    use super::*;
    use crate::types::{NewLlmProvider, NewMcpServer};

    fn req(name: &str) -> NewMcpServer {
        NewMcpServer {
            name: name.to_string(),
            url: "https://mcp.example.internal/mcp".to_string(),
            auth_kind: "bearer".to_string(),
            enabled: true,
            tool_allowlist: "[\"run\"]".to_string(),
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn crud_conflict_and_scoping() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice-mcp@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob-mcp@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();

        let created = db
            .for_user(alice)
            .mcp_servers()
            .create(req("sandbox"))
            .await
            .expect("create");
        assert_eq!(created.name, "sandbox");
        assert!(created.enabled);
        assert_eq!(created.auth_kind, "bearer");
        assert_eq!(created.tool_allowlist, "[\"run\"]");

        let dup = db
            .for_user(alice)
            .mcp_servers()
            .create(req("sandbox"))
            .await;
        assert!(
            matches!(dup, Err(crate::Error::Conflict(_))),
            "duplicate name must conflict, got {dup:?}"
        );

        assert!(
            db.for_user(bob)
                .mcp_servers()
                .get("sandbox")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.for_user(bob)
                .mcp_servers()
                .delete("sandbox")
                .await
                .unwrap(),
            0
        );

        let mut renamed = req("sandbox2");
        renamed.tool_allowlist = "[]".to_string();
        renamed.enabled = false;
        let updated = db
            .for_user(alice)
            .mcp_servers()
            .update("sandbox", renamed)
            .await
            .unwrap()
            .expect("update hits");
        assert_eq!(updated.name, "sandbox2");
        assert!(!updated.enabled);
        assert_eq!(updated.tool_allowlist, "[]");

        assert_eq!(db.for_user(alice).mcp_servers().count().await.unwrap(), 1);
        let list = db.for_user(alice).mcp_servers().list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "sandbox2");

        assert_eq!(
            db.for_user(alice)
                .mcp_servers()
                .delete("sandbox2")
                .await
                .unwrap(),
            1
        );
        assert!(
            db.for_user(alice)
                .mcp_servers()
                .list()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn llm_providers_crud_scoped_per_user() {
        // per-user LLM provider rows.
        fn req(name: &str) -> NewLlmProvider {
            NewLlmProvider {
                name: name.to_string(),
                kind: "openai".to_string(),
                base_url: "https://api.openai.com/v1".to_string(),
                default_model: "gpt-4o".to_string(),
                visible_models: "\"all\"".to_string(),
                enabled: true,
            }
        }

        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice-llm@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob-llm@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();

        let created = db
            .for_user(alice)
            .llm_providers()
            .create(req("perso-openai"))
            .await
            .expect("create");
        assert_eq!(created.name, "perso-openai");
        assert_eq!(created.kind, "openai");
        assert!(created.enabled);
        assert_eq!(created.visible_models, "\"all\"");

        let dup = db
            .for_user(alice)
            .llm_providers()
            .create(req("perso-openai"))
            .await;
        assert!(
            matches!(dup, Err(crate::Error::Conflict(_))),
            "duplicate name must conflict, got {dup:?}"
        );

        assert!(
            db.for_user(bob)
                .llm_providers()
                .get("perso-openai")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.for_user(bob)
                .llm_providers()
                .delete("perso-openai")
                .await
                .unwrap(),
            0
        );

        let mut renamed = req("perso");
        renamed.visible_models = "[\"gpt-4o\"]".to_string();
        renamed.enabled = false;
        let updated = db
            .for_user(alice)
            .llm_providers()
            .update("perso-openai", renamed)
            .await
            .unwrap()
            .expect("update hits");
        assert_eq!(updated.name, "perso");
        assert!(!updated.enabled);
        assert_eq!(updated.visible_models, "[\"gpt-4o\"]");

        assert_eq!(db.for_user(alice).llm_providers().count().await.unwrap(), 1);
        assert_eq!(
            db.for_user(alice)
                .llm_providers()
                .delete("perso")
                .await
                .unwrap(),
            1
        );
        assert!(
            db.for_user(alice)
                .llm_providers()
                .list()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn list_all_returns_rows_with_their_user_id() {
        // Boot-time per-user MCP re-registration
        // relies on `list_all` carrying the owning user_id — the
        // vault token is read per user at registration time.
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice-la@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob-la@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();

        db.for_user(alice)
            .mcp_servers()
            .create(req("a-srv"))
            .await
            .unwrap();
        db.for_user(bob)
            .mcp_servers()
            .create(req("b-srv"))
            .await
            .unwrap();

        let all = db.admin().mcp_servers.list_all().await.unwrap();
        assert_eq!(all.len(), 2);
        let mut by_user: std::collections::HashMap<uuid::Uuid, String> = Default::default();
        for (uid, row) in all {
            by_user.insert(uid, row.name);
        }
        assert_eq!(by_user.get(&alice).map(String::as_str), Some("a-srv"));
        assert_eq!(by_user.get(&bob).map(String::as_str), Some("b-srv"));
    }
}

#[cfg(test)]
mod blueprints {
    use super::*;
    use crate::types::{NewBlueprint, NewBlueprintRun, NewTask};

    fn bp(name: &str) -> NewBlueprint {
        NewBlueprint {
            name: name.to_string(),
            description: format!("desc of {name}"),
            graph: r#"{"version":1,"nodes":[],"edges":[]}"#.to_string(),
            skills: None,
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn crud_conflict_and_scoping() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();

        let created = db
            .for_user(alice)
            .blueprints()
            .create(bp("pr-review"))
            .await
            .unwrap();
        assert_eq!(created.name, "pr-review");

        let dup = db
            .for_user(alice)
            .blueprints()
            .create(bp("pr-review"))
            .await;
        assert!(matches!(dup, Err(crate::Error::Conflict(_))));

        let got = db
            .for_user(alice)
            .blueprints()
            .get("pr-review")
            .await
            .unwrap()
            .expect("present");
        assert_eq!(got.id, created.id);

        assert!(
            db.for_user(bob)
                .blueprints()
                .get("pr-review")
                .await
                .unwrap()
                .is_none()
        );

        let updated = db
            .for_user(alice)
            .blueprints()
            .update("pr-review", bp("pr-audit"))
            .await
            .unwrap()
            .expect("updated");
        assert_eq!(updated.name, "pr-audit");

        assert_eq!(
            db.for_user(alice)
                .blueprints()
                .delete("pr-audit")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.for_user(alice)
                .blueprints()
                .delete("pr-audit")
                .await
                .unwrap(),
            0
        );
    }

    /// X12 audit center: the runs view reuses the recent-runs
    /// projection with an optional exact `status` filter.
    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn list_recent_runs_filtered_by_status() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();

        let blueprint = db
            .for_user(alice)
            .blueprints()
            .create(bp("audit-bp"))
            .await
            .unwrap();
        let start = || NewBlueprintRun {
            blueprint_id: blueprint.id,
            inputs: "{}".into(),
            source: "manual".into(),
            schedule_id: None,
            webhook_event_id: None,
            sandbox_id: None,
        };
        let done = db
            .for_user(alice)
            .blueprints()
            .start_run(start())
            .await
            .unwrap();
        db.for_user(alice)
            .blueprints()
            .finish_run(done.id, "ok", None, None)
            .await
            .unwrap();
        let running = db
            .for_user(alice)
            .blueprints()
            .start_run(start())
            .await
            .unwrap();

        let scoped = db.for_user(alice).blueprints();
        let all = scoped.list_recent_runs_filtered(10, None).await.unwrap();
        assert_eq!(all.len(), 2);

        let ok = scoped
            .list_recent_runs_filtered(10, Some("ok"))
            .await
            .unwrap();
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].id, done.id);
        assert_eq!(ok[0].blueprint, "audit-bp");

        let running_only = scoped
            .list_recent_runs_filtered(10, Some("running"))
            .await
            .unwrap();
        assert_eq!(running_only.len(), 1);
        assert_eq!(running_only[0].id, running.id);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn skills_runbook_attachments_round_trip() {
        // a blueprint can carry runbook
        // attachments (a JSON array of skill slugs); NULL round-trips
        // as `None` and an update can attach, replace or detach them.
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();

        let mut req = bp("issue-to-pr");
        req.skills = Some(r#"["dev-loop","review-checklist"]"#.to_string());
        let created = db.for_user(alice).blueprints().create(req).await.unwrap();
        assert_eq!(
            created.skills.as_deref(),
            Some(r#"["dev-loop","review-checklist"]"#)
        );

        let got = db
            .for_user(alice)
            .blueprints()
            .get_by_id(created.id)
            .await
            .unwrap()
            .expect("present");
        assert_eq!(
            got.skills.as_deref(),
            Some(r#"["dev-loop","review-checklist"]"#)
        );

        let listed = db.for_user(alice).blueprints().list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].skills.as_deref(),
            Some(r#"["dev-loop","review-checklist"]"#)
        );

        // Replace: an update swaps the whole attachment list.
        let mut replace = bp("issue-to-pr");
        replace.skills = Some(r#"["dev-loop"]"#.to_string());
        let updated = db
            .for_user(alice)
            .blueprints()
            .update("issue-to-pr", replace)
            .await
            .unwrap()
            .expect("updated");
        assert_eq!(updated.skills.as_deref(), Some(r#"["dev-loop"]"#));

        // Detach: an update without the attachments clears them.
        let mut detach = bp("issue-to-pr");
        detach.skills = None;
        let updated = db
            .for_user(alice)
            .blueprints()
            .update("issue-to-pr", detach)
            .await
            .unwrap()
            .expect("updated");
        assert_eq!(updated.skills, None);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn runs_lifecycle_and_prune() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bp = db
            .for_user(alice)
            .blueprints()
            .create(bp("pipe"))
            .await
            .unwrap();

        let run = db
            .for_user(alice)
            .blueprints()
            .start_run(NewBlueprintRun {
                blueprint_id: bp.id,
                inputs: "{}".to_string(),
                source: "manual".to_string(),
                schedule_id: None,
                webhook_event_id: None,
                sandbox_id: None,
            })
            .await
            .unwrap();
        assert_eq!(run.status, "running");

        let done = db
            .for_user(alice)
            .blueprints()
            .finish_run(run.id, "ok", Some("{\"outputs\":{}}"), None)
            .await
            .unwrap()
            .expect("finished");
        assert_eq!(done.status, "ok");
        assert!(done.finished_at.is_some());

        let runs = db
            .for_user(alice)
            .blueprints()
            .list_runs(bp.id, 10)
            .await
            .unwrap();
        assert_eq!(runs.len(), 1);

        for _ in 0..5 {
            let r = db
                .for_user(alice)
                .blueprints()
                .start_run(NewBlueprintRun {
                    blueprint_id: bp.id,
                    inputs: "{}".to_string(),
                    source: "manual".to_string(),
                    schedule_id: None,
                    webhook_event_id: None,
                    sandbox_id: None,
                })
                .await
                .unwrap();
            db.for_user(alice)
                .blueprints()
                .finish_run(r.id, "ok", None, None)
                .await
                .unwrap();
        }
        let pruned = db
            .for_user(alice)
            .blueprints()
            .prune_runs(bp.id, 2)
            .await
            .unwrap();
        assert_eq!(pruned, 4);
        let runs = db
            .for_user(alice)
            .blueprints()
            .list_runs(bp.id, 10)
            .await
            .unwrap();
        assert_eq!(runs.len(), 2);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn tasks_reference_blueprints() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bp = db
            .for_user(alice)
            .blueprints()
            .create(bp("pipe"))
            .await
            .unwrap();

        let task = db
            .for_user(alice)
            .tasks()
            .create(NewTask {
                name: "review".to_string(),
                blueprint_id: bp.id,
                params: "{}".to_string(),
                sandbox_id: None,
                require_green_ci: false,
            })
            .await
            .unwrap();
        assert_eq!(task.blueprint_id, bp.id);

        let dup = db
            .for_user(alice)
            .tasks()
            .create(NewTask {
                name: "review".to_string(),
                blueprint_id: bp.id,
                params: "{}".to_string(),
                sandbox_id: None,
                require_green_ci: false,
            })
            .await;
        assert!(matches!(dup, Err(crate::Error::Conflict(_))));

        db.for_user(alice)
            .blueprints()
            .delete("pipe")
            .await
            .unwrap();
        assert!(
            db.for_user(alice)
                .tasks()
                .get("review")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn task_params_round_trip_and_remove_param_keys() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();
        let bp = db
            .for_user(alice)
            .blueprints()
            .create(bp("pipe"))
            .await
            .unwrap();

        let params = r#"{"t1":{"text":"hello"},"t2":{"mode":"search"}}"#;
        let task = db
            .for_user(alice)
            .tasks()
            .create(NewTask {
                name: "review".to_string(),
                blueprint_id: bp.id,
                params: params.to_string(),
                sandbox_id: None,
                require_green_ci: false,
            })
            .await
            .unwrap();
        assert_eq!(task.params, params);

        let updated = db
            .for_user(alice)
            .tasks()
            .update(
                "review",
                NewTask {
                    name: "review".to_string(),
                    blueprint_id: bp.id,
                    params: r#"{"t1":{"text":"bye"}}"#.to_string(),
                    sandbox_id: None,
                    require_green_ci: false,
                },
            )
            .await
            .unwrap()
            .expect("task exists");
        assert_eq!(updated.params, r#"{"t1":{"text":"bye"}}"#);

        let changed = db
            .for_user(alice)
            .tasks()
            .set_params("review", "{}")
            .await
            .unwrap();
        assert_eq!(changed, 1);
        let after = db
            .for_user(alice)
            .tasks()
            .get("review")
            .await
            .unwrap()
            .expect("task exists");
        assert_eq!(after.params, "{}");

        let changed = db
            .for_user(alice)
            .tasks()
            .set_params("ghost", "{}")
            .await
            .unwrap();
        assert_eq!(changed, 0);
    }
}

#[cfg(test)]
mod tool_permissions {
    use super::*;

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn grant_is_idempotent_and_scoped_per_user() {
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice-tp@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("bob-tp@example.com", "Bob", "local", Some(b"h"))
            .await
            .unwrap();

        assert!(
            db.for_user(alice)
                .tool_permissions()
                .grant("caldav_create_event")
                .await
                .unwrap()
        );
        assert!(
            !db.for_user(alice)
                .tool_permissions()
                .grant("caldav_create_event")
                .await
                .unwrap()
        );
        assert!(
            db.for_user(alice)
                .tool_permissions()
                .grant("web_fetch")
                .await
                .unwrap()
        );

        assert!(
            db.for_user(alice)
                .tool_permissions()
                .has("caldav_create_event")
                .await
                .unwrap()
        );
        assert!(
            !db.for_user(alice)
                .tool_permissions()
                .has("email_send")
                .await
                .unwrap()
        );

        assert!(
            !db.for_user(bob)
                .tool_permissions()
                .has("caldav_create_event")
                .await
                .unwrap()
        );
        assert_eq!(
            db.for_user(bob)
                .tool_permissions()
                .revoke("caldav_create_event")
                .await
                .unwrap(),
            0
        );
        assert!(
            db.for_user(alice)
                .tool_permissions()
                .list()
                .await
                .unwrap()
                .iter()
                .any(|r| r.tool_name == "caldav_create_event")
        );

        let rows = db.for_user(alice).tool_permissions().list().await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| !r.id.is_nil()));
        assert!(
            db.for_user(bob)
                .tool_permissions()
                .list()
                .await
                .unwrap()
                .is_empty()
        );

        assert_eq!(
            db.for_user(alice)
                .tool_permissions()
                .revoke("web_fetch")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.for_user(alice)
                .tool_permissions()
                .revoke("web_fetch")
                .await
                .unwrap(),
            0
        );
        assert!(
            !db.for_user(alice)
                .tool_permissions()
                .has("web_fetch")
                .await
                .unwrap()
        );
    }

    #[test]
    fn arg_pattern_matching_rules() {
        // Scoped-grant argument matching:
        // NULL matches any args; `key=value` matches one string arg
        // exactly; anything else fails closed.
        use crate::tool_permissions::arg_pattern_matches;
        let args = serde_json::json!({ "repo": "owner/repo", "n": 1 });
        assert!(arg_pattern_matches(&args, None));
        assert!(arg_pattern_matches(&args, Some("repo=owner/repo")));
        assert!(!arg_pattern_matches(&args, Some("repo=other")));
        assert!(!arg_pattern_matches(&args, Some("repo")));
        assert!(!arg_pattern_matches(&args, Some("n=1")));
        assert!(!arg_pattern_matches(&args, Some("")));
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_grants_round_trip_and_stay_off_the_permanent_surface() {
        // Scoped grants: a grant with a
        // `task_id` auto-approves one tool for that task's runs only,
        // and must never surface in the permanent-grant list the chat
        // tool loop consumes.
        let db = sqlite_db().await;
        let alice = db
            .admin()
            .users
            .create("alice-scoped@example.com", "Alice", "local", Some(b"h"))
            .await
            .unwrap();
        let bp = db
            .for_user(alice)
            .blueprints()
            .create(crate::NewBlueprint {
                name: "scoped".to_string(),
                description: "desc".to_string(),
                graph: r#"{"version":1,"nodes":[],"edges":[]}"#.to_string(),
                skills: None,
            })
            .await
            .unwrap();
        let task = db
            .for_user(alice)
            .tasks()
            .create(crate::NewTask {
                name: "devloop".to_string(),
                blueprint_id: bp.id,
                params: "{}".to_string(),
                sandbox_id: None,
                require_green_ci: false,
            })
            .await
            .unwrap();
        let perms = db.for_user(alice).tool_permissions();
        let args = serde_json::json!({ "repo": "owner/repo" });
        // Pattern grant: matches the exact `key=value`, fails closed
        // on a mismatch.
        assert!(
            perms
                .grant_scoped(task.id, "github_create_pr", Some("repo=owner/repo"))
                .await
                .unwrap()
        );
        assert!(
            perms
                .has_scoped(task.id, "github_create_pr", &args)
                .await
                .unwrap()
        );
        assert!(
            !perms
                .has_scoped(
                    task.id,
                    "github_create_pr",
                    &serde_json::json!({ "repo": "other" })
                )
                .await
                .unwrap()
        );
        // Idempotent, and a NULL pattern matches any args.
        assert!(
            !perms
                .grant_scoped(task.id, "github_create_pr", Some("repo=owner/repo"))
                .await
                .unwrap()
        );
        assert_eq!(
            perms
                .revoke_scoped(task.id, "github_create_pr")
                .await
                .unwrap(),
            1
        );
        assert!(
            perms
                .grant_scoped(task.id, "github_create_pr", None)
                .await
                .unwrap()
        );
        assert!(
            perms
                .has_scoped(task.id, "github_create_pr", &serde_json::json!({}))
                .await
                .unwrap()
        );

        // The scoped grant never leaks into the permanent surface.
        assert!(
            !perms
                .list()
                .await
                .unwrap()
                .iter()
                .any(|r| r.tool_name == "github_create_pr")
        );
        assert!(!perms.has("github_create_pr").await.unwrap());

        // Deleting the task cascades the grant away (FK).
        db.for_user(alice)
            .blueprints()
            .delete("scoped")
            .await
            .unwrap();
        assert!(
            !perms
                .has_scoped(task.id, "github_create_pr", &args)
                .await
                .unwrap()
        );
    }
}

#[cfg(test)]
mod sandboxes {
    use super::*;
    use crate::sandboxes::NewSandbox;
    use crate::types::{NewBlueprint, NewTask};

    async fn mkuser(db: &crate::Db, email: &str) -> Uuid {
        db.admin()
            .users
            .create(email, "U", "local", Some(b"h"))
            .await
            .unwrap()
    }

    fn new_sandbox(name: &str, root: &str) -> NewSandbox {
        NewSandbox {
            name: name.to_string(),
            root: root.to_string(),
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn crud_conflict_and_cross_user_isolation() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let bob = mkuser(&db, "bob@example.com").await;
        let sbx = db.for_user(alice).sandboxes();

        let row = sbx
            .create(new_sandbox("main", "/srv/base/alice/1"))
            .await
            .unwrap();
        assert_eq!(row.name, "main");
        assert_eq!(row.root, "/srv/base/alice/1");

        let dup = sbx.create(new_sandbox("main", "/srv/base/alice/2")).await;
        assert!(
            matches!(dup, Err(crate::Error::Conflict(_))),
            "duplicate name must be Conflict, got {dup:?}"
        );

        assert_eq!(sbx.list().await.unwrap().len(), 1);
        assert_eq!(
            sbx.get(row.id).await.unwrap().unwrap().root,
            "/srv/base/alice/1"
        );
        assert_eq!(
            sbx.roots().await.unwrap(),
            vec!["/srv/base/alice/1".to_string()]
        );

        let bob_sbx = db.for_user(bob).sandboxes();
        assert!(bob_sbx.list().await.unwrap().is_empty());
        assert!(bob_sbx.get(row.id).await.unwrap().is_none());
        assert!(bob_sbx.resolve(row.id).await.unwrap().is_none());
        assert!(bob_sbx.rename(row.id, "stolen").await.unwrap().is_none());
        assert_eq!(bob_sbx.delete(row.id).await.unwrap(), 0);

        let renamed = sbx.rename(row.id, "renamed").await.unwrap().unwrap();
        assert_eq!(renamed.name, "renamed");

        assert_eq!(sbx.delete(row.id).await.unwrap(), 1);
        assert!(sbx.get(row.id).await.unwrap().is_none());
        assert_eq!(sbx.delete(row.id).await.unwrap(), 0);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn chat_session_sandbox_set_get_detach_and_delete_cascade() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let bob = mkuser(&db, "bob@example.com").await;
        let row = db
            .for_user(alice)
            .sandboxes()
            .create(new_sandbox("main", "/srv/base/alice/1"))
            .await
            .unwrap();

        let sessions = db.for_user(alice).chat_sessions();
        let sid = Uuid::new_v4();
        sessions.bind(sid).await.unwrap();
        let sid_str = sid.to_string();

        assert_eq!(sessions.get_sandbox(&sid_str).await.unwrap(), None);
        sessions.set_sandbox(&sid_str, Some(row.id)).await.unwrap();
        assert_eq!(sessions.get_sandbox(&sid_str).await.unwrap(), Some(row.id));
        sessions.set_sandbox(&sid_str, None).await.unwrap();
        assert_eq!(sessions.get_sandbox(&sid_str).await.unwrap(), None);

        let bob_sessions = db.for_user(bob).chat_sessions();
        assert!(
            bob_sessions
                .set_sandbox(&sid_str, Some(row.id))
                .await
                .is_err()
        );

        sessions.set_sandbox(&sid_str, Some(row.id)).await.unwrap();
        db.for_user(alice).sandboxes().delete(row.id).await.unwrap();
        assert_eq!(sessions.get_sandbox(&sid_str).await.unwrap(), None);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn task_sandbox_id_round_trip_and_delete_cascade() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let sbx = db.for_user(alice).sandboxes();
        let row = sbx
            .create(new_sandbox("main", "/srv/base/alice/1"))
            .await
            .unwrap();
        let bp = db
            .for_user(alice)
            .blueprints()
            .create(NewBlueprint {
                name: "pipe".to_string(),
                description: "d".to_string(),
                graph: r#"{"version":1,"nodes":[],"edges":[]}"#.to_string(),
                skills: None,
            })
            .await
            .unwrap();
        let tasks = db.for_user(alice).tasks();
        let new_task = |sandbox_id: Option<Uuid>| NewTask {
            name: "review".to_string(),
            blueprint_id: bp.id,
            params: "{}".to_string(),
            sandbox_id,
            require_green_ci: false,
        };

        let t = tasks.create(new_task(Some(row.id))).await.unwrap();
        assert_eq!(t.sandbox_id, Some(row.id));

        let t = tasks
            .update("review", new_task(None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(t.sandbox_id, None);

        tasks
            .update("review", new_task(Some(row.id)))
            .await
            .unwrap();
        sbx.delete(row.id).await.unwrap();
        assert_eq!(tasks.get("review").await.unwrap().unwrap().sandbox_id, None);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn preferences_sandbox_caps_round_trip() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let prefs = db.for_user(alice).preferences();

        // Defaults: both caps unset (None) — the server applies the
        // `global ?? user_pref ?? default(true)` matrix.
        let p = prefs.get().await.unwrap();
        assert_eq!(p.sandbox_write, None);
        assert_eq!(p.sandbox_exec, None);

        let p = prefs
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: None,
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                sandbox_write: Some(true),
                sandbox_exec: Some(false),
                subtask_model: None,
            })
            .await
            .unwrap();
        assert_eq!(p.sandbox_write, Some(true));
        assert_eq!(p.sandbox_exec, Some(false));

        let p = prefs.get().await.unwrap();
        assert_eq!(p.sandbox_write, Some(true));
        assert_eq!(p.sandbox_exec, Some(false));
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn preferences_subtask_model_round_trip() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let prefs = db.for_user(alice).preferences();

        // Default: no preference (NULL) — the ladder falls through to
        // the operator default, then the parent turn's model.
        let p = prefs.get().await.unwrap();
        assert_eq!(p.subtask_model, None);

        let p = prefs
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: None,
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                sandbox_write: None,
                sandbox_exec: None,
                subtask_model: Some("internal/qwen3:32b".into()),
            })
            .await
            .unwrap();
        assert_eq!(p.subtask_model.as_deref(), Some("internal/qwen3:32b"));

        // Re-read through a fresh scoped handle: the column persists.
        let p = db.for_user(alice).preferences().get().await.unwrap();
        assert_eq!(p.subtask_model.as_deref(), Some("internal/qwen3:32b"));

        // Clearing back to NULL restores the "no preference" state.
        let p = prefs
            .upsert(crate::types::UserPreferencesUpdate {
                share_location_enabled: false,
                share_timezone_enabled: false,
                reply_language: None,
                additional_instructions: None,
                temperature: None,
                memory_enabled: false,
                sandbox_write: None,
                sandbox_exec: None,
                subtask_model: None,
            })
            .await
            .unwrap();
        assert_eq!(p.subtask_model, None);
    }
}

mod skills {
    use super::*;
    use crate::types::NewSkill;

    fn req(name: &str) -> NewSkill {
        NewSkill {
            name: name.to_string(),
            description: format!("skill {name}"),
            body: "# instructions\nDo the thing.".to_string(),
            enabled: true,
            position: 0,
        }
    }

    async fn mkuser(db: &crate::Db, email: &str) -> Uuid {
        db.admin()
            .users
            .create(email, "U", "local", Some(b"h"))
            .await
            .unwrap()
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn crud_conflict_and_scoping() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice-skills@example.com").await;
        let bob = mkuser(&db, "bob-skills@example.com").await;

        let created = db
            .for_user(alice)
            .skills()
            .create(req("pr-review"))
            .await
            .expect("create");
        assert_eq!(created.name, "pr-review");
        assert_eq!(created.description, "skill pr-review");
        assert!(created.enabled);

        let dup = db.for_user(alice).skills().create(req("pr-review")).await;
        assert!(
            matches!(dup, Err(crate::Error::Conflict(_))),
            "duplicate name must conflict, got {dup:?}"
        );

        assert!(
            db.for_user(bob)
                .skills()
                .get("pr-review")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.for_user(bob).skills().delete("pr-review").await.unwrap(),
            0
        );

        let mut renamed = req("code-review");
        renamed.body = "# v2".to_string();
        renamed.enabled = false;
        renamed.position = 3;
        let updated = db
            .for_user(alice)
            .skills()
            .update("pr-review", renamed)
            .await
            .unwrap()
            .expect("update hits");
        assert_eq!(updated.name, "code-review");
        assert_eq!(updated.body, "# v2");
        assert!(!updated.enabled);
        assert_eq!(updated.position, 3);

        assert_eq!(db.for_user(alice).skills().count().await.unwrap(), 1);
        let all = db.for_user(alice).skills().list().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "code-review");
        assert!(
            db.for_user(alice)
                .skills()
                .list_enabled()
                .await
                .unwrap()
                .is_empty()
        );

        assert!(
            db.for_user(alice)
                .skills()
                .update("missing", req("x"))
                .await
                .unwrap()
                .is_none()
        );

        assert_eq!(
            db.for_user(alice)
                .skills()
                .delete("code-review")
                .await
                .unwrap(),
            1
        );
        assert!(db.for_user(alice).skills().list().await.unwrap().is_empty());
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn slug_and_caps_rejected() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice-skills-caps@example.com").await;
        let skills = db.for_user(alice).skills();

        for bad in ["-lead", "Upper", "has space", ""] {
            let mut r = req("ok-name");
            r.name = bad.to_string();
            let err = skills.create(r).await;
            assert!(
                matches!(err, Err(crate::Error::BadRequest(_))),
                "name {bad:?} must be rejected, got {err:?}"
            );
        }

        let mut r = req("too-long-desc");
        r.description = "x".repeat(crate::skills::MAX_DESCRIPTION_BYTES + 1);
        assert!(matches!(
            skills.create(r).await,
            Err(crate::Error::BadRequest(_))
        ));

        let mut r = req("empty-body");
        r.body = String::new();
        assert!(matches!(
            skills.create(r).await,
            Err(crate::Error::BadRequest(_))
        ));

        let mut r = req("big-body");
        r.body = "x".repeat(crate::skills::MAX_SKILL_BODY_BYTES + 1);
        assert!(matches!(
            skills.create(r).await,
            Err(crate::Error::BadRequest(_))
        ));

        assert_eq!(skills.count().await.unwrap(), 0);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn per_user_count_cap() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice-skills-cap@example.com").await;
        let skills = db.for_user(alice).skills();
        for i in 0..crate::skills::MAX_SKILLS_PER_USER {
            let mut r = req(&format!("s{i}"));
            r.position = i;
            skills.create(r).await.expect("create under cap");
        }
        let err = skills.create(req("one-too-many")).await;
        assert!(
            matches!(err, Err(crate::Error::BadRequest(_))),
            "cap must reject, got {err:?}"
        );
    }

    #[cfg(feature = "db-postgres")]
    #[tokio::test]
    #[ignore = "requires NAGENT_TEST_PG_URL"]
    async fn postgres_parity_skills_crud_scoped() {
        let db = pg_or_skip!();
        let alice = mkuser(&db, "alice-skills-pg@example.com").await;
        let bob = mkuser(&db, "bob-skills-pg@example.com").await;

        let created = db
            .for_user(alice)
            .skills()
            .create(req("pr-review"))
            .await
            .expect("create");
        assert_eq!(created.name, "pr-review");
        assert!(matches!(
            db.for_user(alice).skills().create(req("pr-review")).await,
            Err(crate::Error::Conflict(_))
        ));
        assert!(
            db.for_user(bob)
                .skills()
                .get("pr-review")
                .await
                .unwrap()
                .is_none()
        );
        let mut r = req("renamed");
        r.enabled = false;
        let updated = db
            .for_user(alice)
            .skills()
            .update("pr-review", r)
            .await
            .unwrap()
            .expect("update");
        assert_eq!(updated.name, "renamed");
        assert!(!updated.enabled);
        assert!(
            db.for_user(alice)
                .skills()
                .list_enabled()
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.for_user(alice).skills().delete("renamed").await.unwrap(),
            1
        );
    }
}

#[cfg(test)]
mod reminders {
    use super::*;
    use crate::types::NewReminder;
    use chrono::{Duration, Utc};

    async fn seed_user(db: &crate::Db, email: &str, name: &str) -> Uuid {
        db.admin()
            .users
            .create(email, name, "local", Some(b"h"))
            .await
            .expect("user create")
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn create_list_cancel_round_trip() {
        let db = sqlite_db().await;
        let alice = seed_user(&db, "alice@example.com", "Alice").await;
        let scoped = db.for_user(alice).reminders();
        let fire_at = Utc::now() + Duration::hours(1);
        let row = scoped
            .create(NewReminder {
                message: "call Alice".to_string(),
                fire_at,
            })
            .await
            .expect("create");
        assert_eq!(row.status, "pending");
        assert!(row.fired_at.is_none());
        assert!(row.delivered_at.is_none());

        let list = scoped.list(false).await.expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, row.id);
        assert_eq!(list[0].message, "call Alice");

        assert_eq!(scoped.cancel(row.id).await.expect("cancel"), 1);
        assert!(
            scoped
                .list(false)
                .await
                .expect("list after cancel")
                .is_empty(),
            "cancelled rows stay hidden from the activity list"
        );
        // Second cancel is a no-op (already cancelled).
        assert_eq!(scoped.cancel(row.id).await.expect("cancel again"), 0);
        // …but the row is still there for the audit path.
        assert_eq!(scoped.list(true).await.expect("audit list").len(), 1);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn due_scan_and_atomic_claim() {
        let db = sqlite_db().await;
        let alice = seed_user(&db, "alice@example.com", "Alice").await;
        let scoped = db.for_user(alice).reminders();
        let past = scoped
            .create(NewReminder {
                message: "due now".to_string(),
                fire_at: Utc::now() - Duration::minutes(1),
            })
            .await
            .expect("create past");
        let _future = scoped
            .create(NewReminder {
                message: "due later".to_string(),
                fire_at: Utc::now() + Duration::hours(1),
            })
            .await
            .expect("create future");

        let due = db
            .admin()
            .reminders
            .due(Utc::now(), 10)
            .await
            .expect("due scan");
        assert_eq!(due.len(), 1, "only the past row is due");
        assert_eq!(due[0].id, past.id);

        let now = Utc::now();
        let claimed = db
            .admin()
            .reminders
            .mark_fired(past.id, now)
            .await
            .expect("claim");
        let claimed = claimed.expect("first claim wins");
        assert_eq!(claimed.status, "fired");
        assert!(claimed.fired_at.is_some());
        // A second claim is a no-op — the pending guard held.
        assert!(
            db.admin()
                .reminders
                .mark_fired(past.id, now)
                .await
                .expect("second claim")
                .is_none()
        );
        // A fired row can no longer be cancelled.
        assert_eq!(scoped.cancel(past.id).await.expect("cancel fired"), 0);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn undelivered_catchup_and_idempotent_delivery() {
        let db = sqlite_db().await;
        let alice = seed_user(&db, "alice@example.com", "Alice").await;
        let scoped = db.for_user(alice).reminders();
        let row = scoped
            .create(NewReminder {
                message: "catch me up".to_string(),
                fire_at: Utc::now() - Duration::minutes(1),
            })
            .await
            .expect("create");
        db.admin()
            .reminders
            .mark_fired(row.id, Utc::now())
            .await
            .expect("claim")
            .expect("claim wins");

        let undelivered = scoped.undelivered().await.expect("undelivered");
        assert_eq!(undelivered.len(), 1);
        assert_eq!(undelivered[0].id, row.id);

        assert_eq!(
            scoped
                .mark_delivered(row.id, Utc::now())
                .await
                .expect("deliver"),
            1
        );
        assert!(
            scoped
                .undelivered()
                .await
                .expect("undelivered after")
                .is_empty(),
            "delivered rows leave the catch-up set"
        );
        // First delivery wins: a re-delivery stamps nothing.
        assert_eq!(
            scoped
                .mark_delivered(row.id, Utc::now())
                .await
                .expect("re-deliver"),
            0
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn scoped_views_are_isolated_per_user() {
        let db = sqlite_db().await;
        let alice = seed_user(&db, "alice@example.com", "Alice").await;
        let bob = seed_user(&db, "bob@example.com", "Bob").await;
        let row = db
            .for_user(alice)
            .reminders()
            .create(NewReminder {
                message: "alice only".to_string(),
                fire_at: Utc::now() + Duration::hours(1),
            })
            .await
            .expect("create");

        let bob_scoped = db.for_user(bob).reminders();
        assert!(
            bob_scoped.list(false).await.expect("bob list").is_empty(),
            "bob must not see alice's reminders"
        );
        // Cross-user cancel is indistinguishable from "not found".
        assert_eq!(bob_scoped.cancel(row.id).await.expect("bob cancel"), 0);
        assert_eq!(
            db.for_user(alice)
                .reminders()
                .list(false)
                .await
                .expect("alice list")
                .len(),
            1,
            "alice's row survives bob's probe"
        );
    }
}

/// Autonomy-trigger repositories:
/// `webhook_bindings`, `monitors` and the `webhook_events` drain
/// lifecycle. These guard the SQL the drain/monitors supervisors run on
/// both engines — binding wildcard specificity, monitor due/claim/
/// cursor, event excerpt/claim/fail.
mod autonomy {
    use super::*;
    use crate::types::{NewBlueprint, NewMonitor, NewTask, NewWebhookBinding, NewWebhookEvent};

    async fn mkuser(db: &crate::Db, email: &str) -> Uuid {
        db.admin()
            .users
            .create(email, "U", "local", Some(b"h"))
            .await
            .unwrap()
    }

    async fn seed_task(db: &crate::Db, user: Uuid, name: &str) -> Uuid {
        let bp = db
            .for_user(user)
            .blueprints()
            .create(NewBlueprint {
                name: format!("{name}-bp"),
                description: "d".to_string(),
                graph: r#"{"version":1,"nodes":[],"edges":[]}"#.to_string(),
                skills: None,
            })
            .await
            .unwrap();
        db.for_user(user)
            .tasks()
            .create(NewTask {
                name: name.to_string(),
                blueprint_id: bp.id,
                params: "{}".to_string(),
                sandbox_id: None,
                require_green_ci: false,
            })
            .await
            .unwrap()
            .id
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn webhook_bindings_crud_find_match_and_scoping() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let task = seed_task(&db, alice, "review").await;
        let scoped = db.for_user(alice).webhook_bindings();

        let mk = |repo: &str, event: &str| NewWebhookBinding {
            source: "github".to_string(),
            repo: repo.to_string(),
            event: event.to_string(),
            task_id: task,
            enabled: true,
        };
        let exact = scoped.create(mk("o/r", "pull_request")).await.unwrap();
        let wild_repo = scoped.create(mk("*", "pull_request")).await.unwrap();
        let full_wild = scoped.create(mk("*", "*")).await.unwrap();
        assert_eq!(scoped.list().await.unwrap().len(), 3);
        assert_eq!(scoped.count().await.unwrap(), 3);

        let admin = db.admin().webhook_bindings.clone();
        // exact (o/r, pull_request) beats both wildcards
        assert_eq!(
            admin
                .find_match(alice, "github", "o/r", "pull_request")
                .await
                .unwrap()
                .unwrap()
                .id,
            exact.id
        );
        // (o/r, issues): only the full wildcard matches
        assert_eq!(
            admin
                .find_match(alice, "github", "o/r", "issues")
                .await
                .unwrap()
                .unwrap()
                .id,
            full_wild.id
        );
        // (x/y, pull_request): the repo wildcard beats the full wildcard
        assert_eq!(
            admin
                .find_match(alice, "github", "x/y", "pull_request")
                .await
                .unwrap()
                .unwrap()
                .id,
            wild_repo.id
        );
        // (x/y, zzz): full wildcard only
        assert_eq!(
            admin
                .find_match(alice, "github", "x/y", "zzz")
                .await
                .unwrap()
                .unwrap()
                .id,
            full_wild.id
        );
        // no match at all
        let none = db
            .admin()
            .webhook_bindings
            .find_match(alice, "gitlab", "o/r", "pull_request")
            .await
            .unwrap();
        assert!(none.is_none(), "a different source must not match");

        // UNIQUE (user, source, repo, event)
        let dup = scoped.create(mk("o/r", "pull_request")).await;
        assert!(
            matches!(dup, Err(crate::Error::Conflict(_))),
            "duplicate (repo, event) must be Conflict, got {dup:?}"
        );

        // per-user scoping
        let bob = mkuser(&db, "bob@example.com").await;
        assert!(
            db.for_user(bob)
                .webhook_bindings()
                .list()
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.for_user(bob)
                .webhook_bindings()
                .get_by_id(exact.id)
                .await
                .unwrap()
                .is_none()
        );

        // delete
        assert_eq!(scoped.delete(exact.id).await.unwrap(), 1);
        assert!(scoped.get_by_id(exact.id).await.unwrap().is_none());
        assert_eq!(scoped.delete(exact.id).await.unwrap(), 0);
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn monitors_crud_due_claim_record_and_scoping() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let task = seed_task(&db, alice, "review").await;
        let scoped = db.for_user(alice).monitors();

        let mk = |name: &str, next: chrono::DateTime<chrono::Utc>| NewMonitor {
            name: name.to_string(),
            kind: "github_prs".to_string(),
            repo: "o/r".to_string(),
            interval_secs: 300,
            task_id: task,
            enabled: true,
            next_check_at: next,
        };
        let past = chrono::Utc::now() - chrono::Duration::minutes(1);
        let m = scoped.create(mk("prs", past)).await.unwrap();
        assert_eq!(scoped.list().await.unwrap().len(), 1);
        assert_eq!(scoped.count().await.unwrap(), 1);
        assert_eq!(scoped.get_by_name("prs").await.unwrap().unwrap().id, m.id);
        // the cursor starts empty
        assert_eq!(scoped.get_by_id(m.id).await.unwrap().unwrap().cursor, "{}");

        // UNIQUE (user, name)
        let dup = scoped.create(mk("prs", chrono::Utc::now())).await;
        assert!(
            matches!(dup, Err(crate::Error::Conflict(_))),
            "duplicate name must be Conflict, got {dup:?}"
        );

        let admin = db.admin().monitors.clone();
        // due picks the past-due monitor
        let due = admin.due(chrono::Utc::now(), 10).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, m.id);

        // claim advances next_check_at to the future → no longer due
        let future = chrono::Utc::now() + chrono::Duration::minutes(5);
        assert_eq!(admin.claim(m.id, future).await.unwrap(), 1);
        assert!(admin.due(chrono::Utc::now(), 10).await.unwrap().is_empty());

        // record_check seeds the cursor + stamps last_checked_at (no run)
        admin
            .record_check(m.id, Some(r#"{"max_number":42}"#), None)
            .await
            .unwrap();
        let row = scoped.get_by_id(m.id).await.unwrap().unwrap();
        assert_eq!(row.cursor, r#"{"max_number":42}"#);
        assert!(row.last_checked_at.is_some());
        assert!(row.last_run_id.is_none());

        // record_check with None cursor keeps the stored one
        admin.record_check(m.id, None, None).await.unwrap();
        assert_eq!(
            scoped.get_by_id(m.id).await.unwrap().unwrap().cursor,
            r#"{"max_number":42}"#
        );

        // per-user scoping
        let bob = mkuser(&db, "bob@example.com").await;
        assert!(db.for_user(bob).monitors().list().await.unwrap().is_empty());
        assert!(
            db.for_user(bob)
                .monitors()
                .get_by_id(m.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn webhook_events_excerpt_dedupe_claim_and_fail() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let admin = db.admin().webhook_events.clone();

        let id = Uuid::new_v4();
        let inserted = admin
            .insert_if_absent(NewWebhookEvent {
                id,
                source: "github".to_string(),
                delivery_id: "d1".to_string(),
                payload_sha256: "abc".to_string(),
                event_summary: Some(r#"{"action":"opened","number":7}"#.to_string()),
            })
            .await
            .unwrap();
        assert!(inserted);
        // dedupe on (source, delivery_id)
        let dup = admin
            .insert_if_absent(NewWebhookEvent {
                id: Uuid::new_v4(),
                source: "github".to_string(),
                delivery_id: "d1".to_string(),
                payload_sha256: "abc".to_string(),
                event_summary: None,
            })
            .await
            .unwrap();
        assert!(!dup, "a replayed delivery id must not insert");

        admin
            .attach("github", "d1", Some("pull_request"), Some("o/r"), alice)
            .await
            .unwrap();
        let row = admin.get("github", "d1").await.unwrap().unwrap();
        assert_eq!(
            row.event_summary.as_deref(),
            Some(r#"{"action":"opened","number":7}"#)
        );
        assert_eq!(row.status, "pending");
        assert_eq!(row.user_id, Some(alice));
        assert_eq!(row.repo.as_deref(), Some("o/r"));

        // pending lists it
        assert_eq!(admin.pending(10).await.unwrap().len(), 1);

        // claim: pending → processing, atomically only one wins
        assert!(admin.claim(id).await.unwrap());
        assert!(
            !admin.claim(id).await.unwrap(),
            "the second claim must lose"
        );

        // mark_failed: processing → failed with a bounded reason
        assert_eq!(admin.mark_failed(id, "boom").await.unwrap(), 1);
        let after = admin.get("github", "d1").await.unwrap().unwrap();
        assert_eq!(after.status, "failed");
        assert_eq!(after.error.as_deref(), Some("boom"));
        // a failed row is no longer pending
        assert!(admin.pending(10).await.unwrap().is_empty());
    }
}

/// Outbound webhook targets (X13): CRUD, the enabled-only fan-out
/// list, the per-user cap counter and cross-user isolation.
mod outbound_webhooks_repo {
    use super::*;
    use crate::types::NewOutboundWebhook;

    async fn mkuser(db: &crate::Db, email: &str) -> Uuid {
        db.admin()
            .users
            .create(email, "U", "local", Some(b"h"))
            .await
            .unwrap()
    }

    fn mk(name: &str, url: &str) -> NewOutboundWebhook {
        NewOutboundWebhook {
            name: name.to_string(),
            url: url.to_string(),
            enabled: true,
            hmac_secret: None,
            events: r#"["run.finished"]"#.to_string(),
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn outbound_webhooks_crud_enabled_list_and_scoping() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let bob = mkuser(&db, "bob@example.com").await;
        let scoped = db.for_user(alice).outbound_webhooks();

        let on = scoped
            .insert(mk("slack", "https://hooks.example.com/slack"))
            .await
            .unwrap();
        let off = scoped
            .insert(NewOutboundWebhook {
                enabled: false,
                ..mk("ntfy", "https://ntfy.example.com/t")
            })
            .await
            .unwrap();
        assert_eq!(scoped.list().await.unwrap().len(), 2);
        assert_eq!(scoped.count().await.unwrap(), 2);

        // The dispatcher's fan-out set is the enabled rows only.
        let enabled = scoped.list_enabled().await.unwrap();
        assert_eq!(enabled.len(), 1);
        assert_eq!(enabled[0].id, on.id);
        assert_eq!(enabled[0].name, "slack");
        assert!(enabled[0].hmac_secret.is_none());

        // Toggle: off → on makes it part of the fan-out set.
        assert_eq!(scoped.set_enabled(off.id, true).await.unwrap(), 1);
        assert_eq!(scoped.list_enabled().await.unwrap().len(), 2);
        assert_eq!(scoped.set_enabled(on.id, false).await.unwrap(), 1);
        assert_eq!(scoped.list_enabled().await.unwrap().len(), 1);

        // UNIQUE (user_id, name)
        let dup = scoped
            .insert(mk("slack", "https://other.example.com"))
            .await;
        assert!(
            matches!(dup, Err(crate::Error::Conflict(_))),
            "duplicate name must be Conflict, got {dup:?}"
        );

        // per-user scoping: bob sees nothing of alice's
        let bob_scoped = db.for_user(bob).outbound_webhooks();
        assert!(bob_scoped.list().await.unwrap().is_empty());
        assert!(bob_scoped.list_enabled().await.unwrap().is_empty());
        assert_eq!(bob_scoped.count().await.unwrap(), 0);
        assert_eq!(bob_scoped.delete(on.id).await.unwrap(), 0);
        assert_eq!(bob_scoped.set_enabled(on.id, true).await.unwrap(), 0);

        // delete: alice's own row goes, a second delete is a no-op
        assert_eq!(scoped.delete(on.id).await.unwrap(), 1);
        assert_eq!(scoped.delete(on.id).await.unwrap(), 0);
        assert_eq!(scoped.list().await.unwrap().len(), 1);

        // The sealed-secret column round-trips verbatim (the route
        // seals with the vault key; the repo must not touch it).
        let sealed = r#"{"nonce":"aabbccddeeff001122334455","ciphertext":"deadbeef"}"#;
        let row = scoped
            .insert(NewOutboundWebhook {
                hmac_secret: Some(sealed.to_string()),
                ..mk("signed", "https://signed.example.com/hook")
            })
            .await
            .unwrap();
        assert_eq!(row.hmac_secret.as_deref(), Some(sealed));
    }
}

/// X12 audit center: `Events::list_for_user` — per-user scoping,
/// exact `kind` filter, RFC 3339 `since` filter, limit cap.
mod events_repo {
    use super::*;
    use chrono::{DateTime, Utc};

    async fn mkuser(db: &crate::Db, email: &str) -> Uuid {
        db.admin()
            .users
            .create(email, "U", "local", Some(b"h"))
            .await
            .unwrap()
    }

    /// Re-emit through `to_rfc3339()` so the inserted TEXT matches
    /// the format the repository's own writes and the `since`
    /// filter produce.
    fn ts(s: &str) -> String {
        DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&Utc)
            .to_rfc3339()
    }

    async fn insert_event(db: &crate::Db, user: Uuid, kind: &str, occurred_at: &str) {
        db.raw_insert_one_str(
            "INSERT INTO auth_events (id, user_id, kind, provider, occurred_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            &[
                &Uuid::new_v4().to_string(),
                &user.to_string(),
                kind,
                "local",
                &ts(occurred_at),
            ],
        )
        .await
        .unwrap();
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn list_for_user_scoping_filters_and_limit() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let bob = mkuser(&db, "bob@example.com").await;

        insert_event(&db, alice, "login_success", "2026-01-01T00:00:00Z").await;
        insert_event(&db, alice, "logout", "2026-06-01T00:00:00Z").await;
        insert_event(&db, alice, "login_failure", "2026-12-01T00:00:00Z").await;
        insert_event(&db, bob, "login_success", "2026-07-01T00:00:00Z").await;

        let events = db.admin().events;

        // Newest first, per-user scope.
        let all = events.list_for_user(alice, 50, None, None).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].kind, "login_failure");
        assert_eq!(all[1].kind, "logout");
        assert_eq!(all[2].kind, "login_success");
        assert!(all.iter().all(|e| e.user_id == Some(alice)));
        assert!(all.iter().all(|e| e.id.get_version_num() == 4));

        // bob sees only his own row.
        let bobs = events.list_for_user(bob, 50, None, None).await.unwrap();
        assert_eq!(bobs.len(), 1);
        assert_eq!(bobs[0].kind, "login_success");

        // Exact kind filter.
        let logins = events
            .list_for_user(alice, 50, Some("login_success"), None)
            .await
            .unwrap();
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0].kind, "login_success");

        // `since` filter (RFC 3339): drops the January row.
        let recent = events
            .list_for_user(alice, 50, None, Some("2026-05-01T00:00:00Z"))
            .await
            .unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].kind, "login_failure");
        assert_eq!(recent[1].kind, "logout");

        // Limit cap.
        let capped = events.list_for_user(alice, 2, None, None).await.unwrap();
        assert_eq!(capped.len(), 2);

        // An unparseable `since` fails closed with a 400-shaped
        // error instead of silently dropping the filter.
        let bad = events
            .list_for_user(alice, 50, None, Some("not-a-timestamp"))
            .await;
        assert!(matches!(bad, Err(crate::Error::BadRequest(_))));
    }
}

/// X12 audit center: `WebhookEvents::list_for_user` — per-user
/// scoping, status filter, limit cap.
mod webhook_events_repo {
    use super::*;
    use crate::types::NewWebhookEvent;

    async fn mkuser(db: &crate::Db, email: &str) -> Uuid {
        db.admin()
            .users
            .create(email, "U", "local", Some(b"h"))
            .await
            .unwrap()
    }

    async fn deliver(db: &crate::Db, delivery_id: &str, user: Option<Uuid>) -> Uuid {
        let id = Uuid::new_v4();
        db.admin()
            .webhook_events
            .insert_if_absent(NewWebhookEvent {
                id,
                source: "github".to_string(),
                delivery_id: delivery_id.to_string(),
                payload_sha256: "abc123".to_string(),
                event_summary: None,
            })
            .await
            .unwrap();
        if let Some(user) = user {
            db.admin()
                .webhook_events
                .attach("github", delivery_id, Some("push"), Some("org/repo"), user)
                .await
                .unwrap();
        }
        id
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn list_for_user_scoping_and_status_filter() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let bob = mkuser(&db, "bob@example.com").await;

        deliver(&db, "d1", Some(alice)).await;
        let d2 = deliver(&db, "d2", Some(alice)).await;
        deliver(&db, "d3", Some(bob)).await;
        deliver(&db, "d4", None).await;

        let events = db.admin().webhook_events;

        // alice sees her two rows; bob sees his; the owner-less
        // row (unresolved binding) is invisible to everyone.
        let alices = events.list_for_user(alice, 50, None).await.unwrap();
        assert_eq!(alices.len(), 2);
        assert!(alices.iter().all(|e| e.user_id == Some(alice)));
        let bobs = events.list_for_user(bob, 50, None).await.unwrap();
        assert_eq!(bobs.len(), 1);
        assert_eq!(bobs[0].delivery_id, "d3");

        // Status filter: d2 moves to `failed` (no run link — the
        // `run_id` column FKs blueprint_runs, and the drain owns
        // that transition in production), the rest stay `pending`.
        events.mark_failed(d2, "stale event").await.unwrap();
        let failed = events
            .list_for_user(alice, 50, Some("failed"))
            .await
            .unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].delivery_id, "d2");
        assert_eq!(failed[0].error.as_deref(), Some("stale event"));
        let pending = events
            .list_for_user(alice, 50, Some("pending"))
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].delivery_id, "d1");

        // Limit cap.
        let capped = events.list_for_user(alice, 1, None).await.unwrap();
        assert_eq!(capped.len(), 1);
    }
}

/// Specs repository: CRUD,
/// per-user scoping and the compare-and-set stage transitions the
/// human gates and the `spec_write` tool run through.
mod specs_repo {
    use super::*;
    use crate::types::NewSpec;

    async fn mkuser(db: &crate::Db, email: &str) -> Uuid {
        db.admin()
            .users
            .create(email, "U", "local", Some(b"h"))
            .await
            .unwrap()
    }

    fn new_spec(title: &str) -> NewSpec {
        NewSpec {
            id: Uuid::new_v4(),
            session_id: None,
            sandbox_id: None,
            title: title.to_string(),
            intake: "add CSV export".to_string(),
            stage: "spec_draft".to_string(),
            spec_path: ".nagent/specs/x.md".to_string(),
        }
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn crud_scoping_and_cas_transitions() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let bob = mkuser(&db, "bob@example.com").await;
        let scoped = db.for_user(alice).specs();

        let row = scoped.create(new_spec("CSV export")).await.unwrap();
        assert_eq!(row.stage, "spec_draft");
        assert_eq!(scoped.count().await.unwrap(), 1);
        assert_eq!(
            scoped.get_by_id(row.id).await.unwrap().unwrap().title,
            "CSV export"
        );
        assert_eq!(scoped.list().await.unwrap().len(), 1);

        // CAS: applies only from the expected stage.
        assert!(
            scoped
                .transition(row.id, &["spec_draft"], "spec_review")
                .await
                .unwrap()
        );
        // …and not again from a stale `from`.
        assert!(
            !scoped
                .transition(row.id, &["spec_draft"], "plan_draft")
                .await
                .unwrap()
        );
        assert_eq!(
            scoped.get_by_id(row.id).await.unwrap().unwrap().stage,
            "spec_review"
        );
        // Empty `from` fails closed.
        assert!(!scoped.transition(row.id, &[], "tasked").await.unwrap());

        // Per-user scoping: bob sees nothing, and his delete cannot
        // touch alice's row.
        let bob_scoped = db.for_user(bob).specs();
        assert!(bob_scoped.list().await.unwrap().is_empty());
        assert!(bob_scoped.get_by_id(row.id).await.unwrap().is_none());
        assert_eq!(bob_scoped.delete(row.id).await.unwrap(), 0);
        assert_eq!(scoped.delete(row.id).await.unwrap(), 1);
        assert!(scoped.get_by_id(row.id).await.unwrap().is_none());
    }

    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn list_for_session_filters() {
        let db = sqlite_db().await;
        let alice = mkuser(&db, "alice@example.com").await;
        let session_a = Uuid::new_v4();
        // The `session_id` FK is enforced — bind a real session first.
        db.for_user(alice)
            .chat_sessions()
            .bind(session_a)
            .await
            .unwrap();
        let scoped = db.for_user(alice).specs();

        let mut first = new_spec("a");
        first.session_id = Some(session_a);
        scoped.create(first).await.unwrap();
        scoped.create(new_spec("b")).await.unwrap();

        assert_eq!(scoped.list_for_session(session_a).await.unwrap().len(), 1);
        assert_eq!(scoped.list().await.unwrap().len(), 2);

        // Deleting the session keeps the spec row (SET NULL) — the
        // lifecycle record + gate audit outlive the worktree.
        assert_eq!(
            db.for_user(alice)
                .chat_sessions()
                .delete(&session_a.to_string())
                .await
                .unwrap(),
            1
        );
        let after = scoped
            .get_by_id(
                scoped
                    .list()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|s| s.title == "a")
                    .unwrap()
                    .id,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(after.session_id.is_none());
    }
}

/// Runtime coverage for the PG native-types refactor (UUID /
/// BOOLEAN / TIMESTAMPTZ columns). The parity tests above only
/// exercise a handful of repositories; every PG module rewritten for
/// native types gets at least one write + read round-trip here so a
/// bind/decode type mismatch fails loudly instead of hiding.
#[cfg(feature = "db-postgres")]
mod pg_native_smoke {
    use chrono::{Duration, Utc};
    use uuid::Uuid;

    use crate::chat_compactions::NewCompaction;
    use crate::chat_message_blocks::NewBlock;
    use crate::chat_messages::NewMessage;
    use crate::chat_tool_events::NewToolEvent;
    use crate::sandboxes::NewSandbox;
    use crate::types::*;

    async fn fresh_user(db: &crate::Db, tag: &str) -> Uuid {
        db.admin()
            .users
            .create(
                &format!("pg-smoke-{tag}@example.com"),
                "PG Smoke",
                "local",
                Some(b"h"),
            )
            .await
            .expect("create user")
    }

    #[tokio::test]
    #[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
    async fn chat_surface_round_trips() {
        let Some(db) = super::try_pg_db().await else {
            return;
        };
        let user = fresh_user(&db, "chat").await;
        let scoped = db.for_user(user);
        let session = Uuid::new_v4();
        let sid = session.to_string();

        // chat_sessions: UUID binds, BOOLEAN archived, TIMESTAMPTZ stamps.
        let sessions = scoped.chat_sessions();
        sessions.bind(session).await.expect("bind session");
        sessions.touch_and_verify(session).await.expect("touch");
        assert_eq!(
            sessions
                .set_title(&sid, "Alpha project")
                .await
                .expect("set title"),
            1
        );
        sessions
            .set_worktree(&sid, Some("{\"dest\":\"/tmp/w\"}"))
            .await
            .expect("set worktree");
        let sandbox = scoped
            .sandboxes()
            .create(NewSandbox {
                name: "pg-smoke-chat".into(),
                root: "/tmp/pg-smoke-chat".into(),
            })
            .await
            .expect("create sandbox")
            .id;
        sessions
            .set_sandbox(&sid, Some(sandbox))
            .await
            .expect("set sandbox");
        assert_eq!(
            sessions.get_sandbox(&sid).await.expect("get sandbox"),
            Some(sandbox)
        );
        assert_eq!(sessions.set_archived(&sid, true).await.expect("archive"), 1);
        let visible = sessions
            .list_filtered(100, None, false)
            .await
            .expect("list visible");
        assert!(visible.is_empty(), "archived session must be filtered out");
        let all = sessions
            .list_filtered(100, Some("alpha"), true)
            .await
            .expect("list all");
        assert_eq!(all.len(), 1);
        let row = &all[0];
        assert!(row.archived);
        assert_eq!(row.title, "Alpha project");
        assert_eq!(row.sandbox_id, Some(sandbox));
        assert_eq!(row.worktree.as_deref(), Some("{\"dest\":\"/tmp/w\"}"));
        let _stamps: (chrono::DateTime<Utc>, chrono::DateTime<Utc>) =
            (row.created_at, row.last_seen_at);
        sessions.set_archived(&sid, false).await.expect("unarchive");

        // chat_messages: append/list/edit/last_ordinal round-trip.
        let messages = scoped.chat_messages();
        let msg_id = Uuid::new_v4();
        let rec = messages
            .append(
                session,
                NewMessage {
                    id: msg_id,
                    role: "user".into(),
                    content: "hello pg".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .expect("append message");
        assert_eq!(rec.id, msg_id);
        assert_eq!(rec.version, 1);
        let edited = messages
            .edit(session, msg_id, "hello pg v2", 1)
            .await
            .expect("edit message");
        assert_eq!(edited.content, "hello pg v2");
        assert_eq!(edited.version, 2);
        let list = messages.list(session).await.expect("list messages");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content, "hello pg v2");
        let (last_id, last_ord, last_role) = messages
            .last_ordinal(session)
            .await
            .expect("last ordinal")
            .expect("row");
        assert_eq!(last_id, msg_id);
        assert_eq!(last_ord, 1);
        assert_eq!(last_role, "user");

        // chat_compactions: NOW() insert + RETURNING decode.
        let compactions = scoped.chat_compactions();
        let comp = compactions
            .upsert(
                session,
                NewCompaction {
                    id: Uuid::new_v4(),
                    summary: "summary text".into(),
                    covered_through: 1,
                },
            )
            .await
            .expect("upsert compaction");
        assert_eq!(comp.summary, "summary text");
        assert_eq!(comp.covered_through, 1);
        let fetched = compactions
            .get(session)
            .await
            .expect("get compaction")
            .expect("row");
        assert_eq!(fetched.id, comp.id);

        // chat_tool_events: BOOLEAN ok + BIGINT duration + NOW() ts.
        let tool_events = scoped.chat_tool_events();
        let ev = tool_events
            .append(
                session,
                NewToolEvent {
                    id: Uuid::new_v4(),
                    tool_call_id: "call-1".into(),
                    name: "read_file".into(),
                    ok: true,
                    content_full: "full".into(),
                    content_llm: "llm".into(),
                    duration_ms: Some(42),
                    decision: None,
                },
            )
            .await
            .expect("append tool event");
        assert!(ev.ok);
        assert_eq!(ev.duration_ms, Some(42));
        let events = tool_events.list(session).await.expect("list tool events");
        assert_eq!(events.len(), 1);
        assert!(events[0].ok);

        // chat_message_blocks: UUID message_id binds + ordered list.
        let blocks_repo = scoped.chat_message_blocks();
        blocks_repo
            .replace_for_message(
                session,
                msg_id,
                &[NewBlock::text(0, "block a"), NewBlock::text(1, "block b")],
            )
            .await
            .expect("replace blocks");
        let blocks = blocks_repo
            .list_for_session(session)
            .await
            .expect("list blocks");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].message_id, msg_id);
        assert_eq!(blocks[1].payload, "block b");
    }

    #[tokio::test]
    #[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
    async fn scheduling_surface_round_trips() {
        let Some(db) = super::try_pg_db().await else {
            return;
        };
        let user = fresh_user(&db, "sched").await;
        let admin = db.admin();
        let now = Utc::now();

        // blueprints + tasks + runs: UUID FK binds, TIMESTAMPTZ decode.
        let bp = admin
            .blueprints
            .create(
                user,
                NewBlueprint {
                    name: "bp1".into(),
                    description: "d".into(),
                    graph: "{}".into(),
                    skills: None,
                },
            )
            .await
            .expect("create blueprint");
        let task = admin
            .tasks
            .create(
                user,
                NewTask {
                    name: "task1".into(),
                    blueprint_id: bp.id,
                    params: "{}".into(),
                    sandbox_id: None,
                    require_green_ci: true,
                },
            )
            .await
            .expect("create task");
        assert!(task.require_green_ci);
        assert_eq!(task.blueprint_id, bp.id);
        let run = admin
            .blueprints
            .start_run(
                user,
                NewBlueprintRun {
                    blueprint_id: bp.id,
                    inputs: "{}".into(),
                    source: "manual".into(),
                    schedule_id: None,
                    webhook_event_id: None,
                    sandbox_id: None,
                },
            )
            .await
            .expect("start run");
        assert_eq!(run.status, "running");
        let finished = admin
            .blueprints
            .finish_run(user, run.id, "ok", Some("{\"n\":1}"), None)
            .await
            .expect("finish run")
            .expect("row");
        assert_eq!(finished.status, "ok");
        assert!(finished.finished_at.is_some());
        let recent = admin
            .blueprints
            .list_recent_runs(user, 10)
            .await
            .expect("recent runs");
        assert!(recent.iter().any(|r| r.id == run.id));

        // schedules: BOOLEAN enabled, due/claim/mark_finished.
        let sched = admin
            .schedules
            .create(
                user,
                NewSchedule {
                    task_id: task.id,
                    cron: "* * * * *".into(),
                    enabled: true,
                    autonomy: "l0".into(),
                    report: "none".into(),
                    next_run_at: now - Duration::seconds(60),
                },
            )
            .await
            .expect("create schedule");
        assert!(sched.enabled);
        let due = admin.schedules.due(now, 100).await.expect("due schedules");
        assert!(due.iter().any(|s| s.id == sched.id));
        assert_eq!(
            admin
                .schedules
                .claim(sched.id, now + Duration::seconds(300))
                .await
                .expect("claim schedule"),
            1
        );
        assert_eq!(
            admin
                .schedules
                .mark_finished(user, sched.id, run.id)
                .await
                .expect("mark finished"),
            1
        );
        let listed = admin.schedules.list(user).await.expect("list schedules");
        let s = listed.iter().find(|s| s.id == sched.id).expect("row");
        assert_eq!(s.last_run_id, Some(run.id));
        assert!(s.last_run_at.is_some());

        // monitors: same shape + cursor/last_run_id via record_check.
        let mon = admin
            .monitors
            .create(
                user,
                NewMonitor {
                    name: "mon1".into(),
                    kind: "github_prs".into(),
                    repo: "org/repo".into(),
                    interval_secs: 60,
                    task_id: task.id,
                    enabled: true,
                    next_check_at: now - Duration::seconds(60),
                },
            )
            .await
            .expect("create monitor");
        assert!(mon.enabled);
        let due = admin.monitors.due(now, 100).await.expect("due monitors");
        assert!(due.iter().any(|m| m.id == mon.id));
        assert_eq!(
            admin
                .monitors
                .claim(mon.id, now + Duration::seconds(60))
                .await
                .expect("claim monitor"),
            1
        );
        assert_eq!(
            admin
                .monitors
                .record_check(mon.id, Some("{\"c\":1}"), Some(run.id))
                .await
                .expect("record check"),
            1
        );
        let listed = admin.monitors.list(user).await.expect("list monitors");
        let m = listed.iter().find(|m| m.id == mon.id).expect("row");
        assert_eq!(m.cursor, "{\"c\":1}");
        assert_eq!(m.last_run_id, Some(run.id));
        assert!(m.last_checked_at.is_some());

        // reminders: scoped writes + enum-level due/mark_fired.
        let scoped = db.for_user(user);
        let reminder = scoped
            .reminders()
            .create(NewReminder {
                message: "ping".into(),
                fire_at: now - Duration::seconds(30),
            })
            .await
            .expect("create reminder");
        let due = admin.reminders.due(now, 100).await.expect("due reminders");
        assert!(due.iter().any(|r| r.id == reminder.id));
        let fired = admin
            .reminders
            .mark_fired(reminder.id, now)
            .await
            .expect("mark fired")
            .expect("row");
        assert_eq!(fired.status, "fired");
        assert!(fired.fired_at.is_some());
        assert_eq!(
            scoped
                .reminders()
                .mark_delivered(reminder.id, now)
                .await
                .expect("mark delivered"),
            1
        );
        let undelivered = scoped.reminders().undelivered().await.expect("undelivered");
        assert!(undelivered.is_empty());

        // specs: UUID binds + stage CAS transition.
        let spec_id = Uuid::new_v4();
        admin
            .specs
            .create(
                user,
                NewSpec {
                    id: spec_id,
                    session_id: Some(session_id_of(&db, user).await),
                    sandbox_id: None,
                    title: "spec".into(),
                    intake: "build a thing".into(),
                    stage: "spec_draft".into(),
                    spec_path: ".nagent/specs/x.md".into(),
                },
            )
            .await
            .expect("create spec");
        assert!(
            admin
                .specs
                .transition(user, spec_id, &["spec_draft"], "spec_review")
                .await
                .expect("transition")
        );
        assert!(
            !admin
                .specs
                .transition(user, spec_id, &["spec_draft"], "plan_draft")
                .await
                .expect("stale transition")
        );
        let spec = admin
            .specs
            .get_by_id(spec_id)
            .await
            .expect("get spec")
            .expect("row");
        assert_eq!(spec.stage, "spec_review");

        // run_events + artifacts: UUID run_id binds, seq ordering.
        let rev = scoped.run_events();
        let ev = rev
            .append(NewRunEvent {
                run_id: run.id,
                seq: 1,
                event: "{\"event\":\"start\"}".into(),
            })
            .await
            .expect("append run event");
        assert_eq!(ev.run_id, run.id);
        assert_eq!(ev.seq, 1);
        let after = rev.list_after(run.id, 0, 10).await.expect("list after");
        assert_eq!(after.len(), 1);
        let art = rev
            .put_artifact(NewRunArtifact {
                run_id: run.id,
                name: "result.json".into(),
                kind: "output".into(),
                content_type: "application/json".into(),
                body: "{}".into(),
            })
            .await
            .expect("put artifact");
        assert_eq!(art.size, 2);
        let fetched = rev
            .get_artifact(run.id, "result.json")
            .await
            .expect("get artifact")
            .expect("row");
        assert_eq!(fetched.body, "{}");

        // pending_approvals: create/list/decide + record_auto.
        let pa = admin
            .pending_approvals
            .create(
                user,
                NewPendingApproval {
                    run_id: run.id,
                    tool_name: "shell".into(),
                    args_summary: "ls".into(),
                },
            )
            .await
            .expect("create approval");
        assert_eq!(pa.status, "pending");
        assert!(pa.decided_at.is_none());
        let decided = admin
            .pending_approvals
            .decide(user, pa.id, "approved")
            .await
            .expect("decide")
            .expect("row");
        assert_eq!(decided.status, "approved");
        assert!(decided.decided_at.is_some());
        let auto = admin
            .pending_approvals
            .record_auto(user, run.id, "read_file", "x")
            .await
            .expect("record auto");
        assert_eq!(auto.status, "approved");
        assert_eq!(auto.decided_by.as_deref(), Some("scoped_grant"));

        // webhook_bindings + webhook_events: enabled BOOLEAN, NOW() stamps.
        let binding = admin
            .webhook_bindings
            .create(
                user,
                NewWebhookBinding {
                    source: "github".into(),
                    repo: "org/repo".into(),
                    event: "push".into(),
                    task_id: task.id,
                    enabled: true,
                },
            )
            .await
            .expect("create binding");
        assert!(binding.enabled);
        let matched = admin
            .webhook_bindings
            .find_match(user, "github", "org/repo", "push")
            .await
            .expect("find match")
            .expect("row");
        assert_eq!(matched.id, binding.id);

        let ev_id = Uuid::new_v4();
        assert!(
            admin
                .webhook_events
                .insert_if_absent(NewWebhookEvent {
                    id: ev_id,
                    source: "github".into(),
                    delivery_id: format!("delivery-{ev_id}"),
                    payload_sha256: "abc123".into(),
                    event_summary: None,
                })
                .await
                .expect("insert event")
        );
        admin
            .webhook_events
            .attach(
                "github",
                &format!("delivery-{ev_id}"),
                Some("push"),
                Some("org/repo"),
                user,
            )
            .await
            .expect("attach event");
        let ev = admin
            .webhook_events
            .get("github", &format!("delivery-{ev_id}"))
            .await
            .expect("get event")
            .expect("row");
        assert_eq!(ev.user_id, Some(user));
        assert_eq!(ev.status, "pending");
        assert!(
            admin
                .webhook_events
                .claim(ev.id)
                .await
                .expect("claim event")
        );
        assert_eq!(
            admin
                .webhook_events
                .mark_processed(ev.id, run.id)
                .await
                .expect("mark processed"),
            1
        );
        let done = admin
            .webhook_events
            .get_by_run(run.id)
            .await
            .expect("get by run")
            .expect("row");
        assert_eq!(done.status, "processed");
        assert!(done.processed_at.is_some());
        assert_eq!(done.run_id, Some(run.id));
    }

    #[tokio::test]
    #[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
    async fn memory_surface_round_trips() {
        let Some(db) = super::try_pg_db().await else {
            return;
        };
        let user = fresh_user(&db, "mem").await;
        let admin = db.admin();
        let now = Utc::now();
        let session = Uuid::new_v4();

        // memories: source_session_id ::uuid cast on write, Option<Uuid>
        // decode on read, revision CAS round-trip through ::timestamptz.
        let mem_id = admin
            .memories
            .upsert(
                user,
                NewMemoryRequest {
                    subject: "prefers".into(),
                    predicate: "dark_mode".into(),
                    value_nonce: vec![1; 12],
                    value_ciphertext: vec![2; 32],
                    notes_nonce: None,
                    notes_ciphertext: None,
                    tags: "ui".into(),
                    confidence: 0.9,
                    source_session_id: Some(session.to_string()),
                    source_kind: "chat".into(),
                },
            )
            .await
            .expect("upsert memory");
        let detail = admin
            .memories
            .get_detail(user, mem_id)
            .await
            .expect("get detail")
            .expect("row");
        assert_eq!(
            detail.source_session_id.as_deref(),
            Some(session.to_string().as_str())
        );
        assert_eq!(detail.confidence, 0.9);
        let recalled = admin
            .memories
            .recall(user, None, None, None, 10)
            .await
            .expect("recall");
        assert!(recalled.iter().any(|m| m.id == mem_id));
        let meta = admin.memories.list_meta(user, 10).await.expect("list meta");
        assert!(meta.iter().any(|m| m.id == mem_id));

        // CAS: the revision token read back must be accepted once, then
        // rejected once stale (exercises the ::timestamptz comparison).
        let new_rev = admin
            .memories
            .update(
                user,
                mem_id,
                MemoryUpdateRequest {
                    subject: "prefers".into(),
                    predicate: "dark_mode".into(),
                    tags: "ui".into(),
                    value_nonce: vec![1; 12],
                    value_ciphertext: vec![3; 32],
                    notes_nonce: None,
                    notes_ciphertext: None,
                    confidence: 0.8,
                },
                &detail.revision,
            )
            .await
            .expect("cas update")
            .expect("first update accepted");
        assert_ne!(new_rev, detail.revision);
        let stale = admin
            .memories
            .update(
                user,
                mem_id,
                MemoryUpdateRequest {
                    subject: "prefers".into(),
                    predicate: "dark_mode".into(),
                    tags: "ui".into(),
                    value_nonce: vec![1; 12],
                    value_ciphertext: vec![4; 32],
                    notes_nonce: None,
                    notes_ciphertext: None,
                    confidence: 0.7,
                },
                &detail.revision,
            )
            .await
            .expect("stale cas update");
        assert!(stale.is_none(), "stale revision must be rejected");

        // decay_stale: cutoff string cast through AT TIME ZONE 'UTC'.
        let cutoff = (now - Duration::days(30))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        admin
            .memories
            .decay_stale(user, 0.9, 0.05, &cutoff)
            .await
            .expect("decay stale");
        admin
            .memories
            .set_confidence(user, mem_id, 0.5)
            .await
            .expect("set confidence");
        assert_eq!(
            admin.memories.forget(user, mem_id).await.expect("forget"),
            1
        );

        // project_memories: store with ::uuid + DateTime binds, digest
        // upsert, session lookups with ::uuid casts, CAS update.
        let pm_id = admin
            .project_memories
            .store(
                user,
                NewProjectMemory {
                    project_key: "proj".into(),
                    kind: "fact".into(),
                    content_nonce: vec![1; 12],
                    content_ciphertext: vec![2; 32],
                    confidence: 0.9,
                    source_session_id: Some(session.to_string()),
                    expires_at: Some(now + Duration::hours(1)),
                },
            )
            .await
            .expect("store project memory");
        let detail = admin
            .project_memories
            .get_detail(user, pm_id)
            .await
            .expect("get project memory")
            .expect("row");
        assert_eq!(
            detail.source_session_id.as_deref(),
            Some(session.to_string().as_str())
        );
        assert!(detail.expires_at.is_some());

        let digest_session = Uuid::new_v4();
        let digest_id = admin
            .project_memories
            .upsert_automatic_digest(
                user,
                NewAutomaticDigest {
                    project_key: "proj".into(),
                    content_nonce: vec![1; 12],
                    content_ciphertext: vec![2; 32],
                    confidence: 0.95,
                    source_session_id: digest_session,
                },
            )
            .await
            .expect("upsert digest");
        // Re-upsert same session: ON CONFLICT path with NOW() updated_at.
        let digest_id2 = admin
            .project_memories
            .upsert_automatic_digest(
                user,
                NewAutomaticDigest {
                    project_key: "proj".into(),
                    content_nonce: vec![1; 12],
                    content_ciphertext: vec![9; 32],
                    confidence: 0.99,
                    source_session_id: digest_session,
                },
            )
            .await
            .expect("re-upsert digest");
        assert_eq!(digest_id, digest_id2, "upsert keeps row identity");

        let by_session = admin
            .project_memories
            .digest_for_session(user, "proj", &digest_session.to_string())
            .await
            .expect("digest for session")
            .expect("row");
        assert_eq!(by_session.id, digest_id);
        assert_eq!(by_session.confidence, 0.99);
        let excluded = admin
            .project_memories
            .latest_digest_excluding(user, "proj", Some(&session.to_string()))
            .await
            .expect("latest excluding")
            .expect("row");
        assert_eq!(excluded.id, digest_id);
        let no_excl = admin
            .project_memories
            .latest_digest_excluding(user, "proj", None)
            .await
            .expect("latest no excl")
            .expect("row");
        assert_eq!(no_excl.id, digest_id);

        let recalled = admin
            .project_memories
            .recall(user, "proj", None, 10)
            .await
            .expect("recall project");
        assert!(recalled.iter().any(|m| m.id == pm_id));

        let new_rev = admin
            .project_memories
            .update(
                user,
                pm_id,
                ProjectMemoryUpdateRequest {
                    kind: "fact".into(),
                    content_nonce: vec![1; 12],
                    content_ciphertext: vec![5; 32],
                    confidence: 0.8,
                },
                &detail.revision,
            )
            .await
            .expect("cas update project")
            .expect("accepted");
        assert_ne!(new_rev, detail.revision);
        let stale = admin
            .project_memories
            .update(
                user,
                pm_id,
                ProjectMemoryUpdateRequest {
                    kind: "fact".into(),
                    content_nonce: vec![1; 12],
                    content_ciphertext: vec![6; 32],
                    confidence: 0.7,
                },
                &detail.revision,
            )
            .await
            .expect("stale cas project");
        assert!(stale.is_none());

        let cutoff = (now - Duration::days(30))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        admin
            .project_memories
            .decay_stale(user, 0.9, 0.05, &cutoff)
            .await
            .expect("decay project");
        let summaries = admin
            .project_memories
            .project_summaries(user)
            .await
            .expect("summaries");
        assert!(summaries.iter().any(|s| s.project_key == "proj"));
        let meta = admin
            .project_memories
            .list_meta(user, Some("proj"), None, 10, 0)
            .await
            .expect("list meta project");
        assert!(meta.iter().any(|m| m.id == pm_id));

        // project_maps: UUID id bind + TIMESTAMPTZ detected/expires.
        let map = admin
            .project_maps
            .put(
                user,
                NewProjectMap {
                    project_root: "/work/proj".into(),
                    repo: Some("org/repo".into()),
                    ecosystem: "rust".into(),
                    map: "{}".into(),
                    manifests: "[]".into(),
                    ttl_secs: 3600,
                },
            )
            .await
            .expect("put map");
        assert_eq!(map.ecosystem, "rust");
        let fetched = admin
            .project_maps
            .get(user, "/work/proj")
            .await
            .expect("get map")
            .expect("row");
        assert_eq!(fetched.id, map.id);
        assert!(fetched.expires_at > fetched.detected_at);
        assert_eq!(
            admin
                .project_maps
                .delete_under(user, "/work")
                .await
                .expect("delete under"),
            1
        );

        // github_cache: DateTime binds + upsert + expiry sweep.
        let entry = NewGithubCacheEntry {
            user_id: user,
            account: "acc".into(),
            tool: "list_prs".into(),
            args_hash: "h1".into(),
            payload: "{}".into(),
            etag: Some("etag-1".into()),
            fetched_at: now,
            expires_at: now + Duration::hours(1),
        };
        admin.github_cache.put(&entry).await.expect("put cache");
        let cached = admin
            .github_cache
            .get(user, "acc", "list_prs", "h1")
            .await
            .expect("get cache")
            .expect("row");
        assert_eq!(cached.etag.as_deref(), Some("etag-1"));
        admin
            .github_cache
            .touch(user, "acc", "list_prs", "h1", now, now + Duration::hours(2))
            .await
            .expect("touch cache");
        assert_eq!(
            admin
                .github_cache
                .delete_expired(now + Duration::hours(3))
                .await
                .expect("delete expired"),
            1
        );
    }

    #[tokio::test]
    #[ignore = "requires NAGENT_TEST_PG_URL; run with --include-ignored in CI"]
    async fn config_and_auth_surface_round_trips() {
        let Some(db) = super::try_pg_db().await else {
            return;
        };
        let user = fresh_user(&db, "cfg").await;
        let admin = db.admin();
        let scoped = db.for_user(user);
        let now = Utc::now();

        // mcp_servers + llm_providers: BOOLEAN enabled round-trip.
        let mcp = admin
            .mcp_servers
            .create(
                user,
                NewMcpServer {
                    name: "fs".into(),
                    url: "http://localhost:9000".into(),
                    auth_kind: "none".into(),
                    enabled: true,
                    tool_allowlist: "*".into(),
                },
            )
            .await
            .expect("create mcp");
        assert!(mcp.enabled);
        let updated = admin
            .mcp_servers
            .update(
                user,
                "fs",
                NewMcpServer {
                    name: "fs".into(),
                    url: "http://localhost:9001".into(),
                    auth_kind: "none".into(),
                    enabled: false,
                    tool_allowlist: "read_*".into(),
                },
            )
            .await
            .expect("update mcp")
            .expect("row");
        assert!(!updated.enabled);
        assert_eq!(updated.tool_allowlist, "read_*");
        assert!(
            admin
                .mcp_servers
                .list_all()
                .await
                .expect("list all mcp")
                .iter()
                .any(|(uid, _)| *uid == user)
        );

        let prov = admin
            .llm_providers
            .create(
                user,
                NewLlmProvider {
                    name: "openai".into(),
                    kind: "openai".into(),
                    base_url: "https://api.openai.com".into(),
                    default_model: "gpt-4".into(),
                    visible_models: "gpt-4".into(),
                    enabled: true,
                },
            )
            .await
            .expect("create provider");
        assert!(prov.enabled);
        let updated = admin
            .llm_providers
            .update(
                user,
                "openai",
                NewLlmProvider {
                    name: "openai".into(),
                    kind: "openai".into(),
                    base_url: "https://api.openai.com".into(),
                    default_model: "gpt-4o".into(),
                    visible_models: "gpt-4o".into(),
                    enabled: false,
                },
            )
            .await
            .expect("update provider")
            .expect("row");
        assert!(!updated.enabled);
        assert_eq!(updated.default_model, "gpt-4o");

        let override_ = scoped
            .llm_internal_override()
            .upsert("gpt-4o", true)
            .await
            .expect("upsert override");
        assert!(override_.enabled);
        assert_eq!(override_.visible_models, "gpt-4o");
        let fetched = scoped
            .llm_internal_override()
            .get()
            .await
            .expect("get override")
            .expect("row");
        assert!(fetched.enabled);

        // sandboxes: BOOLEAN rules_opt_out + NOW() stamps.
        let sb = admin
            .sandboxes
            .create(
                user,
                NewSandbox {
                    name: "sb1".into(),
                    root: "/tmp/sb1".into(),
                },
            )
            .await
            .expect("create sandbox");
        assert!(!sb.rules_opt_out);
        let renamed = admin
            .sandboxes
            .rename(user, sb.id, "sb1b")
            .await
            .expect("rename sandbox")
            .expect("row");
        assert_eq!(renamed.name, "sb1b");
        let opted = admin
            .sandboxes
            .set_rules_opt_out(user, sb.id, true)
            .await
            .expect("set opt out")
            .expect("row");
        assert!(opted.rules_opt_out);
        assert!(
            admin
                .sandboxes
                .roots_for_user(user)
                .await
                .expect("roots")
                .iter()
                .any(|r| r == "/tmp/sb1")
        );

        // tool_permissions: permanent + scoped grants.
        let perms = scoped.tool_permissions();
        assert!(perms.grant("shell").await.expect("grant"));
        assert!(perms.has("shell").await.expect("has"));
        assert!(!perms.grant("shell").await.expect("re-grant is no-op"));
        let bp = admin
            .blueprints
            .create(
                user,
                NewBlueprint {
                    name: "bp-cfg".into(),
                    description: "d".into(),
                    graph: "{}".into(),
                    skills: None,
                },
            )
            .await
            .expect("create blueprint");
        let task_id = admin
            .tasks
            .create(
                user,
                NewTask {
                    name: "task-cfg".into(),
                    blueprint_id: bp.id,
                    params: "{}".into(),
                    sandbox_id: None,
                    require_green_ci: false,
                },
            )
            .await
            .expect("create task")
            .id;
        assert!(
            perms
                .grant_scoped(task_id, "read_file", Some("path=/tmp"))
                .await
                .expect("grant scoped")
        );
        assert!(
            perms
                .has_scoped(task_id, "read_file", &serde_json::json!({"path": "/tmp"}))
                .await
                .expect("has scoped")
        );
        assert!(
            !perms
                .has_scoped(task_id, "read_file", &serde_json::json!({"path": "/etc"}))
                .await
                .expect("has scoped miss")
        );
        let list = perms.list().await.expect("list perms");
        assert_eq!(list.len(), 1);
        assert!(
            list.iter().all(|r| r.task_id.is_none()),
            "scoped grants must not surface in the permanent list"
        );
        assert_eq!(
            perms
                .revoke_scoped(task_id, "read_file")
                .await
                .expect("revoke scoped"),
            1
        );
        assert_eq!(perms.revoke("shell").await.expect("revoke"), 1);

        // passkeys: UUID binds + BYTEA columns + counter update.
        let cred_id = vec![7u8; 32];
        let pk_id = admin
            .passkeys
            .insert(NewPasskeyRecord {
                id: Uuid::new_v4(),
                user_id: user,
                credential_id: cred_id.clone(),
                public_key: vec![8u8; 64],
                counter: 0,
                transports: "usb".into(),
                aaguid: None,
            })
            .await
            .expect("insert passkey");
        let pk = admin
            .passkeys
            .get_by_credential_id(&cred_id)
            .await
            .expect("get passkey")
            .expect("row");
        assert_eq!(pk.id, pk_id);
        assert_eq!(pk.user_id, user);
        assert_eq!(pk.counter, 0);
        admin
            .passkeys
            .bump_counter(pk_id, 42)
            .await
            .expect("bump counter");
        let pk = admin
            .passkeys
            .get_by_credential_id(&cred_id)
            .await
            .expect("get passkey 2")
            .expect("row");
        assert_eq!(pk.counter, 42);
        assert_eq!(
            admin
                .passkeys
                .list_for_user(user)
                .await
                .expect("list passkeys")
                .len(),
            1
        );

        // sessions (auth): token hash lookup joins users; TIMESTAMPTZ
        // expiry check; NOW() touch.
        let rec = admin
            .sessions
            .create(
                user,
                std::time::Duration::from_secs(3600),
                Some("127.0.0.1"),
                Some("smoke"),
            )
            .await
            .expect("create session");
        assert!(rec.plaintext_token.is_some());
        let (session_row, auth_user) = admin
            .sessions
            .lookup_by_token_hash(&rec.token_hash)
            .await
            .expect("lookup session")
            .expect("row");
        assert_eq!(session_row.user_id, user);
        assert_eq!(auth_user.id, user);
        assert_eq!(auth_user.email, "pg-smoke-cfg@example.com");
        admin
            .sessions
            .touch(&rec.token_hash)
            .await
            .expect("touch session");
        assert_eq!(
            admin
                .sessions
                .count_for_user(user)
                .await
                .expect("count sessions"),
            1
        );
        assert_eq!(
            admin
                .sessions
                .delete(&rec.token_hash)
                .await
                .expect("delete session"),
            1
        );
        assert!(
            admin
                .sessions
                .lookup_by_token_hash(&rec.token_hash)
                .await
                .expect("lookup deleted")
                .is_none()
        );

        // users: list/count/delete_by_email with native UUID decode.
        let listed = admin.users.list(None).await.expect("list users");
        assert!(listed.iter().any(|u| u.id == user));
        assert!(
            admin
                .users
                .count_by_provider("local")
                .await
                .expect("count provider")
                >= 1
        );
        let deleted = admin
            .users
            .delete_by_email("pg-smoke-cfg@example.com")
            .await
            .expect("delete by email");
        assert_eq!(deleted, Some(user));

        // events: fire-and-forget auth audit insert (UUID + NOW() binds).
        admin
            .events
            .record(NewAuthEvent::auth(Some(user), "login", "local"));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let n = db
            .raw_query_scalar_i64("SELECT COUNT(*) FROM auth_events WHERE kind = 'login'")
            .await
            .expect("count auth events");
        assert!(n >= 1, "auth_events row must be inserted");

        let _ = now;
    }

    /// Bind a chat session so specs can reference one.
    async fn session_id_of(db: &crate::Db, user: Uuid) -> Uuid {
        let session = Uuid::new_v4();
        db.admin()
            .chat_sessions
            .bind(session, user)
            .await
            .expect("bind session for spec");
        session
    }
}

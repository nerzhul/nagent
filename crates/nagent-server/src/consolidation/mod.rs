//! PM3 memory consolidation: the background
//! job that keeps a user's long-term memory store coherent.
//!
//! One supervisor loop (same shape as the documents purge / reminders
//! jobs) ticks every `[consolidation].interval_hours` and, per user:
//!
//! 1. **Decays** the confidence of memories that have not been
//!    recalled for [`DECAY_AFTER_DAYS`] days (`max(confidence *
//!    DECAY_FACTOR, DECAY_FLOOR)` per pass), so stale facts sink in
//!    the recall ranking without ever hitting zero. No LLM, no egress.
//! 2. **Adjudicates** (opt-in, `[consolidation].llm_adjudication`)
//!    duplicate / contradictory memories through the instance LLM:
//!    groups of two or more memories sharing a `subject` go to the
//!    [`Adjudicator`]; validated merges fold duplicates into one row
//!    and forget the drops, validated contradictions demote the loser
//!    (non-destructive). A failed or malformed adjudication skips the
//!    group — fail closed.
//!
//! The job is **opt-in** (`[consolidation].enabled = false` by
//! default): step 2 decrypts memory values and sends their content to
//! the configured LLM provider — the same egress the chat recall path
//! performs, from a background job with no active chat. Both steps
//! also honor the `[llm].allow_user_memory` kill switch.
//!
//! The PM3 "reflects over PM2 session digests" piece is deferred
//! (backlog P2-9): session digests exist since PM2 landed, but the
//! reflection / adjudication pass over them is not yet implemented.
//!
//! Every pass writes one `memory_consolidated` audit row per user
//! (counts live in the log line; the audit row records the action —
//! no memory content ever lands in an event, AGENTS.md §6).

pub mod adjudication;

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::Utc;
use secrecy::ExposeSecret;
use uuid::Uuid;

use crate::config::ConsolidationConfig;
use crate::credentials::crypto::{EncryptedSecret, decrypt, encrypt};
use crate::credentials::key::CredentialsKey;
use crate::state::LlmState;

use adjudication::{Adjudicator, Decision, LlmAdjudicator, MemoryItem};

/// Confidence multiplier applied to a stale memory per pass.
const DECAY_FACTOR: f64 = 0.9;
/// Floor the decay never crosses (a decayed memory stays visible in
/// the audit list, just ranked low).
const DECAY_FLOOR: f64 = 0.05;
/// A memory untouched (never recalled, or last recall older) for this
/// many days starts decaying.
const DECAY_AFTER_DAYS: i64 = 7;
/// A contradiction loser sinks to this confidence (non-destructive
/// demotion).
const DEMOTE_CONFIDENCE: f64 = 0.05;

#[derive(Clone, Debug)]
pub struct ConsolidationState {
    pub store: nagent_db::Db,
    pub cfg: ConsolidationConfig,
    /// The vault key — consolidation decrypts memory values to
    /// adjudicate them.
    pub credentials_key: std::sync::Arc<CredentialsKey>,
    /// The LLM subtree for the adjudication step. `None` (or a
    /// disabled config) = the job runs decay-only.
    pub llm: Option<LlmState>,
}

/// Build the consolidation state, or `None` when the job must not run:
/// `enabled = false`, the memory kill switch off (`allow_user_memory`),
/// or no credentials key (memory decryption is mandatory).
pub fn build_consolidation_state(
    cfg: &ConsolidationConfig,
    llm_cfg: &crate::config::LlmConfig,
    store: &nagent_db::Db,
    credentials_key: Option<std::sync::Arc<CredentialsKey>>,
    llm: Option<LlmState>,
) -> Option<ConsolidationState> {
    if !cfg.enabled {
        return None;
    }
    if !llm_cfg.allow_user_memory {
        return None;
    }
    let credentials_key = credentials_key?;
    Some(ConsolidationState {
        store: store.clone(),
        cfg: cfg.clone(),
        credentials_key,
        llm,
    })
}

/// Spawn the consolidation supervisor (boot-time, same pattern as the
/// scheduler / reminders supervisors). The loop never returns.
pub fn start_supervisor(state: ConsolidationState) {
    tokio::spawn(run_supervisor(state));
}

async fn run_supervisor(state: ConsolidationState) {
    let interval = Duration::from_secs(state.cfg.interval_hours.saturating_mul(3600).max(1));
    let mut ticker = tokio::time::interval(interval);
    // The first tick of `interval` fires immediately; skip it so the
    // first pass runs one full interval after boot (documents-purge
    // pattern).
    ticker.tick().await;
    loop {
        ticker.tick().await;
        if let Err(e) = run_pass(&state).await {
            tracing::warn!(error = %e, "consolidation pass failed");
        }
    }
}

/// One pass over every user (the loop is global, the rows per-user —
/// the admin iteration follows the documents-purge / scheduler
/// precedent).
async fn run_pass(state: &ConsolidationState) -> Result<(), nagent_db::Error> {
    // The adjudicator is built once per pass: `None` = decay-only
    // (switch off, no LLM, or the internal provider disabled).
    let adjudicator: Option<LlmAdjudicator> = if state.cfg.llm_adjudication
        && state.llm.as_ref().is_some_and(|l| l.client.cfg().enabled)
    {
        state.llm.clone().map(LlmAdjudicator::new)
    } else {
        None
    };
    let users = state.store.admin().users.list(None).await?;
    let adjudicator: Option<&dyn Adjudicator> = adjudicator.as_ref().map(|a| a as &dyn Adjudicator);
    for user in users {
        match consolidate_user(state, adjudicator, user.id).await {
            Ok(report) => {
                if report.decayed > 0
                    || report.project_decayed > 0
                    || report.merged > 0
                    || report.demoted > 0
                {
                    tracing::info!(
                        user_id = %user.id,
                        decayed = report.decayed,
                        project_decayed = report.project_decayed,
                        merged = report.merged,
                        demoted = report.demoted,
                        "memory consolidation pass",
                    );
                }
            }
            Err(e) => {
                tracing::warn!(user_id = %user.id, error = %e, "memory consolidation failed");
            }
        }
    }
    Ok(())
}

/// What one user's pass did (for the log line + tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassReport {
    /// Memories whose confidence the decay stepped down.
    pub decayed: u64,
    /// Project memories whose confidence the decay stepped down
    /// (plan 1797586592010 §5.5 — the same factor / floor / cutoff as
    /// the personal decay; LLM adjudication stays personal-only).
    pub project_decayed: u64,
    /// Subject groups with two or more memories (adjudicated when the
    /// adjudicator is available).
    pub groups: usize,
    /// Memories folded into a merge (the dropped duplicates).
    pub merged: u64,
    /// Memories demoted as contradiction losers.
    pub demoted: u64,
}

/// One user's consolidation pass. The adjudicator is a parameter (not
/// read from the state) so tests inject a stub; the supervisor passes
/// the [`LlmAdjudicator`] built in [`run_pass`].
pub(crate) async fn consolidate_user(
    state: &ConsolidationState,
    adjudicator: Option<&dyn Adjudicator>,
    user_id: Uuid,
) -> Result<PassReport, nagent_db::Error> {
    let mem = state.store.for_user(user_id).memories();

    // 1. Decay stale confidence (always — no LLM, no egress). The
    //    cutoff is a UTC `YYYY-MM-DD HH:MM:SS` string, the same
    //    lexicographic-compare convention `schedules.next_run_at`
    //    uses on both engines.
    let cutoff = (Utc::now() - chrono::Duration::days(DECAY_AFTER_DAYS))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let decayed = mem.decay_stale(DECAY_FACTOR, DECAY_FLOOR, &cutoff).await?;
    // Project memories decay through the SAME factor / floor / cutoff
    // (plan 1797586592010 §5.5). Digest handoff ordering uses the
    // revision / created_at, NOT confidence, so this decay never
    // hides the latest handoff; non-digest recall keeps its existing
    // confidence ordering.
    let project_decayed = state
        .store
        .for_user(user_id)
        .project_memories()
        .decay_stale(DECAY_FACTOR, DECAY_FLOOR, &cutoff)
        .await?;
    let mut report = PassReport {
        decayed,
        project_decayed,
        groups: 0,
        merged: 0,
        demoted: 0,
    };

    // 2. LLM adjudication over subject groups (opt-in).
    if let Some(adjudicator) = adjudicator {
        let rows = mem.list_all(state.cfg.max_memories_per_user).await?;
        let mut groups: BTreeMap<String, Vec<MemoryItem>> = BTreeMap::new();
        for row in rows {
            // A row that will not decrypt is skipped quietly — the
            // recall path audits its own decrypt failures; a
            // consolidation pass never surfaces memory content.
            let Some(value) = decrypt_secret(
                &state.credentials_key,
                &row.value_nonce,
                &row.value_ciphertext,
            ) else {
                continue;
            };
            let notes = match (&row.notes_nonce, &row.notes_ciphertext) {
                (Some(n), Some(c)) => decrypt_secret(&state.credentials_key, n, c),
                _ => None,
            };
            let subject = row.subject;
            groups.entry(subject.clone()).or_default().push(MemoryItem {
                id: row.id,
                subject,
                predicate: row.predicate,
                tags: row.tags,
                value,
                notes,
                confidence: row.confidence,
            });
        }
        for (subject, items) in &groups {
            // A singleton cannot be a duplicate or a contradiction.
            if items.len() < 2 {
                continue;
            }
            report.groups += 1;
            // `None` = the LLM step failed or is unavailable: skip the
            // group, never apply a guessed decision.
            let Some(decisions) = adjudicator.adjudicate(subject, items).await else {
                continue;
            };
            for decision in decisions {
                match decision {
                    Decision::Merge { keep, drop, value } => {
                        apply_merge(state, &mem, items, keep, drop, value, &mut report).await?;
                    }
                    Decision::Keep { demote, .. } => {
                        for demoted_id in demote {
                            mem.set_confidence(demoted_id, DEMOTE_CONFIDENCE).await?;
                            report.demoted += 1;
                        }
                    }
                }
            }
        }
    }

    // 3. Audit: the job ran for this user. Counts live in the log
    //    line; the event carries no memory content (AGENTS.md §6).
    let event =
        nagent_db::NewAuthEvent::auth(Some(user_id), "memory_consolidated", "consolidation");
    state.store.admin().events.record(event);
    Ok(report)
}

/// Fold a validated merge: upsert the merged fact on the kept row
/// (same triple → the row id survives, confidence is the scanned one)
/// and forget the dropped duplicates. The upsert runs BEFORE the
/// forgets so the merged fact exists before any source row disappears.
async fn apply_merge(
    state: &ConsolidationState,
    mem: &nagent_db::memories::ScopedMemories,
    items: &[MemoryItem],
    keep: Uuid,
    drop: Vec<Uuid>,
    value: String,
    report: &mut PassReport,
) -> Result<(), nagent_db::Error> {
    let Some(keep_item) = items.iter().find(|i| i.id == keep) else {
        return Ok(());
    };
    let sealed = encrypt(&state.credentials_key, &value)
        .map_err(|_| nagent_db::Error::Internal("consolidation: encryption failed".into()))?;
    mem.upsert(nagent_db::NewMemoryRequest {
        subject: keep_item.subject.clone(),
        predicate: keep_item.predicate.clone(),
        value_nonce: sealed.nonce,
        value_ciphertext: sealed.ciphertext,
        // The merged fact lives in `value`; the drops' notes are not
        // folded (a merge consolidates claims, not commentary).
        notes_nonce: None,
        notes_ciphertext: None,
        tags: keep_item.tags.clone(),
        confidence: keep_item.confidence,
        source_session_id: None,
        // The merged wording is the LLM's, even though the claims are
        // the user's — honest provenance.
        source_kind: "llm_inferred".into(),
    })
    .await?;
    for drop_id in drop {
        mem.forget(drop_id).await?;
        report.merged += 1;
    }
    Ok(())
}

fn decrypt_secret(key: &CredentialsKey, nonce: &[u8], ciphertext: &[u8]) -> Option<String> {
    let sealed = EncryptedSecret::from_parts(nonce.to_vec(), ciphertext.to_vec());
    decrypt(key, &sealed)
        .ok()
        .map(|secret| secret.expose_secret().to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    use adjudication::StubAdjudicator;
    use std::sync::Arc;

    /// A valid 32-byte vault key for tests (never a real one).
    const TEST_KEY_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000001";

    async fn test_db() -> nagent_db::Db {
        let opts = nagent_db::DbOptions {
            backend: nagent_db::DbEngine::Sqlite,
            // Unique per test so concurrent cases do not share an
            // in-memory DB; `cache=shared` lets the pool's connections
            // see the same schema (the nagent-db test pattern).
            url: format!(
                "sqlite://file:test_consolidation_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: false,
        };
        let db = nagent_db::Db::connect(&opts).await.expect("db connects");
        db.migrate().await.expect("migrations apply");
        db
    }

    async fn seed_memory(
        db: &nagent_db::Db,
        user: Uuid,
        subject: &str,
        predicate: &str,
        plaintext: &str,
    ) -> Uuid {
        let key = CredentialsKey::from_hex(TEST_KEY_HEX).expect("test key");
        let sealed = encrypt(&key, plaintext).expect("encrypt");
        db.for_user(user)
            .memories()
            .upsert(nagent_db::NewMemoryRequest {
                subject: subject.into(),
                predicate: predicate.into(),
                value_nonce: sealed.nonce,
                value_ciphertext: sealed.ciphertext,
                notes_nonce: None,
                notes_ciphertext: None,
                tags: String::new(),
                confidence: 1.0,
                source_session_id: None,
                source_kind: "user_stated".into(),
            })
            .await
            .expect("upsert")
    }

    async fn seed_project_memory(
        db: &nagent_db::Db,
        user: Uuid,
        project_key: &str,
        kind: &str,
        plaintext: &str,
    ) -> Uuid {
        let key = CredentialsKey::from_hex(TEST_KEY_HEX).expect("test key");
        let sealed = encrypt(&key, plaintext).expect("encrypt");
        db.for_user(user)
            .project_memories()
            .store(nagent_db::NewProjectMemory {
                project_key: project_key.into(),
                kind: kind.into(),
                content_nonce: sealed.nonce,
                content_ciphertext: sealed.ciphertext,
                confidence: 1.0,
                source_session_id: None,
                expires_at: None,
            })
            .await
            .expect("project memory store")
    }

    fn test_state(db: nagent_db::Db) -> ConsolidationState {
        ConsolidationState {
            store: db,
            cfg: ConsolidationConfig::default(),
            credentials_key: Arc::new(CredentialsKey::from_hex(TEST_KEY_HEX).expect("test key")),
            llm: None,
        }
    }

    fn read_value(state: &ConsolidationState, row: &nagent_db::MemoryRow) -> String {
        decrypt_secret(
            &state.credentials_key,
            &row.value_nonce,
            &row.value_ciphertext,
        )
        .expect("memory value decrypts")
    }

    #[tokio::test]
    async fn consolidation_merges_duplicates_and_demotes_contradictions() {
        let db = test_db().await;
        let user = db
            .admin()
            .users
            .create("consol@example.com", "Consol", "local", Some(b"h"))
            .await
            .unwrap();
        // Two duplicates (same fact, different predicates) + one
        // contradiction pair + one singleton subject.
        let dup_keep = seed_memory(&db, user, "doctor", "name", "Dr. Alice Bobson").await;
        let dup_drop = seed_memory(&db, user, "doctor", "nickname", "Al").await;
        let contra_keep = seed_memory(&db, user, "home_city", "is", "Paris").await;
        let contra_drop = seed_memory(&db, user, "home_city", "was", "Lyon").await;
        seed_memory(&db, user, "pet", "name", "Rex").await;

        let stub = StubAdjudicator::new()
            .with(
                "doctor",
                Some(vec![Decision::Merge {
                    keep: dup_keep,
                    drop: vec![dup_drop],
                    value: "Dr. Alice Bobson (aka Al)".into(),
                }]),
            )
            .with(
                "home_city",
                Some(vec![Decision::Keep {
                    id: contra_keep,
                    demote: vec![contra_drop],
                }]),
            );

        let state = test_state(db.clone());
        let report = consolidate_user(&state, Some(&stub), user).await.unwrap();
        assert_eq!(report.groups, 2, "the singleton subject is not a group");
        assert_eq!(report.merged, 1);
        assert_eq!(report.demoted, 1);

        let mem = db.for_user(user).memories();
        let rows = mem.list_all(10).await.unwrap();
        // pet + merged doctor + kept city + demoted city = 4 rows; the
        // forgotten duplicate is gone.
        assert_eq!(rows.len(), 4, "only the merged duplicate was removed");
        assert!(rows.iter().all(|r| r.predicate != "nickname"));
        let doctor = rows.iter().find(|r| r.subject == "doctor").unwrap();
        assert_eq!(
            read_value(&state, doctor),
            "Dr. Alice Bobson (aka Al)",
            "the merged fact replaced the kept row's value"
        );
        let demoted = rows.iter().find(|r| r.predicate == "was").unwrap();
        assert!(
            (demoted.confidence - DEMOTE_CONFIDENCE as f32).abs() < 1e-5,
            "the contradiction loser sank to the demotion confidence"
        );
        let kept = rows.iter().find(|r| r.predicate == "is").unwrap();
        assert!(
            (kept.confidence - DECAY_FACTOR as f32).abs() < 1e-5,
            "the winner keeps its (decayed) confidence — decay ran first",
        );
    }

    #[tokio::test]
    async fn consolidation_skips_the_group_when_adjudication_fails() {
        let db = test_db().await;
        let user = db
            .admin()
            .users
            .create("fail@example.com", "Fail", "local", Some(b"h"))
            .await
            .unwrap();
        seed_memory(&db, user, "doctor", "name", "Dr. Alice").await;
        seed_memory(&db, user, "doctor", "nickname", "Al").await;
        // The adjudicator fails (None) — nothing may be applied.
        let stub = StubAdjudicator::new().with("doctor", None);
        let state = test_state(db.clone());
        let report = consolidate_user(&state, Some(&stub), user).await.unwrap();
        assert_eq!(report.groups, 1);
        assert_eq!(report.merged, 0);
        assert_eq!(report.demoted, 0);
        let rows = db.for_user(user).memories().list_all(10).await.unwrap();
        assert_eq!(rows.len(), 2, "a failed adjudication changes nothing");
    }

    #[tokio::test]
    async fn consolidation_decays_stale_memories_without_an_adjudicator() {
        let db = test_db().await;
        let user = db
            .admin()
            .users
            .create("decay@example.com", "Decay", "local", Some(b"h"))
            .await
            .unwrap();
        seed_memory(&db, user, "doctor", "name", "Dr. Alice").await;
        seed_project_memory(
            &db,
            user,
            "git:github.com/acme/widget",
            "fact",
            "learned fact",
        )
        .await;
        // No adjudicator: decay-only pass. The seeded rows were never
        // recalled (NULL `last_used_at`) → they decay. Project memories
        // decay through the same pass (plan 1797586592010 §5.5).
        let state = test_state(db.clone());
        let report = consolidate_user(&state, None, user).await.unwrap();
        assert_eq!(report.decayed, 1);
        assert_eq!(report.project_decayed, 1);
        assert_eq!(report.groups, 0);
        let rows = db.for_user(user).memories().list_all(10).await.unwrap();
        let row = &rows[0];
        assert!(
            row.confidence < 1.0 && row.confidence >= DECAY_FLOOR as f32,
            "the stale memory decayed by the factor, got {}",
            row.confidence
        );
        let project_rows = db
            .for_user(user)
            .project_memories()
            .list_meta(None, None, 10, 0)
            .await
            .unwrap();
        assert!(
            project_rows[0].confidence < 1.0 && project_rows[0].confidence >= DECAY_FLOOR as f32,
            "the stale project memory decayed by the factor, got {}",
            project_rows[0].confidence
        );
    }

    #[tokio::test]
    async fn build_consolidation_state_honors_the_switches() {
        let db = test_db().await;
        let key = Arc::new(CredentialsKey::from_hex(TEST_KEY_HEX).unwrap());
        let cfg = ConsolidationConfig {
            enabled: true,
            ..Default::default()
        };
        let llm_cfg = crate::config::LlmConfig::default();
        let llm_cfg_kill = crate::config::LlmConfig {
            allow_user_memory: false,
            ..Default::default()
        };
        assert!(
            build_consolidation_state(&cfg, &llm_cfg, &db, None, None).is_none(),
            "no credentials key → no job"
        );
        assert!(
            build_consolidation_state(&cfg, &llm_cfg_kill, &db, Some(key.clone()), None).is_none(),
            "the memory kill switch → no job"
        );
        assert!(
            build_consolidation_state(
                &ConsolidationConfig::default(),
                &llm_cfg,
                &db,
                Some(key.clone()),
                None
            )
            .is_none(),
            "enabled = false → no job"
        );
        assert!(build_consolidation_state(&cfg, &llm_cfg, &db, Some(key), None).is_some());
    }
}

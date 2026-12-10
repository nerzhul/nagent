//! `UserDbSkillSource` — server-side adapter that turns a
//! `nagent_db::Db` into a `nagent_agents::agents::SkillSource`
//! (plan 1796053196518 phase 2).
//!
//! Skills are plaintext user-authored markdown (not a credential,
//! AGENTS.md §6), so no encryption key is needed — unlike
//! `UserDbMemorySource`. Every row operation is scoped with
//! `store.for_user(user_id)`, so a cross-user access is impossible
//! by construction. The `save` path writes one `skill_save_ok`
//! audit row carrying the skill NAME only — never the body.

use nagent_agents::AgentError;
use nagent_agents::agents::{SaveSkillOutcome, Skill, SkillMeta, SkillSource, SkillWrite};
use nagent_db::{Db, NewAuthEvent, NewSkill};
use uuid::Uuid;

/// Adapter over [`nagent_db::skills::Skills`]. Constructed once per
/// process (in `app::build_app`) and installed on
/// `LlmState.skill_source` (proxy block injection) and into every
/// chat-session `UserContext` (tool loop).
#[derive(Clone)]
pub struct UserDbSkillSource {
    db: Db,
}

impl std::fmt::Debug for UserDbSkillSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserDbSkillSource")
            .field("db", &"<nagent_db::Db>")
            .finish()
    }
}

impl UserDbSkillSource {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// One `skill_save_ok` audit row per model-initiated write. The
    /// row carries the skill name in `target_service` — never the
    /// body (AGENTS.md §6 posture for user-authored content).
    fn audit_save(&self, user_id: Uuid, name: &str) {
        let mut ev = NewAuthEvent::auth(Some(user_id), "skill_save_ok", "skills");
        ev.target_service = Some(name.to_string());
        self.db.admin().events.record(ev);
    }
}

fn map_err(e: nagent_db::Error) -> AgentError {
    match e {
        nagent_db::Error::BadRequest(msg) => AgentError::InvalidArguments(msg),
        other => AgentError::AgentFailed(format!("skills store error: {other}")),
    }
}

#[async_trait::async_trait]
impl SkillSource for UserDbSkillSource {
    async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<SkillMeta>, AgentError> {
        let rows = self
            .db
            .for_user(user_id)
            .skills()
            .list_enabled()
            .await
            .map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| SkillMeta {
                name: r.name,
                description: r.description,
            })
            .collect())
    }

    async fn load(&self, user_id: Uuid, name: &str) -> Result<Option<Skill>, AgentError> {
        let row = self
            .db
            .for_user(user_id)
            .skills()
            .get(name)
            .await
            .map_err(map_err)?;
        Ok(row.map(|r| Skill {
            name: r.name,
            description: r.description,
            body: r.body,
        }))
    }

    async fn save(&self, user_id: Uuid, skill: SkillWrite) -> Result<SaveSkillOutcome, AgentError> {
        let scoped = self.db.for_user(user_id).skills();
        let existing = scoped.get(&skill.name).await.map_err(map_err)?;
        if existing.is_some() && !skill.overwrite {
            return Ok(SaveSkillOutcome::Conflict);
        }
        // Keep the stored position on overwrite; append at the end on
        // create.
        let position = match &existing {
            Some(row) => row.position,
            None => scoped.count().await.map_err(map_err)?,
        };
        let req = NewSkill {
            name: skill.name.clone(),
            description: skill.description,
            body: skill.body,
            enabled: skill.enabled,
            position,
        };
        if existing.is_some() {
            scoped
                .update(&skill.name, req)
                .await
                .map_err(map_err)?
                .ok_or_else(|| {
                    AgentError::AgentFailed("skills: row vanished during update".into())
                })?;
            self.audit_save(user_id, &skill.name);
            Ok(SaveSkillOutcome::Replaced)
        } else {
            match scoped.create(req).await {
                Ok(_) => {
                    self.audit_save(user_id, &skill.name);
                    Ok(SaveSkillOutcome::Created)
                }
                // Lost a race with a concurrent create — same outcome
                // as the pre-check above.
                Err(nagent_db::Error::Conflict(_)) => Ok(SaveSkillOutcome::Conflict),
                Err(other) => Err(map_err(other)),
            }
        }
    }
}

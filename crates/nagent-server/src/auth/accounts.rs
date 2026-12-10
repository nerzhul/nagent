//! Single choke point for local account creation (plan
//! 1797854580000): every path that inserts a `users` row — HTTP
//! registration (`password.rs`), first-admin bootstrap (`boot.rs`),
//! the `auth create-admin` CLI (`cli/auth.rs`) — goes through
//! [`create_local_account`] so the `auth_events` row and the
//! `default` sandbox provisioning can never drift apart again.

use uuid::Uuid;

/// Outcome of [`create_local_account`]. Account creation itself is
/// the `user_id`; a sandbox failure is reported separately because
/// it must never fail the creation (the CLI prints it, the server
/// logs it — CLI subcommands run before `init_tracing`, so the
/// `tracing::warn!` alone would be invisible there).
#[derive(Debug)]
pub struct CreatedAccount {
    pub user_id: Uuid,
    pub sandbox_warning: Option<String>,
}

/// Insert the user row, record the `auth_events` row, and provision
/// the `default` sandbox when the sandboxes feature is on. The
/// sandbox step is idempotent and non-fatal.
pub async fn create_local_account(
    store: &nagent_db::Db,
    sandboxes: Option<&crate::sandboxes::SandboxesState>,
    email: &str,
    display_name: &str,
    password_hash: &[u8],
    event_kind: &'static str,
) -> Result<CreatedAccount, nagent_db::Error> {
    let user_id = store
        .admin()
        .users
        .create(email, display_name, "local", Some(password_hash))
        .await?;
    store.admin().events.record(nagent_db::NewAuthEvent::auth(
        Some(user_id),
        event_kind,
        "local",
    ));
    let mut sandbox_warning = None;
    if let Some(sb) = sandboxes
        && let Err(e) = crate::sandboxes::provision_default_sandbox(sb, store, user_id).await
    {
        tracing::warn!(
            event = "sandbox.provision_default",
            outcome = "fail",
            user_id = %user_id,
            error = %e,
            "default sandbox provisioning failed (account creation continues)"
        );
        sandbox_warning = Some(e.to_string());
    }
    Ok(CreatedAccount {
        user_id,
        sandbox_warning,
    })
}

# Plan — P2-7: L3 mail/calendar triage as drafts only

> Status: proposed 2026-12-18 against HEAD `53aad37`. Backlog item
> **P2-7** (consolidated plan §3.5 L3, §5 table). Effort: M.
>
> Goal: proactive mail/calendar triage **without autonomous side
> effects**. Two new LLM tools: `email_draft_reply` saves a reply as
> an IMAP draft (never sends); `caldav_suggest_slots` proposes
> available time slots from existing events (never writes). The
> existing `email_send` always-ask pin and all caldav write gates
> stay unchanged.

## 1. Scope

In scope:

- **`email_draft_reply`** — new agent in the `email-agent` family.
  Composes a reply (To/Subject/Body/In-Reply-To/References) and
  saves it to the user's Drafts folder via IMAP `APPEND`. Returns
  the draft UID. Does **not** send. Gated by the inline approval
  card (same as other email reads/writes, but **not** pinned
  always-ask like `email_send` — a draft is reversible, a send is
  not).
- **`caldav_suggest_slots`** — new agent in the `caldav-agent`
  family. Takes a time range + duration + optional constraints,
  lists existing events via the existing `REPORT calendar-query`,
  computes free gaps client-side, returns the top N candidate
  slots. **Read-only** — does not create, update, or delete
  anything. Gated by the inline approval card (calendar contents
  are sensitive).

Out of scope:

- Actually sending the draft (that stays `email_send`, always-ask).
- Writing a suggested slot to the calendar (that stays
  `caldav_create_event`, confirm-on-write).
- IMAP connection pooling (per-call model unchanged).
- CalDAV `free-busy` REPORT (RFC 6638) — v1 computes gaps
  client-side from `list_events` data; a server-side free/busy
  query is a v2 optimization.
- UI changes — both tools are LLM-callable only; the chat UI
  renders their results like any other tool result.
- New config knobs — both agents reuse the existing
  `EmailAgentConfig` / `CalDavAgentConfig`.

## 2. Verified current state (2026-12-18)

| Area | What exists | Gap |
| --- | --- | --- |
| Email agents | `email_list_inbox`, `email_get_message`, `email_search`, `email_send`, `email_mark_read` in `crates/nagent-agents/src/agents/email/` | No draft-saving tool; no IMAP `APPEND` in the wire client |
| Email wire client | `client_imap.rs` — `ImapClient` with `with_session` closure pattern; `EmailImap` trait with `list_mailboxes`, `list_inbox`, `get_message`, `search`, `set_flags` | No `append_draft` method on the trait or the client |
| Email config | `EmailAgentConfig` with `imap_allowlist`, `smtp_allowlist`, `recipient_allowlist`, `max_body_bytes`, `timeout_ms` | Sufficient — no new knob needed |
| CalDAV agents | `caldav_list_events`, `caldav_get_event`, `caldav_create_event`, `caldav_update_event`, `caldav_delete_event` in `crates/nagent-agents/src/agents/caldav/` | No slot-suggestion tool |
| CalDAV wire client | `CalDavClient` with `report` (calendar-query), `get`, `put`, `update`, `delete` | Sufficient — `caldav_suggest_slots` reuses `report` |
| CalDAV config | `CalDavAgentConfig` with `allowlist`, `max_events`, `max_body_bytes`, `timeout_ms` | Sufficient — no new knob needed |
| Descriptor table | `AGENT_DESCRIPTORS` in `crates/nagent-agents/src/agents.rs` (~line 2063-2171) | Two new entries needed |
| Descriptor tests | `descriptor_table_tests.rs` locks the caldav tool set at 5 | Must be updated to 6 |
| Docs | `docs/integrations/email.md`, `docs/integrations/caldav.md` | Both need a new row in their wire-surface tables |

## 3. Product contract

### 3.1 `email_draft_reply`

**Purpose**: the LLM composes a reply to an existing message and
saves it as a draft in the user's Drafts folder. The user reviews
and sends it manually from their mail client. The agent never
sends.

**Arguments**:

| Arg | Type | Required | Description |
| --- | --- | --- | --- |
| `to` | string | yes | Recipient address (RFC 5322). Usually the original sender. |
| `subject` | string | yes | Subject line. Usually `Re: <original subject>`. |
| `body` | string | yes | Plain-text body. |
| `in_reply_to` | string | no | `Message-ID` of the message being replied to. |
| `references` | string | no | `References:` header value for threading. |
| `cc` | string | no | Comma-separated CC recipients. |
| `drafts_folder` | string | no | IMAP folder to save the draft in. Default `Drafts`. |

**Behavior**:

1. Parse and validate args (same pattern as `email_send::parse_args`).
2. Build `ImapConnectConfig` from the per-user vault (reuse
   `build_imap_config` from `list_inbox.rs`).
3. Check the IMAP allowlist (same as all IMAP-side agents).
4. Build the RFC 5322 message via the existing `build_message`
   helper in `client_smtp.rs` (reuse — it already produces a
   full RFC 5322 message with `In-Reply-To`/`References`).
5. Call `EmailImap::append_draft` (new trait method) which does
   IMAP `APPEND <folder> (\Seen) {<bytes>}` with the raw message.
6. Return `{ ok: true, data: { uid, folder, to, subject } }`.

**Confirmation**: `NeedsConfirmation` (inline approval card, same
as `email_mark_read`). `allow_session_override() = true` and
`allow_permanent_override() = true` — a draft is reversible (the
user can delete it), unlike a send. This is the key difference
from `email_send`.

**Recipient allowlist**: the `recipient_allowlist` check from
`email_send` **does not apply** — a draft is not an outbound
message. The draft sits in the user's own mailbox until they
explicitly send it. (If the operator wants to restrict draft
recipients, that is a separate decision.)

**Untrusted output**: `false` — the agent echoes back only the
uid/folder/to/subject it was given, no remote content.

### 3.2 `caldav_suggest_slots`

**Purpose**: given a time range and a desired duration, propose
available time slots by computing gaps between existing events.
Read-only — does not write anything.

**Arguments**:

| Arg | Type | Required | Description |
| --- | --- | --- | --- |
| `start` | string (RFC 3339) | yes | Start of the search range. |
| `end` | string (RFC 3339) | yes | End of the search range. |
| `duration_minutes` | integer | yes | Desired slot length (1–480). |
| `max_suggestions` | integer | no | Max slots to return (default 5, cap 20). |
| `calendar_url` | string | no | Override (same host check as `caldav_list_events`). |
| `earliest_hour_utc` | integer | no | Earliest hour of day for slots (0–23, default 9). |
| `latest_hour_utc` | integer | no | Latest hour of day for slots (0–23, default 18). |

**Behavior**:

1. Parse and validate args.
2. Build `CalDavClient` from the per-user vault (same pattern as
   `caldav_list_events::build_client`).
3. Call `REPORT calendar-query` for `[start, end)` (reuse
   `build_calendar_query_body` + `extract_events_from_multistatus`).
4. Sort events by `dt_start`.
5. Walk the sorted events, computing gaps between `end` of one
   event and `start` of the next. Also consider the gap before
   the first event (from `start`) and after the last event (to
   `end`).
6. Filter gaps: must be >= `duration_minutes`, must fall within
   `[earliest_hour_utc, latest_hour_utc]` UTC window.
7. From each qualifying gap, emit candidate slots at
   `duration_minutes` increments (or just the gap start if the gap
   is exactly the duration).
8. Return top `max_suggestions` slots as
   `{ ok: true, data: { slots: [{ start, end }], count } }`.

**Confirmation**: `NeedsConfirmation` (inline approval card —
calendar contents are sensitive, same as `caldav_list_events`).
`allow_session_override() = true`.

**Untrusted output**: `true` — event summaries/times come from a
remote CalDAV server.

## 4. Implementation steps

### Phase 1 — `email_draft_reply` (S–M)

#### Step 1.1: Add `append_draft` to the `EmailImap` trait

File: `crates/nagent-agents/src/agents/email/mod.rs`

Add to the `EmailImap` trait (after `set_flags`):

```rust
/// Append a raw RFC 5322 message to a folder (IMAP `APPEND`).
/// Used by `email_draft_reply` to save a draft without sending.
/// Returns the new message's UID when the server supports
/// `UIDPLUS` (RFC 4315); `None` otherwise.
async fn append_draft(
    &self,
    user_id: Uuid,
    config: &ImapConnectConfig,
    folder: &str,
    raw_message: &[u8],
) -> Result<Option<u32>, AgentError>;
```

#### Step 1.2: Implement `append_draft` in `EmailImapImpl`

File: `crates/nagent-agents/src/agents/email/mod.rs` (in the
`impl EmailImap for EmailImapImpl` block)

Use the `imap` crate's `Session::append` method. The `imap` crate
exposes `session.append(folder, content)` where `content` is
`&[u8]`. Wrap in `with_session` like the other methods. Handle
the `UIDPLUS` response for the returned UID (the `imap` crate
parses it via `append`'s return type — check the crate docs for
the exact API; if `UIDPLUS` is not parsed, return `None`).

```rust
async fn append_draft(
    &self,
    _user_id: Uuid,
    config: &ImapConnectConfig,
    folder: &str,
    raw_message: &[u8],
) -> Result<Option<u32>, AgentError> {
    let client = ImapClient::new(self.cfg.timeout_ms);
    let host = config.host.clone();
    let port = config.port;
    let tls_mode = config.tls_mode;
    let username = config.username.clone();
    let password = config.password.clone();
    let folder_owned = folder.to_string();
    let msg = raw_message.to_vec();
    client
        .with_session(
            &host,
            port,
            tls_mode,
            &username,
            &password,
            move |session| {
                // The imap crate's Session::append takes a
                // `&[u8]` and returns the server's response.
                // UIDPLUS (RFC 4315) gives the new UID when
                // the server supports it.
                session
                    .append(&folder_owned, &msg)
                    .map_err(|e| {
                        AgentError::AgentFailed(format!("IMAP APPEND {folder_owned}: {e}"))
                    })?;
                // v1: return None for the UID — UIDPLUS
                // parsing is a v2 refinement. The draft is
                // saved; the user finds it in their mail
                // client.
                Ok(None)
            },
        )
        .await
}
```

#### Step 1.3: Create the `email_draft_reply` agent

File: `crates/nagent-agents/src/agents/email/draft_reply.rs` (new)

Pattern: copy `send.rs` structure but:
- Use `EmailImap` (not `EmailSmtp`) — drafts go through IMAP
  `APPEND`, not SMTP.
- Use `build_imap_config` (from `list_inbox.rs`) not
  `build_smtp_config`.
- Check `imap_allowlist` not `smtp_allowlist`.
- `requires_confirmation` returns `NeedsConfirmation` (not the
  always-ask pin of `email_send`).
- `allow_session_override() = true` (default, do not override).
- `allow_permanent_override() = true` (default, do not override).
- `untrusted_output() = false` via `untrusted: false` on the
  descriptor.
- Build the RFC 5322 message using `client_smtp::build_message`
  (reuse — it already handles `In-Reply-To`/`References`).
- Call `imap.append_draft(...)` instead of `smtp.send(...)`.

Descriptor registration:

```rust
crate::agents::agent_descriptor!(DraftReplyAgent, "email_draft_reply", "email-agent", untrusted: false, |cfgs, _pool| {
    Ok(Box::new(DraftReplyAgent::new(
        std::sync::Arc::new(cfgs.email.clone()),
        None,
        cfgs.email.imap_allowlist.clone(),
    )))
});
```

Key difference from `send.rs`: the `OutgoingMessage` struct is
reuseable as-is (it has `from`, `to`, `cc`, `bcc`, `subject`,
`body`, `in_reply_to`, `references`). The `from` field comes from
the `email_smtp` vault `from_address` (same as `email_send` — the
user's own address). Build the raw message with
`client_smtp::build_message` and pass the bytes to
`append_draft`.

#### Step 1.4: Register in the descriptor table

File: `crates/nagent-agents/src/agents.rs`

Add after the `email::mark_read::MarkReadAgent::DESCRIPTOR` line
(~line 2171):

```rust
#[cfg(feature = "email-agent")]
email::draft_reply::DraftReplyAgent::DESCRIPTOR,
```

Also add `pub mod draft_reply;` to the `mod.rs` file in the
`email/` directory.

#### Step 1.5: Update `descriptor_table_tests.rs`

File: `crates/nagent-agents/src/agents/descriptor_table_tests.rs`

If there is an email-family test similar to the caldav one,
update the expected count from 5 to 6 and add
`"email_draft_reply"` to the expected set. If no such test
exists, add one mirroring the caldav test pattern.

#### Step 1.6: Unit tests

File: `crates/nagent-agents/src/agents/email/draft_reply.rs`
(add `#[cfg(test)] mod tests`)

Mirror the test patterns from `send.rs`:
- `parse_args_requires_to_subject_body`
- `parse_args_rejects_address_without_at`
- `requires_confirmation_is_not_pinned` — assert
  `allow_session_override()` is `true` (unlike `email_send`)
- `name_and_schema_are_stable`

#### Step 1.7: Doc sync

File: `docs/integrations/email.md`

- Add `email_draft_reply` row to the wire-surface table.
- Update the tool count from "five" to "six".
- Add a paragraph explaining the draft-vs-send distinction:
  drafts are reversible (saved in the user's Drafts folder,
  user sends manually), sends are not. This is why
  `email_draft_reply` allows session override while `email_send`
  does not.

File: `docs/architecture.md`

- Update the email agent family count if mentioned.

### Phase 2 — `caldav_suggest_slots` (S–M)

#### Step 2.1: Create the `caldav_suggest_slots` agent

File: `crates/nagent-agents/src/agents/caldav/suggest_slots.rs` (new)

Pattern: copy `list_events.rs` structure. The agent:
- Reuses `build_egress` and `CalDavClient` from `caldav/mod.rs`.
- Reuses `build_calendar_query_body` and
  `extract_events_from_multistatus` for fetching events.
- Adds a pure function `compute_free_slots(events, range_start,
  range_end, duration_minutes, earliest_hour, latest_hour) ->
  Vec<(DateTime<Utc>, DateTime<Utc>)>` that contains all the gap
  logic — this is the unit-testable core.
- `requires_confirmation` returns `NeedsConfirmation` (same
  rationale as `caldav_list_events` — calendar data is
  sensitive).
- `untrusted_output() = true` (default — event data is remote).

Descriptor registration:

```rust
crate::agents::agent_descriptor!(
    SuggestSlotsAgent,
    "caldav_suggest_slots",
    "caldav-agent",
    |cfgs, _pool| { Ok(Box::new(SuggestSlotsAgent::new(cfgs.caldav.clone(),))) }
);
```

The `compute_free_slots` function signature:

```rust
fn compute_free_slots(
    events: &[Event],
    range_start: DateTime<Utc>,
    range_end: DateTime<Utc>,
    duration_minutes: i64,
    earliest_hour_utc: u32,
    latest_hour_utc: u32,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)>
```

Algorithm:
1. Sort events by `dt_start`.
2. Clip each event to `[range_start, range_end]` (events outside
   the range are dropped; events overlapping the boundary are
   clipped).
3. Walk the sorted clipped events. Maintain `cursor =
   range_start`. For each event: the gap is `[cursor,
   event.dt_start)`. If gap >= duration, emit slots. Then
   `cursor = max(cursor, event.dt_end)`.
4. After the loop, the final gap is `[cursor, range_end)`.
5. Filter each candidate slot: `slot.start.hour() >=
   earliest_hour_utc` and `slot.end.hour() <= latest_hour_utc`.
6. Return up to `max_suggestions` slots.

#### Step 2.2: Register in the descriptor table

File: `crates/nagent-agents/src/agents.rs`

Add after the `caldav::delete_event::DeleteEventAgent::DESCRIPTOR`
line (~line 2071):

```rust
#[cfg(feature = "caldav-agent")]
caldav::suggest_slots::SuggestSlotsAgent::DESCRIPTOR,
```

Also add `pub mod suggest_slots;` to `caldav/mod.rs`.

#### Step 2.3: Update `descriptor_table_tests.rs`

File: `crates/nagent-agents/src/agents/descriptor_table_tests.rs`

Update the caldav test:
- Function name: `caldav_descriptor_table_registers_five_tools_but_not_list_calendars`
  → `caldav_descriptor_table_registers_six_tools_but_not_list_calendars`
- Add `"caldav_suggest_slots"` to the expected set.
- Update the count assertion from 5 to 6.

#### Step 2.4: Unit tests

File: `crates/nagent-agents/src/agents/caldav/suggest_slots.rs`
(add `#[cfg(test)] mod tests`)

Critical tests for `compute_free_slots`:
- `empty_calendar_returns_full_range_as_slots`
- `single_event_splits_range_into_two_gaps`
- `back_to_back_events_produce_no_gap`
- `event_outside_range_is_ignored`
- `event_overlapping_range_start_is_clipped`
- `duration_longer_than_any_gap_returns_empty`
- `earliest_latest_hour_filter_excludes_evening_slots`
- `max_suggestions_caps_output`
- `requires_confirmation_is_strict_even_in_same_turn` (mirror
  from `list_events.rs`)
- `name_and_schema_are_stable`
- `parse_args_rejects_bad_range`
- `parse_args_rejects_duration_out_of_bounds`

#### Step 2.5: Doc sync

File: `docs/integrations/caldav.md`

- Add `caldav_suggest_slots` row to the wire-surface table.
- Update the tool count from "five" to "six".
- Add a paragraph explaining the read-only slot-computation
  model: the agent lists events and computes gaps client-side; it
  never writes. To actually create an event at a suggested slot,
  the user confirms via `caldav_create_event`.

File: `docs/architecture.md`

- Update the caldav agent family count if mentioned.

### Phase 3 — Integration tests + final gates (S)

#### Step 3.1: E2E test considerations

The existing `caldav_e2e.rs` tests probe-endpoint behavior, not
agent invocations. Agent-level e2e tests for email/caldav
require mocking the `EmailImap` / CalDAV HTTP layer, which the
current test infrastructure does not support for these families
(the wire clients hit real TCP/HTTP). The unit tests in Phase 1
and 2 are the primary coverage. If a mock-based e2e is desired,
it is a separate work item.

#### Step 3.2: Final gates

```text
cargo fmt --all -- --check
cargo build --workspace --all-targets
cargo build --workspace --all-targets --features all-agents
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --features all-agents -- -D warnings
cargo test --workspace
cargo audit
```

All builds must have zero warnings.

## 5. Security and architecture invariants

- **No credential in any error path, log, or audit row**
  (AGENTS.md §6). The IMAP `APPEND` command carries the full
  message body — if the wire client's error includes the command
  string, redact it. The `imap` crate does not echo command
  strings in errors (same as `LOGIN`), so this is satisfied by
  construction, but verify during implementation.
- **`email_send` stays pinned always-ask.** `email_draft_reply`
  does not change `email_send`'s `allow_session_override() =
  false` / `allow_permanent_override() = false` pins. A draft is
  not a send.
- **No autonomous sends.** `email_draft_reply` writes to the
  user's own Drafts folder via IMAP `APPEND`. It never contacts
  the SMTP server. The draft sits in the user's mailbox until
  the user explicitly sends it from their mail client.
- **No autonomous calendar writes.** `caldav_suggest_slots` is
  read-only (REPORT calendar-query). It never calls PUT/DELETE.
- **Per-user scoping.** Both agents read credentials from
  `ctx.secret(...)` keyed on `ctx.user_id()`. No shared state.
- **Allowlist enforcement.** `email_draft_reply` checks
  `imap_allowlist` (not `smtp_allowlist` — it uses IMAP, not
  SMTP). `caldav_suggest_slots` uses the same egress allowlist
  as all caldav agents.
- **Untrusted-output fencing.** `caldav_suggest_slots` returns
  `untrusted_output() = true` (event data is remote).
  `email_draft_reply` returns `untrusted_output() = false` (it
  echoes only its own inputs).
- **Fail-closed on missing config.** Both agents return a clear
  "credentials not configured" error when the vault is empty,
  same as the existing agents.
- **Zero comments in JS/CSS/HTML** (AGENTS.md §4) — no frontend
  changes in this plan, but if any are added, the rule applies.
- **English-only** content (AGENTS.md §1).
- **Docs synced in the same commit** (AGENTS.md §5) —
  `docs/integrations/email.md`, `docs/integrations/caldav.md`,
  `docs/architecture.md`.

## 6. Files changed summary

| File | Change |
| --- | --- |
| `crates/nagent-agents/src/agents/email/mod.rs` | Add `append_draft` to `EmailImap` trait + `EmailImapImpl`; add `pub mod draft_reply;` |
| `crates/nagent-agents/src/agents/email/draft_reply.rs` | **NEW** — `DraftReplyAgent` |
| `crates/nagent-agents/src/agents/caldav/mod.rs` | Add `pub mod suggest_slots;` |
| `crates/nagent-agents/src/agents/caldav/suggest_slots.rs` | **NEW** — `SuggestSlotsAgent` + `compute_free_slots` |
| `crates/nagent-agents/src/agents.rs` | Add 2 entries to `AGENT_DESCRIPTORS` |
| `crates/nagent-agents/src/agents/descriptor_table_tests.rs` | Update caldav count 5→6; add/update email count 5→6 |
| `docs/integrations/email.md` | Add `email_draft_reply` row + draft-vs-send paragraph |
| `docs/integrations/caldav.md` | Add `caldav_suggest_slots` row + read-only paragraph |
| `docs/architecture.md` | Update agent counts if mentioned |

No DB migration. No config knob. No frontend change. No new
cargo feature (both agents ride the existing `email-agent` /
`caldav-agent` features).

## 7. Definition of done

- `email_draft_reply` saves a draft to the user's Drafts folder
  via IMAP `APPEND`; the user can see it in their mail client.
  It never sends.
- `caldav_suggest_slots` returns available time slots computed
  from existing events. It never writes to the calendar.
- `email_send` remains pinned always-ask with no session or
  permanent override.
- All existing email/caldav tools are unchanged in behavior.
- Unit tests cover arg parsing, confirmation posture, and the
  slot-computation algorithm.
- Descriptor table tests pass with the updated counts.
- Docs match the shipped behavior.
- All gates pass: `cargo fmt`, `cargo build --all-targets` (zero
  warnings), `cargo clippy` (zero lints), `cargo test`,
  `cargo audit`.

## 8. Open decisions (operator)

1. **Drafts folder name**: default `Drafts` is hardcoded. Some
   servers use `INBOX.Drafts` or a localized name. Options:
   (a) hardcode `Drafts` and let the LLM pass `drafts_folder`
   when needed (current plan), (b) add a per-user vault field
   for the drafts folder name, (c) auto-discover via
   `LIST (SPECIAL-USE)` at probe time. Recommendation: (a) for
   v1 — the LLM can pass the folder explicitly.
2. **UIDPLUS return**: v1 returns `None` for the draft UID (the
   `imap` crate may not parse the UIDPLUS response). If the UID
   is needed for a follow-up `email_get_message` call on the
   draft, a v2 can add UIDPLUS parsing. Recommendation: defer.
3. **`recipient_allowlist` on drafts**: should drafts also be
   restricted by the operator's `recipient_allowlist`? Current
   plan: no (a draft is not an outbound message). If the
   operator wants this, it is a one-line addition reusing
   `reject_disallowed_recipients` from `send.rs`.

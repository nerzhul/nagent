# CalDAV integration

The CalDAV plugin (plan 1790963194218 + the B2 follow-up) lets
each user connect their personal calendar (Nextcloud, Radicale,
Fastmail, iCloud, …) to the chat agent. The agent can list
events, fetch a single event, create a new one, **and** update
or delete an existing one (the write tools landed in v1.1 —
see "Write tools (v1.1)" below), plus propose free time slots
from existing events (`caldav_suggest_slots`, plan P2-7).

## Wire surface

| Tool | Kind | Confirmation | Args |
| --- | --- | --- | --- |
| `caldav_list_events` | read | confirm (inline card) | `start`, `end`, `calendar_url?`, `max_events?` |
| `caldav_get_event` | read | confirm (inline card) | `uid` |
| `caldav_create_event` | write | confirm (inline card) | `summary`, `start`, `end?`, `description?`, `location?` |
| `caldav_update_event` | write | confirm (inline card) | `uid`, `summary?`, `start?`, `end?`, `description?`, `location?` |
| `caldav_delete_event` | write | confirm (inline card) | `uid` |
| `caldav_suggest_slots` | read | confirm (inline card) | `start`, `end`, `duration_minutes`, `max_suggestions?` (default 5, cap 20), `calendar_url?`, `earliest_hour_utc?` (default 9), `latest_hour_utc?` (default 18) |

The agent reads per-user credentials from the existing
AES-GCM vault (service id `caldav`, fields `url`,
`username`, `password`).

Every CalDAV tool triggers the inline approval card. Calendar
contents are sensitive (event titles, locations, descriptions),
so even reads hit a third-party service with the user's
credentials — the same per-call gate that protects writes also
protects reads. The chat UI surfaces the card with three buttons
(Autoriser / Toujours pour cette session / Refuser); the user's
choice is dispatched through the chat-completion endpoint as a
sentinel-prefixed user message and the server-side
[`parse_decision_prefix`](../../crates/nagent-server/src/llm/permission.rs)
in `llm::permission` drives the matching action. The "Toujours
pour cette session" button persists a session-wide override on
the `PermissionStore`, so subsequent calls of the same tool in
the same chat session skip the card entirely. The "Toujours
autoriser" button additionally persists a per-user row in the
`tool_permissions` table, so the card is skipped in every future
chat and across server restarts; it can be revoked in
Settings → Tools (plan 1796470390095). See
`docs/architecture.md` §3.4.1 for the full wire-level contract.

**Why reads require confirmation.** An earlier revision left the
two read tools at `ConfirmationDecision::Allow`, so the LLM could
respond to a "list my events" prompt without any per-call gate.
That gap made the model invent a permission flow in plain text
("do you want me to list your events?") and then go ahead and
call the tool anyway — the user saw a fabricated ask with no
system backing it. Gating the reads at the agent level makes the
LLM's text-level permission ask map to a real system gate, so the
LLM can never fabricate a flow that doesn't exist.

## Read-only slot computation

`caldav_suggest_slots` proposes free time slots without
writing anything: it issues the same `REPORT calendar-query`
as `caldav_list_events` for the requested range, then computes
the gaps between the returned events client-side (events are
clipped to the range, sorted by start, and the gaps between
them are walked; candidate slots are emitted at
`duration_minutes` increments and filtered to the
`earliest_hour_utc` / `latest_hour_utc` work-hours window).
It never calls PUT / DELETE — a suggested slot is only a
proposal. To actually book one, the user confirms via
`caldav_create_event` (confirm-on-write). Events without an
end time (no `DTEND` / `DURATION`) are treated as
instantaneous and block no time. A server-side
CalDAV free/busy query (RFC 6638 `free-busy` REPORT) is a v2
optimization; v1 computes gaps from `list_events` data.

`caldav_list_calendars` is **not** an LLM tool — it is a
setup-only HTTP endpoint
(`POST /api/integrations/caldav/probe-calendars`) that the
integrations UI uses to discover the user's calendar
collection. The chat tool loop returns `"unknown tool"` if
the LLM tries to call it.

## Setup walkthrough

1. Operator: enable the feature at build time
   (`--features nagent-server/caldav-agent`).
2. Operator: set `CALDAV_ALLOWLIST` in the environment (or
   `[agents.caldav].allowlist` in the TOML file). The
   default is empty — every probe call and every chat
   agent call is refused until the operator sets at least
   one host.
3. User: open the Integrations page, click "Add CalDAV",
   paste the principal URL (e.g.
   `https://cloud.example.com/remote.php/dav/calendars/alice/`),
   the username, and the app password. Click "Discover".
   The UI POSTs to the probe endpoint and renders the
   discovered calendars as a dropdown.
4. User: pick a calendar. Click "Save". The chosen
   calendar's `href` is stored as the `url` field in the
   per-user vault.
5. From this point on, every `caldav_*` agent reads
   `ctx.secret("caldav", "url")` and uses it directly as
   the calendar collection URL.

## Configuration knobs

| Knob | Default | Description |
| --- | --- | --- |
| `timeout_ms` | 15 000 | Per-request connect+read timeout. |
| `allowlist` | `[]` | Hostname allow-list (suffix match, `*.foo` glob). Fail-closed when empty. |
| `max_events` | 250 | Cap on `caldav_list_events` payload. |
| `max_body_bytes` | 2 MiB | Cap on `.ics` body size for `get_event` / `create_event` / `update_event`. |

The chat agents and the probe endpoint share the same
allowlist — a misconfigured vault row cannot escape the
operator's host boundary silently because the `CalDavClient`
re-validates the saved `url` on every call.

## Provider notes

- **Nextcloud** — works out of the box. Generate an
  app password (`Settings → Security → App passwords`) and
  use your Nextcloud username. The principal URL is
  `https://cloud.example.com/remote.php/dav/`.
- **Radicale** — works out of the box. Use the per-user
  calendar URL Radicale gives you (typically
  `https://radicale.example.com/alice/`).
- **Fastmail** — works out of the box with the per-calendar
  CalDAV URL Fastmail exposes in the settings page. The
  username is the email address, the password is an
  app-specific token.
- **iCloud** — works but Apple only ships CalDAV with basic
  auth, so generate an app-specific password at
  <https://appleid.apple.com>. The principal URL is
  `https://caldav.icloud.com/`.

## Write tools (v1.1)

`caldav_update_event` and `caldav_delete_event` ship behind the
same `caldav-agent` cargo feature and the same confirm-on-write
policy as `caldav_create_event` (every call surfaces the inline
approval card; only the "Toujours pour cette session" /
"Toujours autoriser" overrides skip it — the latter persisted,
revocable in Settings → Tools):

- `CalDavClient::update()` PUTs the re-rendered iCalendar body
  over the event's **existing** href with `If-Match: *`, so the
  server refuses to create a resource that does not exist
  (update semantics, never upsert). The event's `UID` is
  preserved — CalDAV clients keep tracking the same event —
  and `DTSTAMP` is refreshed so the etag bumps.
- `caldav_update_event` is a true patch: fields the LLM omits
  (`summary` / `start` / `end` / `description` / `location`)
  keep their current value, read from the existing `.ics`.
- `CalDavClient::delete()` issues the `DELETE` verb on the
  event href. A unit tripwire in `caldav/mod.rs` asserts the
  `DELETE` verb is emitted in exactly one place.
- Both agents resolve the event href from its `UID` through
  the shared `resolve_event_href` helper (broad REPORT query,
  then the `<uid>.ics` href-convention fallback).

`caldav_list_calendars` is **not** an LLM tool — it stays a
setup-only HTTP endpoint (`POST /api/integrations/caldav/probe-calendars`);
the chat tool loop returns `"unknown tool"` if the LLM tries to
call it.

## Out of scope (deferred to v2)

- Promoting `caldav_list_calendars` to an LLM tool.
- CardDAV (same plumbing, separate tools; deliver after
  this lands).
- `CalDAV-Sync` (`SYNC` REPORT) for incremental refresh.
- Multi-calendar per user (v1 stores a single `url`).
- OAuth2 / OIDC bearer auth (Apple iCloud uses Basic today;
  a future Apple-flow shim is a v2).
- RRULE expansion (the LLM interprets recurrence from the
  raw `RRULE` value).
- CalDAV free/busy REPORT (RFC 6638) —
  `caldav_suggest_slots` computes gaps client-side from
  `calendar-query` data; a server-side free/busy query is a v2
  optimization.

## Troubleshooting

- **"CALDAV_ALLOWLIST is empty"** — the operator has not
  set the allowlist. The probe endpoint refuses the call
  with 403; the chat agents refuse with
  `SandboxDenied("host … is not in the CalDAV allowlist")`.
- **"CalDAV server rejected the credentials"** — the
  probe endpoint reports this as 502 with the upstream
  body verbatim (not 401), so the UI can show the
  upstream's error message. Common causes: app password
  not generated, username typos, calendar URL pointing at
  a non-CalDAV endpoint.
- **iCal floating times** — the agent normalises
  `DTSTART` / `DTEND` to UTC. Floating times (no `TZID`,
  no `Z`) are interpreted as UTC for v1; if you regularly
  rely on a different floating timezone, file an issue.

## See also

- `docs/integrations/email.md` — sibling per-user integration
  (IMAP / SMTP) with the same probe + audit pattern.
- `docs/integrations/x.md` — sibling per-user integration with
  the same per-call connection + capability trait pattern.

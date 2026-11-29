# Crate-swap catalogue for `nagent` workspace

## Goal

Audit the workspace for hand-rolled code that overlaps with a popular,
well-maintained public crate already (or easily available) on crates.io.
Rank candidates by LOC reduction and migration risk so future plans can
pick an item, design the swap, and submit it for implementation.

This plan is **catalogue-only**: no source changes, no migrations,
no commits. Implementation plans are produced separately per item.

Repo license is `LicenseRef-OpenCore-Source-Available-1.0`. Copyleft
crates (GPL / AGPL / LGPL) are NOT considered regardless of LOC savings;
every candidate below lists a permissive license (MIT / Apache-2.0 /
BSD / Unlicense), verified against crates.io at re-audit time.

## Re-audit log

- **2026-11-29** — candidates 2 and 5 implemented and removed from
  this catalogue. `TtlMap` is now a newtype over `moka::sync::Cache`
  (the wrapper keeps the oldest-first cap policy and the
  `InsertOutcome` accounting because moka's timer wheel is ~1 s
  coarse and its `iter()` hides expired entries — sub-second TTL
  enforcement stays in the wrapper), and `tools_router` delegates
  scoring to `nagent_support::bm25` (only the `bm25` crate swap
  itself stays deferred). Remaining candidates renumbered.
- **2026-11-29 (later)** — the `ipnet` SSRF classifier simplification
  landed too: `is_addr_allowed` is now a `const BLOCKED_V4/BLOCKED_V6`
  `&[IpNet]` lookup in `nagent-support/src/egress.rs` (IPv4-mapped
  IPv6 still defers to the IPv4 policy), the dead
  `Ipv4AddrLinkbackExt` shim is deleted, and the link-local check now
  covers the full fe80::/10 as its comment always claimed. Candidate
  removed, remaining renumbered.
- **2026-11-28** — full re-audit against HEAD `9108c4f`. All line
  references, LOC counts, and dependency versions below were re-measured
  against the current tree; crates.io versions re-checked by web search.
  Main drift since the first pass: `egress` moved from `nagent-agents`
  to `nagent-support` (re-exported), the `cookie` crate was removed from
  the dep tree, the config constructors were renamed to
  `from_env_with_toml` (14 section files), a shared `nagent-support::bm25`
  module appeared (duplicating the router's own copy), `nagent-tts`
  became a ninth crate, the CalDAV module grew an `EventPatch` write
  path, and `icalendar` reached **0.11** — which resolves the old
  blocker on candidate 3 (see below).

## Out of scope (verified already-deliberate)

These were considered but the existing code is justified in source
comments or is a thin layer over a maintained crate. Re-confirming
in any later swap will need a code-comment update, but the deletion
itself is the wrong move:

| File | Reason kept |
|---|---|
| `crates/nagent-server/src/auth/password.rs` | Delegates to `argon2 0.5` (`PasswordHasher` / `PasswordVerifier`) — re-verified 2026-11-28. |
| `crates/nagent-server/src/auth/passkey.rs` | `use webauthn_rs::prelude::*` at line 44; bulk is axum route plumbing. |
| `crates/nagent-server/src/credentials/{crypto,key}.rs` | Thin wrapper around `aes-gcm` + `secrecy` + `zeroize` (`aes_gcm::Aes256Gcm` at `crypto.rs:18`); `Debug` redaction is deliberate. |
| `crates/nagent-support/src/cpu.rs` | `BoundedConfig` + `run_bounded` is a thin layer over `tokio::sync::Semaphore` + `spawn_blocking`; no crate wraps that exact shape. |
| `crates/nagent-agents/src/agents/email/parse.rs` | IMAP SEARCH criteria validator on top of `mailparse 0.18`; not RFC 5322 parsing. |
| `crates/nagent-support/src/egress.rs` (EgressClient) | Per-agent policy layer on top of `reqwest`, not a reimplementation. (Moved from `nagent-agents` since the first pass.) |
| `crates/nagent-server/src/main.rs` tracing init | `tracing_subscriber::EnvFilter` from `RUST_LOG` (`main.rs:13,72`). |
| `crates/nagent-server/src/llm/sse.rs` builders (lines 300-405) | Five 1-line SSE event builders (`sse_tool_call_event`, `sse_tool_result_event`, `sse_tool_result_needs_approval`, `sse_error_event`, `sse_round_paused`) — trivially small. |
| `crates/nagent-server/src/cli` argv parsing | Already migrated to `clap` derive (commit `cc57400`); do not re-list. |
| `crates/nagent-agents/src/agents/unit_convert_agent.rs` (~1 200 LOC) | Table-driven unit conversions. `uom`'s type-level API does not fit the stringly-typed symbol surface the LLM tool needs (symbol → category resolution with deliberate ambiguity refusal, e.g. `pt`); a swap would re-implement the tables inside `uom` types. Kept hand-rolled. |
| `crates/nagent-agents/src/agents/stock_agent.rs:507-580` (`parse_stooq_csv`) | Fixed two-row stooq wire format; the parser deliberately refuses >2 rows. The `csv` crate (not in tree) would save ~40 LOC — below the catalogue threshold. |

## Candidates (ranked)

Format per item: **Where / What / Crate / Why / LOC saved / Risk /
Migration sketch**. LOC counts are non-test lines measured on
2026-11-28.

### 1. Rate limiting — `governor` / `tower-governor` ≈ 1 100 LOC
- **Where:**
  `crates/nagent-support/src/ratelimit.rs:186-370`
  (`TokenDecision`, `TokenBucket`, `TokenBucketMap`),
  `crates/nagent-support/src/ratelimit.rs:398-624`
  (`WindowedDecision`, `WindowedBucket`, `WindowedBucketMap`),
  plus `SweepClock` at `:43-91` (file total 978, tests interleaved),
  `crates/nagent-server/src/rate_limit.rs:1-281`
  (`RateLimiter` at 94-207, `is_loopback` at 208, `resolve_client_ip`
  at 233; tests from 282),
  `crates/nagent-server/src/auth/login_rate_limit.rs:1-343`
  (`BucketKind` at 72, `LoginRateLimitDecision` at 80,
  `LoginRateLimiter` at 94-318; tests from 344).
- **What:** Two primitives (`TokenBucketMap`, `WindowedBucketMap`) +
  a per-IP `RateLimiter` + a three-family login limiter layered on
  top — all built on `DashMap 6.2` + `AtomicU64`-gated sweeps.
- **Crate:** `governor = "0.10"` (latest 0.10.4, MIT, GCRA-based) for
  the bucket primitives; `tower-governor = "0.8"` (latest 0.8.0, MIT)
  for the axum middleware.
- **Why:** `governor::Quota::per_minute(n).allow_burst(n)` matches
  the "capacity == rate" knob exactly; idle eviction is a built-in
  side-effect.
- **LOC saved:** ~1 100 non-test (the three files combined).
- **Risk:** The loopback bypass is a **per-IP carve-out at the check
  site**, not a per-bucket attribute — `RateLimiter::check` returns
  `Ok(())` for `is_loopback(ip)` before touching any bucket
  (`rate_limit.rs:142-151`), and `resolve_client_ip` explicitly does
  not consult it. `LoginRateLimitDecision` carries a tagged
  `BucketKind` for diagnostics — both survive by wrapping `governor`
  rather than replacing it. Tests that seed bucket state by hand
  (`buckets_for_tests()` accessors at `ratelimit.rs:352,605`) need
  rewriting.
- **Migration sketch:** Build thin wrappers around
  `governor::RateLimiter` that translate `BucketKind` decisions →
  `LoginRateLimitDecision`, keeping the `is_loopback` early-return in
  front of the governor call. Use `tower-governor`'s
  `GovernorLayer` for the per-IP layer in `rate_limit.rs`. Disable
  `governor`'s background task in favour of the existing `SweepClock`
  tick so the eviction cadence stays deterministic.

### 2. iCalendar parser (RFC 5545) — `icalendar` ≈ 500 LOC — **unblocked at re-audit**
- **Where:** `crates/nagent-agents/src/agents/caldav/mod.rs:138-215`
  (`EventPatch::to_ical`, `ical_escape`) and
  `crates/nagent-agents/src/agents/caldav/mod.rs:893-1329`
  (`unfold`, `parse_vevent`, `ical_unescape`, `parse_dt`,
  `parse_duration`, `split_blocks`, `split_property`,
  `extract_events_from_multistatus`; tests from 1334, file total
  2 062).
- **What:** VCALENDAR/VEVENT unfold + parse + escape/serialise,
  hand-rolled. The module doc at `caldav/mod.rs:37-43` still justifies
  rolling it by citing **`icalendar` 0.7** ("hides the property values
  behind a private field"); the workspace pins `0.7.1` in `Cargo.lock`.
- **Crate:** `icalendar = "0.11"` — **the open question from the first
  pass is resolved**: the current line is 0.11 (0.10 / 0.11 published by
  Pierre Peltier; MIT/Apache), a strongly-typed rewrite exposing
  `Component`, `Property`, `Event`, and `Calendar` event iterators as
  public API. The 0.7-era encapsulation complaint no longer applies;
  the exact parse entry point (`Calendar` parser in 0.11) must be
  confirmed during implementation, and the doc comment at
  `caldav/mod.rs:37-43` must be updated in the same commit.
- **Why:** Once the property accessor is reachable, the entire
  unfold/parse layer shrinks to typed walks over
  `calendar.events()`; `EventPatch::to_ical` can use the crate's
  builder instead of hand-escaping.
- **LOC saved:** ~500.
- **Risk:** 0.7 → 0.11 is a breaking rewrite (new `Property`/`Component`
  types, chrono integration changes); the CalDAV tests at
  `mod.rs:1334+` (incl. RRULE raw-keep and TZID-drop behaviours at
  1667-1730) are the regression net. No wire changes.
- **Migration sketch:** Bump to 0.11, swap the parser loop for
  `icalendar` iterators, keep `Event` (the local struct at line 102)
  as the projection target so the agent surface does not change.

### 3. PROPFIND / multistatus XML parser — `quick-xml` ≈ 450 LOC
- **Where:** `crates/nagent-agents/src/agents/caldav/mod.rs:445-892`
  (`extract_propfind_responses`, `extract_calendar_home_hrefs`,
  `is_user_calendar`, `PropfindResponse`, `find_open_tag`,
  `find_close_tag`, `next_open_tag_at`, `extract_inner`,
  `find_close_tag_in_lower`, `resolve_href`).
- **What:** Substring-scanning PROPFIND XML parser — no real
  namespace handling, dozens of `to_ascii_lowercase()` + manual
  offset walks.
- **Crate:** `quick-xml = "0.42"` (latest 0.42.0, published ~4 weeks
  before the re-audit, MIT) with the `namespaces` feature.
- **Why:** CalDAV responses carry standard element names
  (`multistatus`, `response`, `propstat`, `prop`, `calendar-data`,
  `resourcetype`); a streaming reader collapses the offset arithmetic.
- **LOC saved:** ~450.
- **Risk:** CalDAV XML uses 1.0 default namespaces (`DAV:`,
  `urn:ietf:params:xml:ns:caldav`); `quick-xml`'s namespace resolver
  handles them natively. No wire changes. Bundle with candidate 3 in
  one plan to avoid two migrations of the same module.

### 4. Config env > TOML > default precedence — `figment` ≈ 300-500 LOC
- **Where:**
  `crates/nagent-server/src/config/mod.rs:79-160`
  (`env_opt` 79, `resolve_primitive` 89, `resolve_opt_string` 109,
  `resolve_opt_primitive` 127, `resolve_csv` 147),
  plus the same precedence chain repeated in the
  `from_env_with_toml` constructor of **14 section files**
  (`config/{agents,allowed_origins,auth,documents,limits,llm,mod,ratelimit,server,shortcut_oauth,stt,trusted_proxies,tts,x_oauth}.rs`
  — renamed from `with_env_and_toml` since the first pass;
  `config/` totals 5 314 LOC).
  `config_file.rs` (2 268 LOC) is the serde TOML schema itself —
  **not** swappable, only the precedence helpers are.
- **What:** Hand-rolled *"env > TOML > default"* helpers + duplicate
  logic in every config section's constructor.
- **Crate:** `figment = "0.10"` (MIT/Apache; or `config = "0.14"`).
- **Why:**
  `Figment::new().merge(Toml::file(path)).merge(Env::prefixed("NAGENT_"))`
  reproduces the precedence, layer order, and XDG search path in a few
  lines; the empty-env-as-unset rule and CSV splitters are built-ins.
- **LOC saved:** ~300-500 across the helpers + section files.
- **Risk:** Custom env-var names that don't fit the
  `NAGENT_<SECTION>_<KEY>` shape need a small mapping table.
  `.env` semantics (handled by `dotenvy`) are unaffected.
  `deny_unknown_fields` on the TOML schema must be preserved
  (figment has no equivalent — the schema layer stays serde).

### 5. SSE byte-stream parser — `sse-stream` / `eventsource-stream` ≈ 85 LOC
- **Where:** `crates/nagent-server/src/llm/sse.rs:224-309`
  (`SseStream` 224-275, `parse_sse_frame` 277-309; tests from 407,
  file total 521).
- **What:** Hand-written SSE frame parser that accumulates `event:`
  / `data:` lines on a byte stream with an idle timeout.
- **Crate:** `sse-stream` or `eventsource-stream` (both permissively
  licensed).
- **Why:** Both crates yield typed events
  (`Sse::Event { event, data }`) directly from an
  `impl Stream<Item = Result<Bytes, _>>`, the same input shape
  `SseStream` accepts.
- **LOC saved:** ~85.
- **Risk:** Custom `[DONE]` sentinel handling + comment-line
  skipping + the deliberate "eat `[DONE]` so the tool loop can append
  its own" rule (§3.4 of `docs/architecture.md`) need to be layered
  on top.
- **Migration sketch:** Borderline; only worth doing if other SSE
  surfaces (real upstream, not just OpenAI) appear.

### 6. Cookie Set-Cookie builder / parser — `cookie` ≈ 40 LOC — **premise changed**
- **Where:** `crates/nagent-server/src/auth/session.rs:64-158`
  (`extract_session_token` 64, `build_set_cookie` 123,
  `build_clear_cookie` 144; tests from 180, file total 392).
- **What:** Manual `Cookie:` header split and a hand-built
  `Set-Cookie: name=val; Path=/; HttpOnly; SameSite=Lax; Max-Age=…; Secure`
  string.
- **Crate:** `cookie = "0.18"` (latest 0.18.2, MIT/Apache) — **no
  longer in the dep tree**: `crates/nagent-server/Cargo.toml:127-128`
  documents that the crate was deliberately removed ("the cookie
  itself is written through axum's `Set-Cookie` header, so the
  `cookie` crate is gone"). A swap now means *re-adding* the crate.
- **Why:**
  `cookie::Cookie::build(name, value).path("/").http_only(true).same_site(SameSite::Lax).secure(true).max_age(Duration::seconds(n)).finish()`
  replaces both halves.
- **LOC saved:** ~40.
- **Risk:** The author explicitly rejected this in source at
  `session.rs:124-127` ("the crate's `Cookie` type does not have a
  stable `Display` impl that matches what we want here, and the
  surface area is tiny"). Justification still stands; the read path
  (`split(';')`) could be replaced in isolation if behaviour parity
  is verified. Deferred.

### 7. PKCE S256 pair — `oauth2` built-in (dep already) ≈ 120 LOC — **new at re-audit**
- **Where:** `crates/nagent-server/src/oauth/pkce.rs` (161 LOC;
  hand-rolled `PkcePair` with `VERIFIER_LEN = 64`, base64-url engine,
  SHA-256 challenge); consumers `oauth/mod.rs`, `oauth/shortcut.rs`,
  `auth/oidc.rs`.
- **What:** Hand-rolled RFC 7636 verifier/challenge generator.
- **Crate:** `oauth2 = "5"` — already in `Cargo.lock` at **5.0.0**
  (MIT/Apache, used since commit `1187ab3`); it ships
  `PkceCodeChallenge::new_random_sha256()` / `PkceCodeVerifier`.
- **Why:** The crate already in the tree provides the exact primitive;
  the hand-rolled module is pure duplication.
- **LOC saved:** ~120.
- **Risk:** Low — the verifier length (86 chars, inside the RFC
  43..=128 bound) and S256 method are preserved by the crate's
  constructor; swap the type, keep the `PkcePair` newtype as a thin
  alias so call sites do not move.

### 8. OIDC id_token handling — `openidconnect` / `jsonwebtoken` — **security-motivated, new at re-audit**
- **Where:** `crates/nagent-server/src/auth/oidc.rs` (152 LOC).
  The module doc (lines 5-6) states the current gap plainly: claims
  (`iss`, `aud`, `exp`, `nonce`) are checked, but the **RS256/PS256
  signature is not verified** against the IdP's JWKS.
- **Crate:** `openidconnect` (or `jsonwebtoken` + manual JWKS fetch).
- **Why:** This is not a LOC play — it closes a real token-forgery
  gap. A crate does the JWKS fetch, key rotation, and signature
  verification that the hand-rolled path skips.
- **LOC saved:** ~0 (may grow slightly); **risk reduced**: signature
  verification added.
- **Risk:** Needs the IdP JWKS endpoint config + caching design;
  changes the auth security posture, so it must go through review as
  its own plan, not bundled with a LOC swap.

## Total swing

≈ **2 900 LOC** of hand-rolled code still deletable on top of crates
that already exist (several already in the dep tree). Largest
remaining deltas: rate limiting (~1 100), iCalendar (~500),
PROPFIND XML (~450), config layer (~300-500).

## Recommended implementation order (remaining)

Based on LOC savings × migration risk, updated at re-audit:

1. **`oauth2` PKCE** — dep already at 5.0.0; replaces `pkce.rs` with
   the crate's built-in; smallest possible diff.
2. **`governor`** — biggest win; the loopback bypass is a per-IP
   early-return at the `check` site (confirmed at
   `rate_limit.rs:142-151`), so the adapter shim keeps that guard in
   front of governor and translates `BucketKind` diagnostics.
3. **`quick-xml` + `icalendar 0.11`** — both CalDAV-shaped; bundle
   into one plan. The 0.7-era rejection comment at
   `caldav/mod.rs:37-43` is outdated and must be rewritten in the
   same commit.
4. **`figment` config layer** — touches every `from_env_with_toml`
   constructor (14 files); needs a single PR with all section files
   updated together; `config_file.rs` schema stays serde.
5. **`sse-stream`** — only if another SSE surface appears; defer.
6. **`cookie`** — defer; would now mean re-adding a removed crate, and
   the rejection comment at `session.rs:124-127` is current.
7. **`openidconnect` for OIDC** — separate security track, not a LOC
   swap; plan it on its own.

## Open questions

- **`icalendar`** — RESOLVED at re-audit: current line is 0.11 with a
  public, strongly-typed API (`Component` / `Property` / `Event`).
  The implementation plan still has to pin the exact 0.11 parse entry
  point and port the RRULE/TZID regression tests.
- **`figment` vs `config`** — still open; both fit (`figment` lighter,
  `config` wider recognition). The implementation plan picks one.
- **`governor` loopback bypass** — RESOLVED at re-audit: per-IP, not
  per-bucket; `RateLimiter::check` early-returns for loopback before
  any bucket is touched.
- **`bm25` crate vs internal module** — RESOLVED 2026-11-29: the
  tools router now delegates to `nagent_support::bm25`; only the
  `bm25` crate swap itself stays deferred until the registry grows.

## Validation (catalogue)

This plan introduces no code. No `cargo build`, `cargo test`,
`cargo clippy`, or `cargo fmt` run is required. Re-audit on
2026-11-28 was read-only (file measurements + `Cargo.lock` /
`Cargo.toml` inspection + crates.io web checks).

When items are picked up by follow-up plans, each plan must
include, per AGENTS §5:

- A `--help` snapshot test for any CLI-surface change.
- A `figment`-render-equivalent test for any config change.
- A round-trip test for any cache/rate-limit replacement
  (existing tests seed via inserts; the replacement must
  preserve observable behaviour with the same test inputs).
- All workspace docs (READMEs, AGENTS, config TOML files in
  `examples/`, doc-comments) updated in the same commit — including
  the now-outdated `icalendar 0.7` comment at
  `caldav/mod.rs:37-43` and the `cookie`-crate comment at
  `nagent-server/Cargo.toml:127-128` if candidate 9 is ever picked up.

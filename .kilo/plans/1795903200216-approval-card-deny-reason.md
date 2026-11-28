# Approval card — deny with reason (catalog A9)

Implements catalog item **A9** (`.kilo/plans/1791234616248-ux-feature-agent-catalog.md`):
today a denial on a `requires_confirmation` tool call only emits
`"Utilisateur a refusé l'opération."`, so the LLM cannot learn *why*.
UX gap 2, effort S.

## 0. Current state (verified against the tree)

Server — `crates/nagent-server/src/llm/permission.rs`:

- `parse_decision_prefix` (line 85) recognises `[APPROVE:<id>]`,
  `[APPROVE_ALWAYS:<name>]`, `[DENY:<id>]` at the start of the last
  user message and returns the remainder after `]`.
- `DecisionPrefix::Deny { tool_call_id }` (line ~74).
- Production deny path: `run_permission_intercept`, Deny branch
  (line ~786) — emits a synthetic `tool_result` SSE frame with
  `ok=false` and `deny_msg = "Utilisateur a refusé l'opération."`,
  then splices the same string into the outgoing message list.
- Test-only twin: `shape_permission_body` Deny branch (line ~575)
  must stay in sync.
- Tests: `mod tests` (line ~800+), incl. `shape_body_deny` (line ~1110)
  asserting the content contains `"refusé"`.

Frontend — `crates/nagent-server/src/static/chat.js`:

- `appendApprovalCard` (line ~1709) builds the inline
  `.chat-approval-card` with three buttons; the deny button calls
  `sendPermissionDecision(toolCallId, toolName, "deny")` directly.
- `sendPermissionDecision` (line ~2766) builds the sentinel
  (`[DENY:${toolCallId}]`), flips the card via `setApprovalCardState`,
  then `streamReply(sid, sentinel)`.
- `setApprovalCardState` (line ~1813) renders `✕ Action refusée`.
- The legacy `<dialog>` modal (`index.html:1098`,
  `openApprovalModal` chat.js:2833) is no longer the primary surface
  (chat.js:4926) but its deny button + backdrop click still dispatch a
  plain deny.

CSS — `crates/nagent-server/src/static/style.css` lines 1835-1985
(`.chat-approval-card` block, decided-state rules).

Docs — `docs/ui_features.md` §4.6.2 (tools footer / approval card
visibility, ~line 508). The catalog's "§3.4.1" pointer is stale.

## 1. Design — sentinel format

Extend the DENY sentinel with an optional reason, backward compatible:

- `[DENY:<tool_call_id>]` — unchanged, `reason = None`.
- `[DENY:<tool_call_id>|<reason>]` — new. `<reason>` is everything
  between the first `|` and the closing `]`.

Parsing rules (in `parse_decision_prefix`):

- `<tool_call_id>` still validated by `is_safe_id`.
- Reason is trimmed; empty after trim → `reason = None`.
- Reason longer than 500 chars → truncated to 500.
- Control characters (`\r`, `\n`, `\t`, other C0) are stripped
  defensively; `]` cannot appear (it closes the sentinel — the client
  strips it before sending).
- The remainder after `]` keeps its current meaning (natural-language
  carry-over spliced back as the user message).

`DecisionPrefix::Deny` becomes:

```rust
Deny { tool_call_id: String, reason: Option<String> }
```

Deny message composition (both `run_permission_intercept` and
`shape_permission_body`):

- `reason = Some(r)` → `"Utilisateur a refusé l'opération. Raison : {r}"`
- `reason = None` → `"Utilisateur a refusé l'opération."` (unchanged —
  existing test keeps passing).

The reason rides inside the synthetic `tool_result` content, so it is
what the LLM sees on the next round, and it is persisted with the
session history through the existing `chat_messages` storage — no
audit-table change needed.

## 2. Implementation steps

### 2.1 Server — `permission.rs`

1. Add `reason: Option<String>` to `DecisionPrefix::Deny`.
2. Extend the `[DENY:` branch of `parse_decision_prefix` with the
   `|reason` parsing rules from §1.
3. Update both Deny match arms (production ~line 786, test twin
   ~line 575) to compose the message per §1. Fix the other match sites
   (lines ~521, ~659) to the new struct shape (`Deny { tool_call_id, .. }`).
4. Update the module header doc (lines 1-30) format list with the
   `|reason` variant.

### 2.2 Frontend — `chat.js`

1. New helper `openDenyReasonPopover(anchorEl, onConfirm)` near
   `appendApprovalCard`: builds a popover `<div>` with
   - three radios: `Données sensibles` / `Mauvais moment` /
     `Demander autrement`,
   - one single-line free-text `<input maxlength="500">`,
   - `Confirmer le refus` / `Annuler` buttons.
   Escape and outside-click cancel. On confirm, `onConfirm(reason)`
   where `reason` = radio label + optional ` — <free text>`, or `""`
   when nothing is selected (plain deny, backward compatible).
2. In `appendApprovalCard`, the deny button opens the popover anchored
   to itself instead of dispatching directly;
   `onConfirm = (reason) => sendPermissionDecision(toolCallId, toolName, "deny", reason || null)`.
3. `sendPermissionDecision(toolCallId, toolName, kind, reason = null)`:
   deny sentinel becomes `reason ? `[DENY:${toolCallId}|${sanitize(reason)}]` : `[DENY:${toolCallId}]``.
   `sanitize` strips `]` and control chars and truncates to 500 —
   mirrors the server rules so client and server can never disagree.
4. `setApprovalCardState(toolCallId, kind, toolName, reason = null)`:
   deny line becomes `✕ Action refusée` plus ` — <reason truncated to
   ~80 chars>` when a reason was given.
5. Wire the legacy modal's deny button (`openApprovalModal`,
   chat.js:~2876) through the same popover helper for consistency.

### 2.3 CSS — `style.css`

After the `.chat-approval-card__result--deny` block (~line 1985):
`.chat-approval-card__deny-popover` (absolute, card gets
`position: relative`), radio rows, the text input, and the two
popover buttons, reusing the existing button classes and CSS vars
(`--error`, `--fg`, card background). Per AGENTS.md §4: zero comments
in CSS/JS; identifiers in English, UI strings in French to match the
existing locale (`✓ Autoriser`, `✕ Refuser`, …).

### 2.4 Docs — same commit (AGENTS.md §5)

- `docs/ui_features.md` §4.6.2: add a bullet describing the deny
  popover (three radio choices + free text) and that the chosen reason
  is appended to the denial `tool_result` the LLM receives.

## 3. Tests

`permission.rs` `mod tests`:

- `[DENY:abc|données sensibles]` → `Deny { id: "abc", reason: Some("données sensibles") }`.
- `[DENY:abc]` → `reason: None` (update the existing parse test ~line 847).
- `[DENY:abc|]` → `reason: None`.
- `[DENY:abc|stops here] trailing` → reason `"stops here"`, remainder `" trailing"`.
- Reason > 500 chars → truncated to 500.
- Reason containing `\n` → control chars stripped.
- `shape_permission_body` with `[DENY:abc|pas maintenant]` → tool
  content contains `"pas maintenant"`; existing `shape_body_deny`
  (no reason) still passes unchanged.

## 4. Verification (AGENTS.md §2/§3 — at commit time)

- `cargo fmt`
- `cargo build --all-targets` — zero warnings
- `cargo clippy` — clean
- `cargo audit`
- `cargo test -p nagent-server` — all permission tests pass
- Manual smoke: trigger a gated write (e.g. `caldav_create_event`),
  click `✕ Refuser`, pick a radio + free text, confirm → card flips to
  decided showing the reason, tool entry shows denied, and the LLM's
  follow-up reply references the reason. Also verify the no-reason path
  (confirm with nothing selected) still emits the plain denial.

## 5. Open questions

- Reason charset: plain text with `]` as terminator is enough for a
  popover input (client strips `]`). If we ever need `]` in a reason,
  switch to a length-prefixed encoding — not worth it now.
- The reason is visible to the LLM by design (that is the point of
  A9). It is not written to `auth_events` — out of scope.

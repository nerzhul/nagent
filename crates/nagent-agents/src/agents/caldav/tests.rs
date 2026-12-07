use super::*;

const PRINCIPAL: &str = "https://cloud.example.com/remote.php/dav/calendars/alice/";

#[test]
fn build_propfind_body_contains_required_props() {
    let body = build_propfind_body();
    assert!(body.contains("displayname"));
    assert!(body.contains("resourcetype"));
    assert!(body.contains("getctag"));
    // The discovery chain (RFC 4791 §5.2) needs the
    // principal property too so a single round-trip can
    // tell a principal URL from a calendar home URL.
    assert!(body.contains("calendar-home-set"));
    assert!(body.contains("principal-URL"));
}

/// Mirrors the real Nextcloud 33 PROPFIND response on a
/// principal URL. The discovery chain has to extract the
/// calendar-home href and resolve it to an absolute URL
/// so the second PROPFIND knows where to go.
#[test]
fn extract_calendar_home_hrefs_finds_nextcloud_principal_home() {
    let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/remote.php/dav/principals/users/alice/</d:href>
    <d:propstat>
      <d:prop>
        <d:displayname>Alice</d:displayname>
        <d:resourcetype>
          <d:collection/>
          <d:principal/>
        </d:resourcetype>
        <c:calendar-home-set>
          <d:href>/remote.php/dav/calendars/alice/</d:href>
        </c:calendar-home-set>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>
"#;
    let principal = Url::parse(PRINCIPAL).unwrap();
    let homes = extract_calendar_home_hrefs(xml, &principal);
    assert_eq!(homes.len(), 1);
    assert!(homes[0].ends_with("/remote.php/dav/calendars/alice/"));
}

/// Multiple `<D:href>` children inside one
/// `calendar-home-set` (RFC 4791 allows the property to
/// carry a list). The chain must visit every home, not
/// just the first one.
#[test]
fn extract_calendar_home_hrefs_supports_multiple_homes() {
    let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/remote.php/dav/principals/users/alice/</d:href>
    <d:propstat>
      <d:prop>
        <c:calendar-home-set>
          <d:href>/remote.php/dav/calendars/alice/</d:href>
          <d:href>/remote.php/dav/calendars/alice-shared/</d:href>
        </c:calendar-home-set>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>
"#;
    let principal = Url::parse(PRINCIPAL).unwrap();
    let homes = extract_calendar_home_hrefs(xml, &principal);
    assert_eq!(homes.len(), 2);
    assert!(homes.iter().any(|h| h.ends_with("/calendars/alice/")));
    assert!(
        homes
            .iter()
            .any(|h| h.ends_with("/calendars/alice-shared/"))
    );
}

/// A calendar home URL (no `calendar-home-set` in the
/// response) must yield an empty list so the chain
/// falls back to listing calendars directly on the
/// user-provided URL.
#[test]
fn extract_calendar_home_hrefs_returns_empty_for_calendar_home() {
    let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/remote.php/dav/calendars/alice/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype>
          <d:collection/>
          <c:calendar/>
        </d:resourcetype>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>
"#;
    let principal = Url::parse(PRINCIPAL).unwrap();
    let homes = extract_calendar_home_hrefs(xml, &principal);
    assert!(homes.is_empty());
}

#[test]
fn build_calendar_query_body_includes_time_range() {
    let start = Utc::now();
    let end = start + chrono::Duration::days(7);
    let body = build_calendar_query_body(start, end);
    assert!(body.contains("calendar-query"));
    assert!(body.contains("time-range"));
}

#[test]
fn eventpatch_to_ical_is_well_formed() {
    let patch = EventPatch {
        summary: "Réunion d'équipe".to_string(),
        start: Utc::now(),
        end: Some(Utc::now() + chrono::Duration::hours(1)),
        description: Some("Point hebdo".to_string()),
        location: Some("Salle A".to_string()),
    };
    let body = patch.to_ical();
    assert!(body.contains("BEGIN:VCALENDAR"));
    assert!(body.contains("BEGIN:VEVENT"));
    assert!(body.contains("SUMMARY:R"));
    assert!(body.contains("END:VEVENT"));
    assert!(body.contains("END:VCALENDAR"));
}

#[test]
fn ical_escape_escapes_special_chars() {
    assert_eq!(ical_escape("a;b,c\\d"), "a\\;b\\,c\\\\d");
    assert_eq!(ical_escape("line1\nline2"), "line1\\nline2");
}

#[test]
fn extract_propfind_responses_reads_element_text_and_missing_is_empty() {
    // The first `<displayname>` of a response wins; a response
    // without one yields an empty string, a missing `<getctag>`
    // yields `None`.
    let xml = r#"<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/a/</D:href>
    <D:propstat><D:prop><D:displayname>hello</D:displayname></D:prop></D:propstat>
  </D:response>
  <D:response>
    <D:href>/b/</D:href>
    <D:propstat><D:prop><D:displayname>world</D:displayname><D:displayname>ignored</D:displayname></D:prop></D:propstat>
  </D:response>
</D:multistatus>"#;
    let principal = Url::parse(PRINCIPAL).unwrap();
    let responses = extract_propfind_responses(xml, &principal);
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0].display_name, "hello");
    assert_eq!(responses[0].ctag, None);
    assert_eq!(responses[1].display_name, "world");
}

#[test]
fn resolve_href_handles_absolute_and_relative() {
    let principal = Url::parse(PRINCIPAL).unwrap();
    assert_eq!(
        resolve_href("/remote.php/dav/foo/", &principal),
        "https://cloud.example.com/remote.php/dav/foo/"
    );
    assert_eq!(
        resolve_href("personal/", &principal),
        "https://cloud.example.com/remote.php/dav/calendars/alice/personal/"
    );
}

#[test]
fn extract_propfind_responses_matches_local_name_case_insensitively() {
    // Neither the namespace prefix nor the local-name casing
    // may matter: `<X:RESPONSE><X:DISPLAYNAME>` must match
    // `response` / `displayname`.
    let xml = r#"<X:MULTISTATUS xmlns:X="DAV:">
  <X:RESPONSE>
    <X:HREF>/a/</X:HREF>
    <X:PROPSTAT><X:PROP><X:DISPLAYNAME>Perso</X:DISPLAYNAME></X:PROP></X:PROPSTAT>
  </X:RESPONSE>
</X:MULTISTATUS>"#;
    let principal = Url::parse(PRINCIPAL).unwrap();
    let responses = extract_propfind_responses(xml, &principal);
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0].display_name, "Perso");
    assert!(
        responses[0].href.ends_with("/a/"),
        "href: {}",
        responses[0].href
    );
}

#[test]
fn extract_propfind_responses_filters_calendars() {
    // A minimal but realistic PROPFIND multistatus body
    // containing one calendar collection and one
    // non-calendar child.
    let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:response>
    <D:href>/remote.php/dav/calendars/alice/personal/</D:href>
    <D:propstat>
      <D:prop>
        <D:displayname>Personal</D:displayname>
        <D:resourcetype>
          <D:collection/>
          <C:calendar/>
        </D:resourcetype>
        <CS:getctag xmlns:CS="http://calendarserver.org/ns/">1234</CS:getctag>
      </D:prop>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/remote.php/dav/files/alice/</D:href>
    <D:propstat>
      <D:prop>
        <D:displayname>Files</D:displayname>
        <D:resourcetype><D:collection/></D:resourcetype>
      </D:prop>
    </D:propstat>
  </D:response>
</D:multistatus>
"#;
    let principal = Url::parse(PRINCIPAL).unwrap();
    let responses = extract_propfind_responses(xml, &principal);
    // The non-calendar response is still extracted but
    // marked `is_calendar = false`.
    assert_eq!(responses.len(), 2, "both responses should be extracted");
    let calendars: Vec<_> = responses.iter().filter(|r| r.is_calendar).collect();
    assert_eq!(calendars.len(), 1, "exactly one calendar");
    assert_eq!(calendars[0].display_name, "Personal");
    assert_eq!(calendars[0].ctag.as_deref(), Some("1234"));
    assert!(calendars[0].href.contains("/personal/"));
    assert!(!responses[1].is_calendar);
}

/// Nextcloud 21+ injects two virtual collections next to
/// the user's real calendars: `calendar-proxy-read` and
/// `calendar-proxy-write`. Their resourcetype contains
/// `<C:calendar/>` *plus* a `calendar-proxy-*` element,
/// so the v1 filter `contains("calendar") &&
/// !contains("calendarcollection")` wrongly accepted them
/// as calendars and hid the actual `Personnel` calendar
/// behind them in the integrations UI. This test pins the
/// regression: only `Personnel` must come out.
#[test]
fn extract_propfind_responses_rejects_nextcloud_calendar_proxies() {
    let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:NC="http://nextcloud.org/ns">
  <D:response>
    <D:href>/remote.php/dav/calendars/alice/calendar-proxy-read/</D:href>
    <D:propstat>
      <D:prop>
        <D:displayname>calendar-proxy-read</D:displayname>
        <D:resourcetype>
          <D:collection/>
          <C:calendar/>
          <NC:calendar-proxy-read/>
        </D:resourcetype>
        <CS:getctag xmlns:CS="http://calendarserver.org/ns/">a</CS:getctag>
      </D:prop>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/remote.php/dav/calendars/alice/calendar-proxy-write/</D:href>
    <D:propstat>
      <D:prop>
        <D:displayname>calendar-proxy-write</D:displayname>
        <D:resourcetype>
          <D:collection/>
          <C:calendar/>
          <NC:calendar-proxy-read/>
          <NC:calendar-proxy-write/>
        </D:resourcetype>
        <CS:getctag xmlns:CS="http://calendarserver.org/ns/">b</CS:getctag>
      </D:prop>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/remote.php/dav/calendars/alice/personal/</D:href>
    <D:propstat>
      <D:prop>
        <D:displayname>Personnel</D:displayname>
        <D:resourcetype>
          <D:collection/>
          <C:calendar/>
        </D:resourcetype>
        <CS:getctag xmlns:CS="http://calendarserver.org/ns/">c</CS:getctag>
      </D:prop>
    </D:propstat>
  </D:response>
</D:multistatus>
"#;
    let principal = Url::parse(PRINCIPAL).unwrap();
    let responses = extract_propfind_responses(xml, &principal);
    let calendars: Vec<_> = responses.iter().filter(|r| r.is_calendar).collect();
    assert_eq!(
        calendars.len(),
        1,
        "only the real calendar must be returned; proxies must be filtered out; got: {:?}",
        calendars
            .iter()
            .map(|r| (&r.display_name, &r.href))
            .collect::<Vec<_>>()
    );
    assert_eq!(calendars[0].display_name, "Personnel");
    assert!(calendars[0].href.contains("/personal/"));
}

/// Pin the negative cases the filter must keep rejecting:
/// the calendar-collection home (RFC 4791), the scheduling
/// inbox / outbox (RFC 6638), and a plain DAV collection.
#[test]
fn is_user_calendar_rejects_collection_variants() {
    // Calendar home (SabreDAV / Nextcloud): no
    // <c:calendar-collection/> marker, but it is a
    // container of calendars, not a listable event source.
    assert!(!is_user_calendar(
        "<d:collection/><c:calendar/><c:calendar-collection/>"
    ));
    // Schedule inbox.
    assert!(!is_user_calendar("<d:collection/><c:schedule-inbox/>"));
    // Schedule outbox.
    assert!(!is_user_calendar("<d:collection/><c:schedule-outbox/>"));
    // Plain DAV collection (no <c:calendar/> at all).
    assert!(!is_user_calendar("<d:collection/>"));
}

#[test]
fn is_user_calendar_accepts_leaf_calendar() {
    assert!(is_user_calendar("<d:collection/><c:calendar/>"));
    // Attribute-bearing tag (some servers add
    // `xmlns:c="..."` on the element itself).
    assert!(is_user_calendar(
        r#"<d:collection/><c:calendar xmlns:c="urn:ietf:params:xml:ns:caldav"/>"#
    ));
}

#[test]
fn parse_vevent_extracts_standard_fields() {
    let ical = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:abc-123\r\nDTSTAMP:20260101T120000Z\r\nDTSTART:20260201T140000Z\r\nDTEND:20260201T150000Z\r\nSUMMARY:Réunion\r\nDESCRIPTION:Note\\ndeux lignes\r\nLOCATION:Salle A\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = parse_vevent(ical, "https://example.com/event.ics").expect("parse");
    assert_eq!(event.uid, "abc-123");
    assert_eq!(event.summary, "Réunion");
    assert!(event.dt_start.to_rfc3339().contains("2026-02-01"));
    assert_eq!(
        event.dt_end.expect("dtend").to_rfc3339(),
        "2026-02-01T15:00:00+00:00"
    );
    assert_eq!(event.location.as_deref(), Some("Salle A"));
}

#[test]
fn parse_vevent_with_rrule_keeps_raw() {
    let ical = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:r-1\r\nDTSTAMP:20260101T120000Z\r\nDTSTART:20260201T140000Z\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:Hebdo\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = parse_vevent(ical, "x").expect("parse");
    assert_eq!(event.rrule.as_deref(), Some("FREQ=WEEKLY;COUNT=4"));
}

#[test]
fn parse_vevent_handles_duration() {
    let ical = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:d-1\r\nDTSTAMP:20260101T120000Z\r\nDTSTART:20260201T140000Z\r\nDURATION:PT1H30M\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = parse_vevent(ical, "x").expect("parse");
    let end = event.dt_end.expect("dtend from DURATION");
    assert_eq!(end.to_rfc3339(), "2026-02-01T15:30:00+00:00");
}

/// Regression: Google Calendar subscription exports and most
/// Exchange / iCloud calendars emit
/// `DTSTART;TZID=Region/City:YYYYMMDDTHHMMSS` (RFC 5545
/// §3.2.19 + §3.3.5). The pre-fix `parse_dt` only handled
/// bare UTC and floating forms, so every such event was
/// silently dropped — the agent returned an empty list
/// while events existed on the server. v1 resolves the
/// TZID against the IANA `chrono-tz` database and emits
/// the corresponding UTC instant in the LLM-facing JSON.
#[test]
fn parse_vevent_handles_tzid_bound_dtstart() {
    // Paris in February is UTC+1, so 14:00 local == 13:00 UTC.
    let ical = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:tzid-1\r\nDTSTAMP:20260101T120000Z\r\nDTSTART;TZID=Europe/Paris:20260201T140000\r\nDTEND;TZID=Europe/Paris:20260201T150000\r\nSUMMARY:Réunion Paris\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = parse_vevent(ical, "x").expect("parse");
    assert_eq!(event.uid, "tzid-1");
    assert_eq!(event.summary, "Réunion Paris");
    assert_eq!(
        event.dt_start.to_rfc3339(),
        "2026-02-01T13:00:00+00:00",
        "Europe/Paris (UTC+1 in February) — 14:00 local must be 13:00 UTC"
    );
    assert_eq!(
        event.dt_end.expect("dtend").to_rfc3339(),
        "2026-02-01T14:00:00+00:00"
    );
}

/// Regression: a TZID the IANA database does not know
/// (misconfigured server, custom VTIMEZONE the client does
/// not parse) must not panic. The event is silently
/// dropped so the agent does not surface a fabricated
/// timestamp — the operator can spot the bad TZID in the
/// structured logs.
#[test]
fn parse_vevent_drops_unknown_tzid_without_panic() {
    let ical = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:bad-tzid\r\nDTSTAMP:20260101T120000Z\r\nDTSTART;TZID=Not/A/Real_Zone:20260201T140000\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let result = parse_vevent(ical, "x");
    assert!(
        result.is_err(),
        "unknown TZID must cause the VEVENT to be reported as missing DTSTART; got: {result:?}"
    );
}

#[test]
fn parse_vevent_handles_unfolding() {
    // RFC 5545 §3.1 line folding: a CR-LF followed by a
    // single space (or tab) is part of the previous line.
    let ical = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:fold-1\r\nDTSTAMP:20260101T120000Z\r\nDTSTART:20260201T140000Z\r\nSUMMARY:long\r\n  title continues here\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = parse_vevent(ical, "x").expect("parse");
    assert_eq!(event.summary, "long title continues here");
}

/// Regression: real-world CalDAV servers (Google Calendar
/// subscription exports, some Nextcloud / Radicale
/// configurations) emit `\n` instead of the canonical
/// `\r\n` line terminator. The unfolder must still collapse
/// folded continuations — without the fix, the LF-only
/// input left continuation lines separate, and a line with
/// no `:` panicked the old line scanner at runtime.
#[test]
fn parse_vevent_handles_lf_only_line_endings_with_folded_continuation() {
    let ical = "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nUID:lf-1\nDTSTAMP:20260101T120000Z\nDTSTART:20260201T140000Z\nSUMMARY:long\n  title continues here\nEND:VEVENT\nEND:VCALENDAR\n";
    let event = parse_vevent(ical, "x").expect("parse");
    assert_eq!(event.summary, "long title continues here");
}

/// Regression: Nextcloud / SabreDAV wrap the iCalendar
/// payload inside `<C:calendar-data>…</C:calendar-data>`,
/// leaving the LF byte as-is but encoding the CR byte as
/// the XML numeric character reference `&#13;` (XML 1.0
/// element-content parsing does not normalise bare CR).
/// Each physical line of the iCalendar body therefore
/// ends with the literal 5-character string `&#13;`. The
/// pre-fix `unfold` only stripped a trailing `\r`, so the
/// `BEGIN:VEVENT&#13;` line did not parse as a component
/// and every event was filtered out (`vevent_blocks=0`
/// in production logs).
#[test]
fn parse_vevent_strips_xml_cr_entity_after_each_line() {
    // The exact shape Nextcloud 33 emits: every iCalendar
    // line ends with `&#13;`, lines are LF-separated.
    let ical = "BEGIN:VCALENDAR&#13;\nVERSION:2.0&#13;\nPRODID:-//Nextcloud//EN&#13;\nBEGIN:VEVENT&#13;\nUID:cr-entity-1&#13;\nDTSTAMP:20260101T120000Z&#13;\nDTSTART:20260201T140000Z&#13;\nDTEND:20260201T150000Z&#13;\nSUMMARY:RDV Nextcloud&#13;\nEND:VEVENT&#13;\nEND:VCALENDAR&#13;\n";
    let event = parse_vevent(ical, "x").expect("parse");
    assert_eq!(event.uid, "cr-entity-1");
    assert_eq!(event.summary, "RDV Nextcloud");
}

/// Same regression, hex variant (`&#xD;`) and mixed
/// artefacts: one line ends with `&#xD;\r`, the next with
/// `&#13;` alone. The `strip_line_terminator_artifacts`
/// helper loops until no suffix matches.
#[test]
fn parse_vevent_strips_mixed_cr_entity_and_crlf() {
    let ical = "BEGIN:VCALENDAR&#xD;\nBEGIN:VEVENT&#xD;\r\nUID:mix-1&#xD;\nDTSTAMP:20260101T120000Z&#xD;\nDTSTART:20260201T140000Z&#xD;\nSUMMARY:mix&#13;\nEND:VEVENT&#xD;\nEND:VCALENDAR&#13;\n";
    let event = parse_vevent(ical, "x").expect("parse");
    assert_eq!(event.uid, "mix-1");
    assert_eq!(event.summary, "mix");
}

/// Regression: the exact panic observed in production —
/// a `DESCRIPTION` whose value is a long URL that RFC 5545
/// §3.1 folds across two LF-terminated lines. The
/// continuation line (" b.fr/...") carries no `:`, so
/// before the fix the parser panicked on the out-of-bounds
/// slice index.
/// The fix merges the continuation back into the value so
/// the property is recovered as one string.
#[test]
fn parse_vevent_recovers_lf_folded_description_with_url() {
    // Reproduces the exact crash shape from the field
    // log: a Google Calendar subscription event with a
    // DESCRIPTION value that RFC 5545 §3.1 breaks across
    // two LF terminators. The second line starts with a
    // single space (RFC 5545 §3.1 continuation marker)
    // and carries the rest of the URL plus the literal
    // `\n` escape (iCalendar TEXT escape for a newline
    // within the value) followed by "Via Doctolib".
    let ical = "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nUID:fold-url\nDTSTAMP:20260101T120000Z\nDTSTART:20260201T140000Z\nSUMMARY:RDV\nDESCRIPTION:https://example.docs.b.fr/guest_access/89M44Deg?anonymous_origin=\n ics_attachment\\n\\nVia Doctolib&#13;\nEND:VEVENT\nEND:VCALENDAR\n";
    let event = parse_vevent(ical, "x").expect("parse");
    let desc = event.description.expect("description present");
    // The URL and the "Via Doctolib" label must round-trip
    // into a single description, joined by the
    // continuation rule (one leading space stripped per
    // RFC 5545 §3.1).
    assert!(
        desc.contains("example.docs.b.fr/guest_access/89M44Deg"),
        "description should contain the folded URL; got: {desc}"
    );
    assert!(
        desc.contains("Via Doctolib"),
        "description should contain the trailing label; got: {desc}"
    );
}

/// Defensive guard: a content line with no `:` (a stray
/// continuation fragment, a malformed property, or any other
/// edge case) must not panic — the `icalendar` parser rejects
/// the body and `parse_vevent` surfaces a clean error.
#[test]
fn parse_vevent_malformed_line_is_error_not_panic() {
    let ical = "BEGIN:VCALENDAR\nBEGIN:VEVENT\norphan continuation line\nUID:x\nDTSTAMP:20260101T120000Z\nDTSTART:20260201T140000Z\nEND:VEVENT\nEND:VCALENDAR\n";
    let result = parse_vevent(ical, "x");
    assert!(
        result.is_err(),
        "malformed body must be an error, got: {result:?}"
    );
}

#[test]
fn parse_vevent_missing_uid_is_error() {
    let ical = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nDTSTAMP:20260101T120000Z\r\nDTSTART:20260201T140000Z\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let err = parse_vevent(ical, "x").unwrap_err();
    assert!(matches!(err, AgentError::AgentFailed(_)));
}

/// Regression: a realistic Nextcloud / SabreDAV
/// `REPORT calendar-query` multistatus body must yield
/// one `VEVENT` per `<D:response>`, with the iCalendar
/// payload extracted **case-preserved**. The earlier
/// implementation sliced the lowercased XML chunk, which
/// silently produced an empty list because the iCalendar
/// parser matches `BEGIN:` / `END:` case-sensitively.
#[test]
fn extract_events_from_multistatus_parses_nextcloud_response() {
    let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:response>
    <D:href>/remote.php/dav/calendars/alice/personal/abc-123.ics</D:href>
    <D:propstat>
      <D:prop>
        <D:getetag>"abc123"</D:getetag>
        <C:calendar-data>BEGIN:VCALENDAR
VERSION:2.0
PRODID:-//Nextcloud//EN
BEGIN:VEVENT
UID:abc-123
DTSTAMP:20260101T120000Z
DTSTART:20261010T100000Z
DTEND:20261010T110000Z
SUMMARY:Réunion d'équipe
LOCATION:Salle A
DESCRIPTION:Point hebdo
END:VEVENT
END:VCALENDAR
</C:calendar-data>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>
"#;
    let calendar_url = Url::parse(PRINCIPAL).unwrap();
    let events = extract_events_from_multistatus(xml, &calendar_url).unwrap();
    assert_eq!(events.len(), 1, "one VEVENT expected; got: {events:?}");
    let event = &events[0];
    assert_eq!(event.uid, "abc-123");
    // The summary carries accented characters; the test
    // guards against any accidental lowercasing of the
    // extracted iCalendar payload (the regression).
    assert_eq!(event.summary, "Réunion d'équipe");
    assert_eq!(event.location.as_deref(), Some("Salle A"));
    assert_eq!(event.description.as_deref(), Some("Point hebdo"));
    assert!(event.dt_start.to_rfc3339().contains("2026-10-10T10:00:00"));
    assert_eq!(
        event.dt_end.expect("dtend").to_rfc3339(),
        "2026-10-10T11:00:00+00:00"
    );
    // The href is absolute, resolved against the principal
    // (the calendar collection the user picked during
    // setup).
    assert!(event.href.ends_with("/abc-123.ics"), "href: {}", event.href);
}

/// Regression: a single `<C:calendar-data>` blob that
/// carries several `VEVENT` blocks (the server expanded a
/// recurring event via `<C:expand>`) must yield one
/// `Event` per block. The parser walks the whole
/// `VCALENDAR` and surfaces every `VEVENT` sibling.
#[test]
fn extract_events_from_multistatus_handles_expanded_recurrence() {
    let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:response>
    <D:href>/calendars/alice/work/recur.ics</D:href>
    <D:propstat>
      <D:prop>
        <C:calendar-data>BEGIN:VCALENDAR
VERSION:2.0
PRODID:-//SabreDAV//EN
BEGIN:VEVENT
UID:recur-1
RECURRENCE-ID:20261010T100000Z
DTSTAMP:20260101T120000Z
DTSTART:20261010T100000Z
DTEND:20261010T110000Z
SUMMARY:Stand-up (overridden)
END:VEVENT
BEGIN:VEVENT
UID:recur-1
RECURRENCE-ID:20261011T100000Z
DTSTAMP:20260101T120000Z
DTSTART:20261011T100000Z
DTEND:20261011T110000Z
SUMMARY:Stand-up
END:VEVENT
END:VCALENDAR
</C:calendar-data>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>
"#;
    let calendar_url = Url::parse(PRINCIPAL).unwrap();
    let events = extract_events_from_multistatus(xml, &calendar_url).unwrap();
    assert_eq!(events.len(), 2, "two VEVENTs expected; got: {events:?}");
    assert_eq!(events[0].uid, "recur-1");
    assert_eq!(events[0].summary, "Stand-up (overridden)");
    assert_eq!(events[1].uid, "recur-1");
    assert_eq!(events[1].summary, "Stand-up");
    assert!(events[1].dt_start.to_rfc3339().contains("2026-10-11"));
}

/// Negative path: a multistatus with **no** `<C:calendar-data>`
/// (the server answered "no matching events") must yield
/// an empty `Vec`, not an error. The agent surfaces an
/// empty list to the LLM, which is the correct semantic.
#[test]
fn extract_events_from_multistatus_empty_response_is_ok() {
    let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:response>
    <D:href>/calendars/alice/work/missing.ics</D:href>
    <D:propstat>
      <D:prop/>
      <D:status>HTTP/1.1 404 Not Found</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>
"#;
    let calendar_url = Url::parse(PRINCIPAL).unwrap();
    let events = extract_events_from_multistatus(xml, &calendar_url).unwrap();
    assert!(events.is_empty());
}

#[test]
fn basic_auth_header_value() {
    use base64::Engine;
    let auth = BasicAuth {
        username: "alice".into(),
        password: "s3cr3t".into(),
    };
    // The header value is the base64 of "alice:s3cr3t".
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(b"alice:s3cr3t")
    );
    assert_eq!(auth.header_value(), expected);
}

/// Positive test — locks the v1.1 write surface: the
/// `CalDavClient` exposes exactly one `update()` and one
/// `delete()` method, and the `DELETE` verb is emitted only
/// inside `delete()` (a second emission site would be the
/// wire-side mistake this tripwire exists to catch). The
/// check inspects the module's source lines outside of
/// `#[cfg(test)]` blocks so the tripwire's own comments /
/// `include_str!` references do not match themselves.
#[test]
fn caldav_client_exposes_exactly_one_update_and_one_delete() {
    let src = include_str!("mod.rs");
    // Strip `#[cfg(test)] mod tests { ... }` so the
    // tripwire's own documentation / test fixtures do
    // not match. We use a simple bracket-counter: skip
    // lines inside any `mod tests` block under
    // `#[cfg(test)]`.
    let mut in_tests = false;
    let mut depth: i32 = 0;
    let mut updates = 0usize;
    let mut deletes = 0usize;
    let mut delete_verb_emissions = 0usize;
    for line in src.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#[cfg(test)]") {
            in_tests = true;
            depth = 1;
            continue;
        }
        if in_tests {
            // Track brace depth so we exit when the
            // `mod tests {` block closes.
            depth += line.matches('{').count() as i32;
            depth -= line.matches('}').count() as i32;
            if depth <= 0 {
                in_tests = false;
                depth = 0;
            }
            continue;
        }
        if trimmed.starts_with("pub async fn update") {
            updates += 1;
        }
        if trimmed.starts_with("pub async fn delete") {
            deletes += 1;
        }
        if line.contains("reqwest::Method::DELETE") {
            delete_verb_emissions += 1;
        }
    }
    assert_eq!(updates, 1, "exactly one `update()` method expected");
    assert_eq!(deletes, 1, "exactly one `delete()` method expected");
    assert_eq!(
        delete_verb_emissions, 1,
        "the DELETE verb must be emitted only inside `delete()`"
    );
}

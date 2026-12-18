//! `secret_scan` — the high-confidence credential marker scan shared
//! by the project-memory agents and the server-side memory surfaces
//! (PM2 digest writer, X5 browser detail/edit/export — plan
//! 1797586592010 §3.2).
//!
//! Deliberately NOT behind an agent feature gate: the scan is a pure
//! privacy guard (AGENTS.md §6 — "never ship a password through an
//! error path"), and the server-side digest / browser paths need it
//! under every feature set. The check is prefix / marker based (not
//! entropy based) so legitimate prose is never a false positive; the
//! returned label names the detector, never the matched value.

/// High-confidence secret markers. A memory write whose content
/// contains any of these is **rejected** — the redaction scan is the
/// guard against storing an API key / token in project memory (plan
/// §2.2 PM1: "storing an API key in project memory is the number-one
/// risk").
pub const SECRET_MARKERS: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "sk-",
    "AKIA",
    "ASIA",
    "xoxb-",
    "xoxa-",
    "xoxp-",
    "xoxr-",
    "xoxs-",
    "ya29.",
];

/// Scan `content` for a high-confidence secret. Returns a short label
/// naming the detector when one matches, `None` otherwise. The label
/// is safe to surface to the user / LLM — it never contains the
/// matched secret.
pub fn detect_secret_kind(content: &str) -> Option<&'static str> {
    if content.contains("-----BEGIN") && content.contains("PRIVATE KEY-----") {
        return Some("a PEM private key block");
    }
    for marker in SECRET_MARKERS {
        if content.contains(marker) {
            return Some("a known token prefix");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_token_prefixes() {
        for (content, expected) in [
            (
                "token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ",
                "a known token prefix",
            ),
            ("key sk-ant-0000000000000000000000", "a known token prefix"),
            ("aws AKIAIOSFODNN7EXAMPLE here", "a known token prefix"),
            (
                "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNza\n-----END OPENSSH PRIVATE KEY-----",
                "a PEM private key block",
            ),
        ] {
            assert_eq!(detect_secret_kind(content), Some(expected), "{content}");
        }
    }

    #[test]
    fn clean_prose_is_never_a_false_positive() {
        for content in [
            "The deploy runs `make run-cuda` on the GPU box.",
            "Askia was the historical spelling; we use asknow now.",
            "The risk is a masked value in the status line.",
            "",
        ] {
            assert_eq!(detect_secret_kind(content), None, "{content}");
        }
    }
}

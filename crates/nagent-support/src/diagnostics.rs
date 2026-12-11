//! Pure parser extracting structured `file:line:col` diagnostics from
//! compiler/test output (plan 1797854520000 phase 1, H1). Input is
//! untrusted command output, so this is pure string parsing — no
//! evaluation, no I/O; the caller keeps fence-wrapping the raw text
//! for the LLM unchanged (AGENTS.md §6). Recognised shapes, in
//! order: rustc/cargo (`--> path:line:col` after an `error[…]` /
//! `warning` line, plus the direct `path:line:col: error:` form),
//! gcc/clang (`path:line:col: error:`), tsc/eslint
//! (`path(line,col): error TS…`), Go (`path:line:col: message`),
//! pytest / generic (`path:line: message`).

use serde::Serialize;

/// Cap on the number of diagnostics extracted from one output.
pub const MAX_DIAGNOSTICS: usize = 200;
/// Cap on the stored message length (chars, char-boundary safe).
pub const MAX_MESSAGE_CHARS: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// `rustc` | `gcc`/`clang` | `tsc`/`eslint` | `go` | `generic`.
    pub tool: &'static str,
    pub file: String,
    pub line: u32,
    pub col: u32,
    /// `error` | `warning` | `info`.
    pub severity: &'static str,
    pub message: String,
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// Split `path:line:col` / `path:line` prefixes. Returns
/// `(file, line, col, rest)`; `col` is 0 when absent.
fn split_location(s: &str) -> Option<(&str, u32, u32, &str)> {
    let (file, rest) = s.split_once(':')?;
    if file.is_empty() || file.contains(' ') {
        return None;
    }
    let mut parts = rest.splitn(3, ':');
    let line: u32 = parts.next()?.parse().ok()?;
    let second = parts.next()?;
    // `line:col: msg` when the middle segment is numeric; `line:col`
    // (rustc arrow) and `line: msg` otherwise.
    match parts.next() {
        Some(msg) => {
            if let Ok(col) = second.parse::<u32>() {
                return Some((file, line, col, msg.trim_start()));
            }
            Some((file, line, 0, second.trim_start()))
        }
        None => {
            if let Ok(col) = second.parse::<u32>() {
                Some((file, line, col, ""))
            } else {
                Some((file, line, 0, second.trim_start()))
            }
        }
    }
}

/// Extract diagnostics from combined stdout+stderr text. Capped at
/// [`MAX_DIAGNOSTICS`]; each message capped at [`MAX_MESSAGE_CHARS`].
pub fn extract_diagnostics(text: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    // Severity carried by the last `error` / `warning` header line
    // (rustc prints the message first, the `--> file:line:col`
    // arrow on the following line).
    let mut pending_severity: Option<&'static str> = None;
    for raw in text.lines() {
        if out.len() >= MAX_DIAGNOSTICS {
            break;
        }
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(sev) = line
            .strip_prefix("error")
            .map(|_| "error")
            .or_else(|| line.strip_prefix("warning").map(|_| "warning"))
        {
            pending_severity = Some(sev);
        }
        // rustc arrow form: `  --> src/main.rs:42:5`
        if let Some(arrow) = line.strip_prefix("-->") {
            let arrow = arrow.trim();
            if let Some((file, ln, col, _)) = split_location(arrow) {
                out.push(Diagnostic {
                    tool: "rustc",
                    file: file.to_string(),
                    line: ln,
                    col,
                    severity: pending_severity.unwrap_or("error"),
                    message: truncate_chars(line, MAX_MESSAGE_CHARS),
                });
                continue;
            }
        }
        // tsc / eslint: `src/app.ts(12,5): error TS2322: ...`
        if let Some((file, rest)) = line.split_once("): ")
            && let Some((prefix, pos)) = file.rsplit_once('(')
        {
            let (ln, col) = pos.split_once(',').unwrap_or((pos, "0"));
            if let (Ok(ln), Ok(col)) = (ln.parse::<u32>(), col.trim().parse::<u32>()) {
                let sev = if rest.starts_with("error") {
                    "error"
                } else if rest.starts_with("warning") {
                    "warning"
                } else {
                    "info"
                };
                out.push(Diagnostic {
                    tool: "tsc",
                    file: prefix.to_string(),
                    line: ln,
                    col,
                    severity: sev,
                    message: truncate_chars(rest, MAX_MESSAGE_CHARS),
                });
                continue;
            }
        }
        // gcc/clang, direct rustc, Go: `path:line:col: severity: msg`
        if let Some((file, ln, col, msg)) = split_location(line) {
            let lower = msg.to_ascii_lowercase();
            let (tool, severity) = if lower.starts_with("error") || lower.starts_with("fatal error")
            {
                ("gcc", "error")
            } else if lower.starts_with("warning") {
                ("gcc", "warning")
            } else if lower.contains("undefined:") || lower.contains("syntax error") {
                ("go", "error")
            } else if col > 0 {
                ("go", "info")
            } else {
                ("generic", "info")
            };
            out.push(Diagnostic {
                tool,
                file: file.to_string(),
                line: ln,
                col,
                severity,
                message: truncate_chars(msg, MAX_MESSAGE_CHARS),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rustc_arrow_form() {
        let text = "error[E0308]: mismatched types\n  --> src/main.rs:42:5\n   |\nhelp: try\nwarning: unused variable\n  --> src/lib.rs:7:9\n";
        let d = extract_diagnostics(text);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].tool, "rustc");
        assert_eq!(d[0].file, "src/main.rs");
        assert_eq!((d[0].line, d[0].col), (42, 5));
        assert_eq!(d[0].severity, "error");
        assert_eq!(d[1].severity, "warning");
        assert_eq!(d[1].file, "src/lib.rs");
    }

    #[test]
    fn parses_gcc_and_direct_rustc() {
        let text = "main.c:10:3: error: expected ';' before '}' token\ncrates/x/src/lib.rs:3:1: warning: unused import\n";
        let d = extract_diagnostics(text);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].tool, "gcc");
        assert_eq!(d[0].severity, "error");
        assert_eq!((d[0].line, d[0].col), (10, 3));
        assert!(d[0].message.contains("expected ';'"));
        assert_eq!(d[1].severity, "warning");
    }

    #[test]
    fn parses_tsc_form() {
        let text =
            "src/app.ts(12,5): error TS2322: Type 'string' is not assignable to type 'number'.\n";
        let d = extract_diagnostics(text);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].tool, "tsc");
        assert_eq!(d[0].file, "src/app.ts");
        assert_eq!((d[0].line, d[0].col), (12, 5));
        assert_eq!(d[0].severity, "error");
        assert!(d[0].message.contains("TS2322"));
    }

    #[test]
    fn parses_go_and_generic_pytest() {
        let text = "./cmd/main.go:10:2: undefined: foo\ntests/test_x.py:12: AssertionError: assert 1 == 2\n";
        let d = extract_diagnostics(text);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].tool, "go");
        assert_eq!(d[0].severity, "error");
        assert_eq!(d[1].tool, "generic");
        assert_eq!((d[1].line, d[1].col), (12, 0));
    }

    #[test]
    fn ignores_plain_lines_and_caps() {
        let text =
            "hello world\nno location here\n".repeat(500) + &"a.rs:1:1: error: x\n".repeat(500);
        let d = extract_diagnostics(&text);
        assert_eq!(d.len(), MAX_DIAGNOSTICS);
    }

    #[test]
    fn truncates_long_messages() {
        let msg = "x".repeat(1000);
        let text = format!("a.rs:1:1: error: {msg}\n");
        let d = extract_diagnostics(&text);
        assert_eq!(d[0].message.chars().count(), MAX_MESSAGE_CHARS);
    }
}

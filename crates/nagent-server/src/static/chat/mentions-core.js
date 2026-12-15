export const MENTION_KINDS = [
  { kind: "file", label: "@file:", hint: "Attach a file from the sandbox" },
  { kind: "folder", label: "@folder:", hint: "Attach a folder from the sandbox" },
  { kind: "url", label: "@url:", hint: "Attach a web page" },
  { kind: "diff", label: "@diff", hint: "Attach the current diff" },
  { kind: "doc", label: "@doc:", hint: "Attach an uploaded document by id" },
];

const KINDS_WITH_REF = new Set(["file", "folder", "url", "doc"]);
const TOKEN_STOP_RE = /[\s"'`)\]}>]/;
const TRAILING_PUNCT_RE = /[.,;:!?]+$/;

export function parseMentions(text) {
  const src = String(text || "");
  const out = [];
  const re = /(^|\s)@([a-z]+)/gi;
  let m;
  while ((m = re.exec(src)) !== null) {
    const kind = m[2].toLowerCase();
    const tokenStart = m.index + m[1].length;
    const afterKind = tokenStart + 1 + m[2].length;
    if (KINDS_WITH_REF.has(kind)) {
      if (src[afterKind] !== ":") continue;
      let k = afterKind + 1;
      while (k < src.length && !TOKEN_STOP_RE.test(src[k])) k += 1;
      const raw = src.slice(afterKind + 1, k);
      const reference = raw.replace(TRAILING_PUNCT_RE, "");
      if (!reference) continue;
      out.push({
        kind,
        reference,
        start: tokenStart,
        end: afterKind + 1 + reference.length,
      });
    } else if (kind === "diff") {
      const next = src[afterKind];
      const standalone = next === undefined
        || /\s/.test(next)
        || "\"'`),]};,;:!?".includes(next)
        || (next === "." && !/[a-zA-Z]/.test(src[afterKind + 1] || ""));
      if (!standalone) continue;
      out.push({ kind: "diff", reference: "", start: tokenStart, end: afterKind });
    }
  }
  return out;
}

export function stripMention(text, mention) {
  const before = text.slice(0, mention.start);
  let after = text.slice(mention.end);
  if (before.endsWith(" ") && after.startsWith(" ")) after = after.slice(1);
  return before + after;
}

export function currentMentionToken(input) {
  const value = input.value;
  const caret = input.selectionStart != null ? input.selectionStart : value.length;
  const before = value.slice(0, caret);
  const m = before.match(/(^|\s)@([a-z]*)$/i);
  if (!m) return null;
  const atPos = caret - m[2].length - 1;
  return { token: m[2].toLowerCase(), start: atPos };
}
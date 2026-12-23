import { hasHiddenCharacters } from "@/features/links/text";
import { strings } from "@/i18n";
import { LIMITS } from "@/ipc/generated/contract";

const utf8Encoder = new TextEncoder();

// Match Rust's whitespace trimming without stripping U+FEFF (BOM), which JS String.prototype.trim
// and /\s/ treat as whitespace but the main process rejects as an invisible formatting character.
const EDGE_WHITESPACE =
  /^[ \t\n\r\v\f\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+|[ \t\n\r\v\f\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+$/g;

export function trimLinkUri(uri: string): string {
  return uri.replace(EDGE_WHITESPACE, "");
}

function hasWhitespace(text: string): boolean {
  for (const ch of text) {
    if (ch !== "\ufeff" && /\s/.test(ch)) {
      return true;
    }
  }
  return false;
}

export function validateLinkUri(uri: string): string | null {
  const trimmed = trimLinkUri(uri);
  if (!trimmed) {
    return strings.links.uriError;
  }
  if (utf8Encoder.encode(trimmed).length > LIMITS.maxUriBytes) {
    return strings.links.uriTooLong;
  }
  if (hasWhitespace(trimmed)) {
    return strings.links.uriError;
  }
  if (hasHiddenCharacters(trimmed)) {
    return strings.links.uriHiddenChars;
  }
  const colon = trimmed.indexOf(":");
  if (colon === -1) {
    return strings.links.uriError;
  }
  const scheme = trimmed.slice(0, colon).replace(/[A-Z]/g, (c) => c.toLowerCase());
  const rest = trimmed.slice(colon + 1);
  if (scheme === "http" || scheme === "https") {
    if (!rest.startsWith("//")) {
      return strings.links.uriError;
    }
    const afterSlashes = rest.slice(2);
    const host = afterSlashes.split(/[/?#]/, 1)[0] ?? "";
    if (!host) {
      return strings.links.uriEmptyHost;
    }
    return null;
  }
  if (scheme === "mailto") {
    if (!rest) {
      return strings.links.uriEmptyRecipient;
    }
    return null;
  }
  return strings.links.uriError;
}

export function validateLinkPage(pageStr: string, pageCount: number): string | null {
  if (pageStr !== pageStr.trim()) {
    return strings.links.pageNumberError(pageCount);
  }
  const num = parseInt(pageStr, 10);
  if (isNaN(num) || num < 1 || num > pageCount || String(num) !== pageStr) {
    return strings.links.pageNumberError(pageCount);
  }
  return null;
}

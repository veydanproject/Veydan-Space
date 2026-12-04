// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The links a note's text holds to one of its attachments. Deleting the file by hand takes
// them out of the text first: a link in the text wins over a deletion from another device in
// the sync of notes, so one left behind would bring the file back. Mirrors what Rust accepts
// as a reference (crates/notes/src/attachments.rs `body_references`): the name raw, as
// `encodeURIComponent`, and in the app's own encoding that also encodes ( ) '.

const BOUNDARY = new Set([')', ' ', '"', "'", '\n', '>', ']', '\t', '\r']);

function appEncode(name: string): string {
  return encodeURIComponent(name).replace(/[()']/g, (ch) => `%${ch.charCodeAt(0).toString(16).toUpperCase()}`);
}

function safeDecode(s: string): string | null {
  try {
    return decodeURIComponent(s);
  } catch {
    return null;
  }
}

/**
 * The length of the target at `at` when it is `attachments/<noteId>/<name>` (an optional `./`
 * first, the name whole), else -1. `closer` is what must follow the name: `>` inside `<…>`,
 * any link boundary in a bare destination.
 */
function targetAt(text: string, at: number, noteId: string, name: string, closer: '>' | null): number {
  let p = at;
  if (text.startsWith('./', p)) p += 2;
  const prefix = `attachments/${noteId}/`;
  if (!text.startsWith(prefix, p)) return -1;
  p += prefix.length;
  const ok = (end: number) => (closer ? text[end] === closer : end >= text.length || BOUNDARY.has(text[end]));
  const forms = [...new Set([name, encodeURIComponent(name), appEncode(name)])].sort((a, b) => b.length - a.length);
  for (const f of forms) {
    if (text.startsWith(f, p) && ok(p + f.length)) return p + f.length - at;
  }
  // Another spelling of the same name (lower-case hex, an escaped character).
  let end = p;
  while (end < text.length && (closer ? text[end] !== closer : !BOUNDARY.has(text[end])) && text[end] !== '\n') end++;
  if (!closer || text[end] === closer) {
    const decoded = safeDecode(text.slice(p, end));
    if (decoded === name) return end - at;
  }
  return -1;
}

interface Hit {
  /** First character of the construct (`!` or `[` or `<img`) and the end after it. */
  start: number;
  end: number;
  image: boolean;
  /** Link text, put in place of a link. */
  label: string;
}

/** `[label](target "title")` whose `](` is at `mid`; the hit, or null. */
function markdownHit(text: string, mid: number, noteId: string, name: string): Hit | null {
  let p = mid + 2;
  while (text[p] === ' ' || text[p] === '\t') p++;
  let len: number;
  if (text[p] === '<') {
    len = targetAt(text, p + 1, noteId, name, '>');
    if (len < 0) return null;
    p += 1 + len + 1;
  } else {
    len = targetAt(text, p, noteId, name, null);
    if (len < 0) return null;
    p += len;
  }
  // An optional title, then the closing parenthesis.
  while (text[p] === ' ' || text[p] === '\t') p++;
  const open = text[p];
  if (open === '"' || open === "'" || open === '(') {
    const close = open === '(' ? ')' : open;
    const e = text.indexOf(close, p + 1);
    if (e < 0) return null;
    p = e + 1;
    while (text[p] === ' ' || text[p] === '\t') p++;
  }
  if (text[p] !== ')') return null;
  // The label: back from `]` to its `[`, brackets balanced.
  let depth = 0;
  let i = mid;
  for (; i >= 0; i--) {
    const c = text[i];
    if (c === '\\' ) continue;
    if (c === ']' && text[i - 1] !== '\\') depth++;
    else if (c === '[' && text[i - 1] !== '\\') {
      depth--;
      if (depth === 0) break;
    }
    if (text[i] === '\n' && text[i + 1] === '\n') return null;
  }
  if (i < 0) return null;
  const image = text[i - 1] === '!';
  return { start: image ? i - 1 : i, end: p + 1, image, label: text.slice(i + 1, mid) };
}

const unescapeAttr = (s: string) =>
  s.replaceAll('&quot;', '"').replaceAll('&#39;', "'").replaceAll('&lt;', '<').replaceAll('&gt;', '>').replaceAll('&amp;', '&');

/** An HTML `<img … src="target" …>` for the attachment (the editor writes one for a resized picture). */
function htmlHits(text: string, noteId: string, name: string): Hit[] {
  const hits: Hit[] = [];
  const re = /<img\b[^>]*>/gi;
  for (let m = re.exec(text); m; m = re.exec(text)) {
    const src = /\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)')/i.exec(m[0]);
    const value = src ? unescapeAttr(src[1] ?? src[2] ?? '') : null;
    if (value === null) continue;
    if (targetAt(value, 0, noteId, name, null) === value.length) {
      hits.push({ start: m.index, end: m.index + m[0].length, image: true, label: '' });
    }
  }
  return hits;
}

/** Whether the text links the attachment (a link, an image, an `<img>`). */
export function hasAttachmentLink(text: string, noteId: string, name: string): boolean {
  return findHits(text, noteId, name).length > 0;
}

function findHits(text: string, noteId: string, name: string): Hit[] {
  const hits: Hit[] = [];
  let from = 0;
  for (;;) {
    const mid = text.indexOf('](', from);
    if (mid < 0) break;
    const h = markdownHit(text, mid, noteId, name);
    if (h) hits.push(h);
    from = mid + 2;
  }
  hits.push(...htmlHits(text, noteId, name));
  hits.sort((a, b) => a.start - b.start);
  // A hit inside another one (an image in a link's text) goes with the outer one.
  return hits.filter((h, i) => !hits.some((o, j) => j !== i && o.start <= h.start && o.end >= h.end && (o.start < h.start || o.end > h.end)));
}

/**
 * The text without the links to the attachment `name` of note `noteId`: every Markdown image
 * and link (and `<img>`) whose target is `attachments/<noteId>/<name>`, the name whole. An image
 * alone on its line takes the line; a link in a sentence stays as its text. Other names and
 * other notes' attachments are left.
 */
export function stripAttachmentLinks(text: string, noteId: string, name: string): string {
  const hits = findHits(text, noteId, name);
  if (hits.length === 0) return text;
  let out = text;
  for (const h of [...hits].reverse()) {
    let { start, end } = h;
    if (!h.image && h.label !== undefined && text[start] === '[') {
      out = out.slice(0, start) + h.label + out.slice(end);
      continue;
    }
    // An image (or `<img>`): alone on its line, the line goes with it.
    let ls = start;
    while (ls > 0 && (out[ls - 1] === ' ' || out[ls - 1] === '\t')) ls--;
    let le = end;
    while (le < out.length && (out[le] === ' ' || out[le] === '\t')) le++;
    const lineStart = ls === 0 || out[ls - 1] === '\n';
    const lineEnd = le >= out.length || out[le] === '\n' || (out[le] === '\r' && out[le + 1] === '\n');
    if (lineStart && lineEnd) {
      let a = ls;
      let b = le;
      if (out[b] === '\r') b++;
      if (out[b] === '\n') b++;
      else if (a > 0) a--; // the last line: take the newline before it instead
      // Two blank lines would meet: drop one.
      const before = out.slice(0, a);
      const after = out.slice(b);
      if (before.endsWith('\n\n') && after.startsWith('\n')) {
        out = before + after.slice(1);
      } else {
        out = before + after;
      }
    } else {
      out = out.slice(0, start) + out.slice(end);
    }
  }
  return out;
}

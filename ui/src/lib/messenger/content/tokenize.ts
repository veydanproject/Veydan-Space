// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Splits message text into plain parts and links. The scheme alone says
// what a link is: `veydan://` leads inside, `http(s)://` leads outside,
// anything else is text. The result is rendered as text nodes, anchors
// and cards; nothing is ever inserted as HTML.
//
// Only what a link looks like is decided here. What an internal link
// means is decided by the runtime (`messengerApi.links.inspect`).

import { highlightRanges } from '../shared/search';
import type { ExternalUrl, InternalLinkText, LinkSegment, Segment } from './types';

const MAX_LINK_LEN = 2048;

// One pass, alternatives in one expression: parts never overlap, and
// whichever scheme comes first takes everything up to the next space.
const LINK_RE = /(veydan:\/\/[^\s<>"'`]+)|(https?:\/\/[^\s<>"'`]+)|((?:nostr:)?npub1[02-9ac-hj-np-z]{58})/g;

const WORD_CHAR = /[\p{L}\p{N}_]/u;

/** Trailing punctuation belongs to the sentence, not to the link. */
function trimTail(link: string): string {
  let s = link;
  for (;;) {
    const cut = s.replace(/[.,;:!?\]}»…]+$/, '');
    // A bracket closes the link only if the link opened it.
    const next = cut.endsWith(')') && count(cut, ')') > count(cut, '(') ? cut.slice(0, -1) : cut;
    if (next === s) return s;
    s = next;
  }
}

function count(s: string, ch: string): number {
  let n = 0;
  for (const c of s) if (c === ch) n++;
  return n;
}

function external(text: string): ExternalUrl | null {
  try {
    const u = new URL(text);
    if ((u.protocol !== 'https:' && u.protocol !== 'http:') || !u.hostname) return null;
    return text as ExternalUrl;
  } catch {
    return null;
  }
}

/**
 * `highlight`: what the search of the conversation asked; the words it
 * found in the plain parts are parts of their own (`mark`). A link is not
 * taken apart for them.
 */
export function tokenize(text: string, highlight = ''): Segment[] {
  const out: Segment[] = [];
  let last = 0;
  let plain = '';
  const flush = (upTo: number) => {
    plain += text.slice(last, upTo);
    if (plain) out.push(...marked(plain, highlight));
    plain = '';
  };

  for (const m of text.matchAll(LINK_RE)) {
    const start = m.index ?? 0;
    if (start < last) continue;
    // `xhttps://…`, `1npub1…`: part of a word, not a link.
    if (start > 0 && WORD_CHAR.test(text[start - 1])) continue;

    const key = m[3];
    if (key) {
      const after = text[start + key.length];
      if (after !== undefined && WORD_CHAR.test(after)) continue;
    }
    const raw = key ?? trimTail(m[0]);
    if (raw.length > MAX_LINK_LEN) continue;

    let part: LinkSegment | null = null;
    if (m[1] || key) {
      part = { type: 'internal', text: raw, link: raw as InternalLinkText };
    } else {
      const url = external(raw);
      if (url) part = { type: 'external', text: raw, url };
    }
    if (!part) continue;

    flush(start);
    out.push(part);
    last = start + raw.length;
  }
  flush(text.length);
  return out;
}

/** A plain part, the words the search found in it apart. */
function marked(text: string, highlight: string): Segment[] {
  const ranges = highlight ? highlightRanges(text, highlight) : [];
  if (!ranges.length) return [{ type: 'text', text }];
  const out: Segment[] = [];
  let at = 0;
  for (const [from, to] of ranges) {
    if (from > at) out.push({ type: 'text', text: text.slice(at, from) });
    out.push({ type: 'mark', text: text.slice(from, to) });
    at = to;
  }
  if (at < text.length) out.push({ type: 'text', text: text.slice(at) });
  return out;
}

/** Links of a text, each once, in the order they appear. */
export function linksOf(segments: Segment[]): LinkSegment[] {
  const seen = new Set<string>();
  const out: LinkSegment[] = [];
  for (const s of segments) {
    if (s.type === 'text' || s.type === 'mark' || seen.has(s.text)) continue;
    seen.add(s.text);
    out.push(s);
  }
  return out;
}

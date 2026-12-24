// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A picture or a video of a conversation takes its file when it comes near
// what is seen, not when its message is drawn: a page of a conversation is
// fifty messages, and an album of ten is ten of them. Drawn all at once,
// every page read every file of its pictures, decoded them and asked for
// what was not on the device yet, for tiles several screens away.

/** How far past what is seen a picture is taken ahead: above and below. */
export const NEAR_MARGIN = '1200px 0px';

/** Marks the scroller whose view the pictures inside are near to (`data-near-root`); without one, the window. */
export const NEAR_ROOT = 'data-near-root';

const waiting = new WeakMap<Element, () => void>();
const byRoot = new WeakMap<Element, IntersectionObserver>();
let ofWindow: IntersectionObserver | null = null;

function came(entries: IntersectionObserverEntry[], observer: IntersectionObserver) {
  for (const entry of entries) {
    if (!entry.isIntersecting) continue;
    observer.unobserve(entry.target);
    const cb = waiting.get(entry.target);
    waiting.delete(entry.target);
    cb?.();
  }
}

function observerOf(root: Element | null): IntersectionObserver {
  if (!root) return (ofWindow ??= new IntersectionObserver(came, { rootMargin: NEAR_MARGIN }));
  let o = byRoot.get(root);
  if (!o) byRoot.set(root, (o = new IntersectionObserver(came, { root, rootMargin: NEAR_MARGIN })));
  return o;
}

/**
 * Calls `cb` once, when `el` comes near what is seen of its scroller (the
 * nearest `data-near-root` above it, else the window); at once where that
 * cannot be told (no element, no observer). The answer undoes the wait.
 */
export function whenNear(el: Element | null | undefined, cb: () => void): () => void {
  if (!el || typeof IntersectionObserver === 'undefined') { cb(); return () => {}; }
  const observer = observerOf(el.closest(`[${NEAR_ROOT}]`));
  waiting.set(el, cb);
  observer.observe(el);
  return () => { waiting.delete(el); observer.unobserve(el); };
}

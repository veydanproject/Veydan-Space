// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A picture of a conversation takes its file when it comes near what is
// seen, from a copy as large as its place, and stands at once when it is
// drawn again.

import { afterEach, describe, expect, it, vi } from 'vitest';
import bubbleSource from './MediaBubble.svelte?raw';
import albumSource from '../dm/AlbumBubble.svelte?raw';
import windowSource from '../dm/ChatWindow.svelte?raw';
import apiSource from '../api.ts?raw';
import { NEAR_MARGIN, whenNear } from './nearView';
import { KEPT_URLS, tileUrls, urlKey } from './tileUrls';

/** An element as far as `whenNear` looks at it: the scroller above it. */
const el = (root: object | null = null) => ({ closest: (sel: string) => (sel === '[data-near-root]' ? root : null) }) as unknown as Element;

class FakeObserver {
  static made: FakeObserver[] = [];
  seen = new Set<Element>();
  constructor(public cb: (entries: IntersectionObserverEntry[], o: IntersectionObserver) => void, public opts: IntersectionObserverInit = {}) { FakeObserver.made.push(this); }
  observe(e: Element) { this.seen.add(e); }
  unobserve(e: Element) { this.seen.delete(e); }
  disconnect() { this.seen.clear(); }
  /** The browser tells where `e` stands. */
  tell(e: Element, isIntersecting: boolean) { this.cb([{ target: e, isIntersecting } as IntersectionObserverEntry], this as unknown as IntersectionObserver); }
}

afterEach(() => { vi.unstubAllGlobals(); FakeObserver.made.length = 0; tileUrls.clear(); });

describe('whenNear', () => {
  it('starts at once where nearness cannot be told', () => {
    vi.stubGlobal('IntersectionObserver', undefined);
    const cb = vi.fn();
    whenNear(el(), cb)();
    expect(cb).toHaveBeenCalledOnce();
    const none = vi.fn();
    whenNear(null, none);
    expect(none).toHaveBeenCalledOnce();
  });

  it('waits for the picture to come near what is seen of its scroller, and starts once', () => {
    vi.stubGlobal('IntersectionObserver', FakeObserver);
    const scroller = {};
    const a = el(scroller), b = el(scroller);
    const onA = vi.fn(), onB = vi.fn();
    whenNear(a, onA);
    whenNear(b, onB);
    // One observer for the scroller, looking ahead of what is seen.
    expect(FakeObserver.made).toHaveLength(1);
    const o = FakeObserver.made[0];
    expect(o.opts).toEqual({ root: scroller, rootMargin: NEAR_MARGIN });
    expect(onA).not.toHaveBeenCalled();
    o.tell(a, false);
    expect(onA).not.toHaveBeenCalled();
    o.tell(a, true);
    expect(onA).toHaveBeenCalledOnce();
    expect(o.seen.has(a)).toBe(false);
    o.tell(a, true);
    expect(onA).toHaveBeenCalledOnce();
    expect(onB).not.toHaveBeenCalled();
  });

  it('forgets a picture that went before it came near', () => {
    vi.stubGlobal('IntersectionObserver', FakeObserver);
    const a = el({});
    const cb = vi.fn();
    const undo = whenNear(a, cb);
    const o = FakeObserver.made[0];
    undo();
    expect(o.seen.has(a)).toBe(false);
    o.tell(a, true);
    expect(cb).not.toHaveBeenCalled();
  });

  it('looks at the window where no scroller is marked', () => {
    vi.stubGlobal('IntersectionObserver', FakeObserver);
    whenNear(el(null), vi.fn());
    expect(FakeObserver.made[0].opts).toEqual({ rootMargin: NEAR_MARGIN });
  });
});

describe('tileUrls', () => {
  it('keeps an address for a picture alone and another for it in a tile', () => {
    tileUrls.set(urlKey('m1', false), { src: 'large', full: 'file' });
    tileUrls.set(urlKey('m1', true), { src: 'small', full: 'file' });
    expect(tileUrls.get(urlKey('m1', false))?.src).toBe('large');
    expect(tileUrls.get(urlKey('m1', true))?.src).toBe('small');
    tileUrls.drop(urlKey('m1', true));
    expect(tileUrls.get(urlKey('m1', true))).toBeNull();
    expect(tileUrls.get(urlKey('m1', false))?.full).toBe('file');
  });

  it('forgets the one asked for longest ago past its bound', () => {
    for (let i = 0; i < KEPT_URLS; i++) tileUrls.set('k' + i, { src: 's' + i, full: null });
    expect(tileUrls.get('k0')?.src).toBe('s0');
    tileUrls.set('one-more', { src: 'x', full: null });
    expect(tileUrls.size).toBe(KEPT_URLS);
    expect(tileUrls.get('k0')?.src).toBe('s0');
    expect(tileUrls.get('k1')).toBeNull();
    tileUrls.clear();
    expect(tileUrls.size).toBe(0);
  });
});

describe('a picture of a conversation', () => {
  it('reads its file and fetches it only once it is near, a file or a recording at once', () => {
    expect(bubbleSource).toMatch(/const undo = visual \? whenNear\(host, start\) : \(start\(\), \(\) => \{\}\);/);
    expect(bubbleSource).toMatch(/if \(src \|\| !media \|\| !near\) return;/);
    expect(bubbleSource.match(/bind:this=\{host\}/g)).toHaveLength(3);
    expect(windowSource).toMatch(/<div class="scroll"[^>]* data-near-root>/);
  });

  it('is shown from the smaller copy where it stands beside others', () => {
    expect(albumSource).toMatch(/<MediaBubble message=\{m\} variant="tile" fit=\{h \? 'cover' : 'natural'\} album=\{pictureIds\} small=\{row\.length > 1\} \/>/);
    expect(bubbleSource).toMatch(/await messengerApi\.media\.url\(m\.id, picture, picture && small\)/);
    expect(apiSource).toMatch(/url: \(messageId: string, display = false, tile = false\) => invoke<string \| null>\('messenger_media_url', \{ messageId, display, tile \}\)/);
  });

  it('stands at once when drawn again, and asks anew when its address answers no more', () => {
    expect(bubbleSource).toMatch(/const known = tileUrls\.get\(key\);\s*if \(known\) \{ fromFile = true; fromKept = true; fullSrc = known\.full; src = known\.src; return; \}/);
    expect(bubbleSource).toMatch(/tileUrls\.drop\(key\);\s*fromFile = false; src = null; painted = false;[\s\S]{0,160}if \(fromKept\) \{ fromKept = false; loadPreview\(\); return; \}/);
  });

  it('keeps its preview over its place until it is drawn', () => {
    expect(bubbleSource).toMatch(/onload=\{\(\) => \(painted = true\)\} onerror=\{previewBroken\} \/>[\s\S]{0,140}\{#if thumbSrc && !painted\}<img class="blur"/);
  });
});

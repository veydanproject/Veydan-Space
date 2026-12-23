// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What a picked photo becomes at the level of its sending (the owner,
// 2026-12-20): the runtime makes the smaller file as the photo is picked
// and answers its exact size; the tile says «16 MB» over «227 KB», its size
// alone when it goes as it is, and keeps the place of the second line while
// the smaller file is made.

import { describe, expect, it, vi } from 'vitest';
import { asPhotoPlan, pathsToForget, photoAskedAt, photoLabel, photoMadeAhead, photoReadAhead, type PhotoPlan } from './photoPlan';
import { PhotoPlans } from './photoPlans.svelte';
import { RETRY_AFTER, type AskPlan } from './videoPlan';
import apiSource from '../api.ts?raw';
import windowSource from '../dm/ChatWindow.svelte?raw';

const KB = 1024;
const MB = 1024 * KB;
const fmt = (n: number) => (n >= MB ? `${Math.round(n / MB)} MB` : `${Math.round(n / KB)} KB`);
const plan = (over: Partial<PhotoPlan> = {}): PhotoPlan => ({ as_is: false, size: 16 * MB, expected: 227 * KB, dim: [1280, 960], ...over });
/** The answers already given have run their `then`s (a few turns of the microtask queue, no clock). */
async function settle() {
  for (let i = 0; i < 10; i++) await Promise.resolve();
}

describe('the answer of the runtime', () => {
  it('is read as it is written', () => {
    expect(asPhotoPlan(plan())).toEqual(plan());
    expect(asPhotoPlan({ as_is: true, size: 3 * MB, expected: 3 * MB, dim: null })).toEqual({ as_is: true, size: 3 * MB, expected: 3 * MB, dim: null });
  });

  it('is no plan when it is not one: nothing, an older core, a broken answer', () => {
    for (const raw of [undefined, null, 'x', 42, {}, { as_is: true }, { as_is: 'no', size: 1, expected: 1 }, { as_is: false, size: -1, expected: 1 },
      { as_is: false, size: 1, expected: NaN }, { as_is: false, size: '1', expected: 1 }]) {
      expect(asPhotoPlan(raw), JSON.stringify(raw)).toBeNull();
    }
  });

  it('a broken `dim` is no `dim`, the rest stands', () => {
    for (const dim of [undefined, 'x', [1], [1, 2, 3], [-1, 2], ['1', 2]]) {
      expect(asPhotoPlan({ ...plan(), dim })?.dim, JSON.stringify(dim)).toBeNull();
    }
  });
});

describe('the photos asked of', () => {
  it('a still photo at SD or HD', () => {
    expect(photoAskedAt({ name: 'a.jpg' }, 'sd')).toBe('sd');
    expect(photoAskedAt({ name: 'b.HEIC' }, 'hd')).toBe('hd');
    expect(photoAskedAt({ name: 'c.png', asFile: false }, 'sd')).toBe('sd');
  });

  it('never one that goes as it is: Full, «Файл», a GIF, an SVG, a photo that goes as a file', () => {
    expect(photoAskedAt({ name: 'a.jpg' }, 'full')).toBeNull();
    expect(photoAskedAt({ name: 'a.jpg', asFile: true }, 'sd')).toBeNull();
    expect(photoAskedAt({ name: 'a.gif' }, 'sd')).toBeNull();
    expect(photoAskedAt({ name: 'a.svg' }, 'hd')).toBeNull();
    expect(photoAskedAt({ name: 'a.heic', note: 'unsupported_format' }, 'sd')).toBeNull();
  });
});

describe('the words of a picked photo', () => {
  it('say the size and the exact size of what is sent, without «≈»', () => {
    expect(photoLabel(plan(), 16 * MB, fmt)).toEqual({ size: '16 MB', to: '227 KB', line: '16 MB → 227 KB', uncompressed: false, pending: false });
  });

  it('say the size alone when it goes as it is, or what is sent is no smaller', () => {
    const alone = { size: '16 MB', to: '', line: '16 MB', uncompressed: false, pending: false };
    expect(photoLabel(plan({ as_is: true, expected: 16 * MB }), 16 * MB, fmt)).toEqual(alone);
    expect(photoLabel(plan({ expected: 16 * MB }), 16 * MB, fmt)).toEqual(alone);
    expect(photoLabel(plan({ expected: 17 * MB }), 16 * MB, fmt)).toEqual(alone);
    expect(photoLabel(plan({ expected: 0 }), 16 * MB, fmt)).toEqual(alone);
  });

  it('say the size and keep the place of what comes while the smaller file is made', () => {
    expect(photoLabel(undefined, 16 * MB, fmt)).toEqual({ size: '16 MB', to: '', line: '16 MB', uncompressed: false, pending: true });
  });

  it('say the size alone when the question failed: nothing promised, no place kept', () => {
    expect(photoLabel(null, 16 * MB, fmt)).toEqual({ size: '16 MB', to: '', line: '16 MB', uncompressed: false, pending: false });
  });

  it('a path the runtime did not read answers size 0: the size the page knows stands, never «0 B»', () => {
    expect(photoLabel(plan({ size: 0, as_is: true, expected: 0 }), 16 * MB, fmt).line).toBe('16 MB');
    expect(photoLabel(plan({ size: 0 }), 16 * MB, fmt).line).toBe('16 MB → 227 KB');
    // A channel's tray knows no size: nothing is said.
    expect(photoLabel(plan({ size: 0, expected: 0, as_is: true }), 0, fmt)).toMatchObject({ size: '', to: '', line: '' });
    expect(photoLabel(undefined, 0, fmt).line).toBe('');
  });
});

describe('the book a page reads', () => {
  it('asks a photo once for each level, and has it when the answer came; a level chosen back and forth asks nothing again', async () => {
    const ask = vi.fn(async (_path: string, quality: string) => plan({ expected: quality === 'hd' ? 900 * KB : 227 * KB }));
    const book = new PhotoPlans(ask);
    expect(book.of('/a.jpg', 'sd')).toBeUndefined();
    expect(book.of('/a.jpg', 'sd')).toBeUndefined();
    await settle();
    expect(book.of('/a.jpg', 'sd')).toEqual(plan());
    expect(book.of('/a.jpg', 'hd')).toBeUndefined();
    await settle();
    expect(book.of('/a.jpg', 'hd')?.expected).toBe(900 * KB);
    expect(book.of('/a.jpg', 'sd')?.expected).toBe(227 * KB);
    expect(ask.mock.calls).toEqual([['/a.jpg', 'sd'], ['/a.jpg', 'hd']]);
  });

  it('asks nothing for a file with no path yet', () => {
    const ask = vi.fn(async () => plan());
    expect(new PhotoPlans(ask).of('', 'sd')).toBeUndefined();
    expect(ask).not.toHaveBeenCalled();
  });

  it('several photos asked at once: each answer is kept for its own file, in whatever order they come', async () => {
    const waiting = new Map<string, (v: unknown) => void>();
    const ask = vi.fn((path: string) => new Promise<unknown>((ok) => waiting.set(path, ok)));
    const book = new PhotoPlans(ask);
    expect(book.of('/a.jpg', 'sd')).toBeUndefined();
    expect(book.of('/b.jpg', 'sd')).toBeUndefined();
    waiting.get('/b.jpg')!(plan({ expected: 300 * KB }));
    await settle();
    expect(book.of('/b.jpg', 'sd')?.expected).toBe(300 * KB);
    expect(book.of('/a.jpg', 'sd')).toBeUndefined();
    waiting.get('/a.jpg')!(plan({ expected: 100 * KB }));
    await settle();
    expect(book.of('/a.jpg', 'sd')?.expected).toBe(100 * KB);
    expect(ask).toHaveBeenCalledTimes(2);
  });

  it('a question that failed or a broken answer is `null` until it is due, then asked again', async () => {
    vi.useFakeTimers();
    try {
      const ask = vi.fn<AskPlan>().mockRejectedValueOnce(new Error('err.not_ready')).mockResolvedValueOnce({ as_is: 'x' }).mockResolvedValue(plan());
      const book = new PhotoPlans(ask);
      expect(book.of('/a.jpg', 'sd')).toBeUndefined();
      await settle();
      // Drawn again at once: no question, the size alone.
      expect(book.of('/a.jpg', 'sd')).toBeNull();
      expect(book.of('/a.jpg', 'sd')).toBeNull();
      expect(ask).toHaveBeenCalledTimes(1);
      vi.advanceTimersByTime(RETRY_AFTER);
      // Asked again: still the size alone while it runs.
      expect(book.of('/a.jpg', 'sd')).toBeNull();
      expect(book.of('/a.jpg', 'sd')).toBeNull();
      await settle();
      expect(book.of('/a.jpg', 'sd')).toBeNull();
      expect(ask).toHaveBeenCalledTimes(2);
      vi.advanceTimersByTime(RETRY_AFTER);
      expect(book.of('/a.jpg', 'sd')).toBeNull();
      await settle();
      expect(book.of('/a.jpg', 'sd')).toEqual(plan());
      expect(ask).toHaveBeenCalledTimes(3);
    } finally {
      vi.useRealTimers();
    }
  });

  it('an answer that comes after its tile left is kept quietly, for the next time the photo is picked', async () => {
    let answer: (v: unknown) => void = () => {};
    const book = new PhotoPlans(() => new Promise((ok) => (answer = ok)));
    const warn = vi.spyOn(console, 'warn');
    const error = vi.spyOn(console, 'error');
    book.of('/a.jpg', 'sd');
    answer(plan());
    await settle();
    expect(warn).not.toHaveBeenCalled();
    expect(error).not.toHaveBeenCalled();
    expect(book.of('/a.jpg', 'sd')).toEqual(plan());
    warn.mockRestore();
    error.mockRestore();
  });
});

describe('the command and the strip of a chat', () => {
  it('is `messenger_photo_plan` with the path and the level', () => {
    expect(apiSource).toMatch(/photoPlan: \(path: string, quality: PhotoQuality\) => invoke<unknown>\('messenger_photo_plan', \{ path, quality \}\)/);
  });

  it('a photo the level applies to is asked of at the level it goes at, a video as before', () => {
    expect(windowSource).toMatch(/if \(p\.file\?\.kind !== 'image'\) return null;\s*const level = photoAskedAt\(\{ name: p\.file\.name, note: p\.file\.note, asFile: p\.asFile \}, quality\.value\);\s*if \(!level\) return null;/);
    expect(windowSource).toMatch(/photoLabel\(photoPlans\.of\(p\.file\.path, level\), p\.file\.size, \(n\) => bytes\(n, localeTag\(\$locale\)\)\)/);
    // One that goes as it is keeps the one line it always had; made smaller or being made: the two-line badge.
    expect(windowSource).toMatch(/return label\.to \|\| label\.pending \? \{ \.\.\.label, note: '' \} : null;/);
    expect(windowSource).toMatch(/\{@const vid = videoLine\(p\) \?\? photoLine\(p\)\}/);
  });

  it('the tile: the badge of two lines for a video or a photo made smaller, the place kept while it is made, the size alone otherwise; its title says both', () => {
    expect(windowSource).toMatch(/<span class="pick-size plan"><span>\{vid\.size\}<\/span>\{#if vid\.to\}<span>\{vid\.to\}<\/span>\{:else if vid\.note\}<span class="pick-note">\{vid\.note\}<\/span>\{:else if vid\.pending\}<span aria-hidden="true">&nbsp;<\/span>\{\/if\}<\/span>/);
    expect(windowSource).toMatch(/\{:else if p\.file\}<span class="pick-size">\{bytes\(p\.file\.size, localeTag\(\$locale\)\)\}<\/span>\{\/if\}/);
    expect(windowSource).toMatch(/title=\{p\.file \? \[p\.file\.name, vid\?\.line \|\| bytes\(p\.file\.size, localeTag\(\$locale\)\)/);
    expect(windowSource).not.toMatch(/pick-size\.video|pick-size video/);
  });
});

describe('what is let go of', () => {
  it('a photo the runtime may be making ahead, at any level', () => {
    expect(photoMadeAhead({ name: 'a.jpg' })).toBe(true);
    expect(photoMadeAhead({ name: 'a.jpg', asFile: true })).toBe(false);
    expect(photoMadeAhead({ name: 'a.heic', note: 'unsupported_format' })).toBe(false);
    expect(photoMadeAhead({ name: 'a.gif' })).toBe(false);
    expect(photoMadeAhead({ name: 'v.mp4' })).toBe(false);
  });

  it('a picture the runtime reads ahead, whatever way it goes', () => {
    expect(photoReadAhead({ name: 'a.jpg' })).toBe(true);
    // One «Файл» gave goes without its metadata too, and its tile shows its preview.
    expect(photoReadAhead({ name: 'a.jpg', asFile: true } as { name: string })).toBe(true);
    expect(photoReadAhead({ name: 'c.gif', kind: 'image' })).toBe(true);
    expect(photoReadAhead({ name: 'c.gif' })).toBe(false);
    expect(photoReadAhead({ name: 'a.heic', note: 'unsupported_format' })).toBe(false);
    expect(photoReadAhead({ name: 'v.mp4', kind: 'video' })).toBe(false);
  });

  it('each path once, never one another tile still holds', () => {
    const a = { path: '/a.jpg', name: 'a.jpg' };
    expect(pathsToForget([a, a, { path: '/b.png', name: 'b.png' }], [])).toEqual(['/a.jpg', '/b.png']);
    expect(pathsToForget([a], [a])).toEqual([]);
    expect(pathsToForget([a], [{ path: '/b.png', name: 'b.png' }])).toEqual(['/a.jpg']);
    // One «Файл» gave is read ahead too; a file that is no picture, and one with no path, are not.
    expect(pathsToForget([{ ...a, asFile: true }, { path: '/c.gif', name: 'c.gif', kind: 'image' }, { path: '/d.pdf', name: 'd.pdf', kind: 'file' }, { path: '', name: 'x.jpg' }], [])).toEqual(['/a.jpg', '/c.gif']);
  });

  it('the preview of a picked photo comes with its plan and stays through the levels', async () => {
    const asked: string[] = [];
    const book = new PhotoPlans(async (path, quality) => { asked.push(`${quality} ${path}`); return { as_is: false, size: 9000, expected: 300, dim: [1280, 960], thumb: 'data:image/jpeg;base64,AAAA' }; }, async () => undefined);
    expect(book.thumbOf('/a.jpg', 'sd')).toBeUndefined();
    await settle();
    expect(book.thumbOf('/a.jpg', 'sd')).toBe('data:image/jpeg;base64,AAAA');
    // Another level: asked for its plan, the picture shown meanwhile is the same.
    expect(book.thumbOf('/a.jpg', 'full')).toBe('data:image/jpeg;base64,AAAA');
    expect(asked).toEqual(['sd /a.jpg', 'full /a.jpg']);
    book.forget('/a.jpg');
    expect(book.thumbOf('/b.jpg', 'sd')).toBeUndefined();
    expect(asPhotoPlan({ as_is: true, size: 1, expected: 1, dim: null, thumb: 'file:///etc/passwd' })?.thumb).toBeUndefined();
  });
});

describe('the book lets go', () => {
  const answer = (over: Partial<PhotoPlan> = {}) => async () => plan(over);

  it('an answer that tells nothing (`size` 0) is not kept: the size alone, asked again after the guard', async () => {
    vi.useFakeTimers();
    try {
      const ask = vi.fn<AskPlan>().mockResolvedValueOnce({ as_is: true, size: 0, expected: 0, dim: null }).mockResolvedValue(plan());
      const book = new PhotoPlans(ask, async () => {});
      expect(book.of('/a.jpg', 'sd')).toBeUndefined();
      await settle();
      expect(book.of('/a.jpg', 'sd')).toBeNull();
      expect(ask).toHaveBeenCalledTimes(1);
      vi.advanceTimersByTime(RETRY_AFTER);
      book.of('/a.jpg', 'sd');
      await settle();
      expect(book.of('/a.jpg', 'sd')).toEqual(plan());
      expect(ask).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('forgotten: every level goes, the runtime is told once, and the next need asks again', async () => {
    const ask = vi.fn(answer());
    const forget = vi.fn(async () => {});
    const book = new PhotoPlans(ask, forget);
    book.of('/a.jpg', 'sd');
    book.of('/a.jpg', 'hd');
    await settle();
    book.forget('/a.jpg');
    expect(forget.mock.calls).toEqual([['/a.jpg']]);
    expect(book.of('/a.jpg', 'sd')).toBeUndefined();
    expect(ask).toHaveBeenCalledTimes(3);
  });

  it('a path never asked of is not told', () => {
    const forget = vi.fn(async () => {});
    const book = new PhotoPlans(answer(), forget);
    book.forget('/a.jpg');
    book.forget('');
    expect(forget).not.toHaveBeenCalled();
  });

  it('a path whose question failed is told too: the runtime may still be making it', async () => {
    const forget = vi.fn(async () => {});
    const book = new PhotoPlans(async () => { throw new Error('err.not_ready'); }, forget);
    book.of('/a.jpg', 'sd');
    await settle();
    book.forget('/a.jpg');
    expect(forget).toHaveBeenCalledTimes(1);
  });

  it('forgotten while it is made: the answer that comes after goes nowhere, a new question has its own', async () => {
    const waiting: ((v: unknown) => void)[] = [];
    const ask = vi.fn(() => new Promise<unknown>((ok) => waiting.push(ok)));
    const book = new PhotoPlans(ask, async () => {});
    book.of('/a.jpg', 'sd');
    book.forget('/a.jpg');
    // Picked again: asked anew.
    expect(book.of('/a.jpg', 'sd')).toBeUndefined();
    expect(ask).toHaveBeenCalledTimes(2);
    waiting[0](plan({ expected: 1 * KB }));
    await settle();
    expect(book.of('/a.jpg', 'sd')).toBeUndefined();
    waiting[1](plan());
    await settle();
    expect(book.of('/a.jpg', 'sd')).toEqual(plan());
  });

  it('sent: what was learnt goes, nothing is told, the same file picked again is asked again', async () => {
    const ask = vi.fn(answer());
    const forget = vi.fn(async () => {});
    const book = new PhotoPlans(ask, forget);
    book.of('/a.jpg', 'sd');
    await settle();
    book.sent('/a.jpg');
    expect(forget).not.toHaveBeenCalled();
    expect(book.of('/a.jpg', 'sd')).toBeUndefined();
    expect(ask).toHaveBeenCalledTimes(2);
  });

  it('a runtime that refuses the telling, or throws at once: nothing is thrown, nothing said', async () => {
    const error = vi.spyOn(console, 'error');
    for (const forget of [async () => { throw new Error('unknown command'); }, () => { throw new Error('no runtime'); }]) {
      const book = new PhotoPlans(answer(), forget as () => Promise<unknown>);
      book.of('/a.jpg', 'sd');
      expect(() => book.forget('/a.jpg')).not.toThrow();
    }
    await settle();
    expect(error).not.toHaveBeenCalled();
    error.mockRestore();
  });
});

describe('the strip of a chat lets go', () => {
  /** The tray of a chat as ChatWindow keeps it, with what it tells the book: `letGo` and `sendPicked` in small. */
  function chat() {
    const ask = vi.fn(answer());
    const forget = vi.fn(async (_path: string) => {});
    const book = new PhotoPlans(ask, forget);
    let picked: { key: number; file: { path: string; name: string } | null; asFile?: boolean }[] = [];
    let seq = 0;
    const files = (list: typeof picked) => list.flatMap((x) => (x.file ? [{ ...x.file, asFile: x.asFile }] : []));
    const letGo = (gone: typeof picked, kept = picked) => { for (const p of pathsToForget(files(gone), files(kept))) book.forget(p); };
    return {
      ask, forget, book,
      get picked() { return picked; },
      pick(path: string, asFile = false) { picked = [...picked, { key: ++seq, file: { path, name: path.slice(1) }, ...(asFile ? { asFile } : {}) }]; for (const p of picked) if (p.file) book.of(p.file.path, 'sd'); },
      unpick(key: number) { const gone = picked.filter((x) => x.key === key); picked = picked.filter((x) => x.key !== key); letGo(gone); },
      leave() { letGo(picked, []); picked = []; },
      edit(key: number, path: string) { const before = picked.filter((x) => x.key === key); picked = picked.map((x) => (x.key === key ? { ...x, file: { path, name: path.slice(1) } } : x)); letGo(before); },
      async send(go: (path: string) => Promise<void>) {
        const out = picked.flatMap((x) => (x.file ? [x.file] : []));
        picked = [];
        for (const [i, f] of out.entries()) {
          try { await go(f.path); book.sent(f.path); } catch { picked = out.slice(i).map((file) => ({ key: ++seq, file })); return; }
        }
      },
    };
  }
  function answer() { return async () => plan(); }

  it('the strip does what is told here', () => {
    expect(windowSource).toMatch(/function letGo\(gone: typeof picked, kept: typeof picked = picked\) \{\s*const files = \(list: typeof picked\) => list\.flatMap\(\(x\) => \(x\.file \? \[\{ \.\.\.x\.file, asFile: x\.asFile \}\] : \[\]\)\);\s*for \(const path of pathsToForget\(files\(gone\), files\(kept\)\)\) photoPlans\.forget\(path\);/);
    expect(windowSource).toMatch(/const gone = picked\.filter\(\(x\) => x\.key === key\);\s*picked = picked\.filter\(\(x\) => x\.key !== key\);\s*letGo\(gone\);/);
    expect(windowSource).toMatch(/untrack\(\(\) => letGo\(picked, \[\]\)\); picked = \[\];/);
    expect(windowSource).toMatch(/onDestroy\(\(\) => letGo\(picked, \[\]\)\);/);
    expect(windowSource).toMatch(/const before = picked\.filter\(\(x\) => x\.key === key\);\s*picked = replaceByKey\(picked, key, \{ file: next \}\);[\s\S]{0,120}if \(before\.length\) letGo\(before\);/);
    expect(windowSource).toMatch(/await chatStore\.sendFile\([^\n]*\n\s*\/\/[^\n]*\n\s*photoPlans\.sent\(f\.path\);/);
    // Every place the tray is emptied or cut: the sending, a failed import, those told here; nothing else.
    expect(windowSource.match(/\bpicked = \[\]|picked = picked\.filter/g)).toHaveLength(4);
    expect(apiSource).toMatch(/photoForget: \(path: string\) => invoke<void>\('messenger_photo_forget', \{ path \}\)/);
  });

  it('a photo taken out: one telling, what was learnt goes', async () => {
    const c = chat();
    c.pick('/a.jpg');
    await settle();
    c.unpick(c.picked[0].key);
    expect(c.forget.mock.calls).toEqual([['/a.jpg']]);
    expect(c.book.of('/a.jpg', 'sd')).toBeUndefined();
  });

  it('another chat opened with photos in the tray: each is told', async () => {
    const c = chat();
    c.pick('/a.jpg');
    c.pick('/b.jpg');
    c.pick('/c.jpg', true);
    await settle();
    c.leave();
    // The one «Файл» gave is told too: the runtime read it ahead for its tile and made its clean copy.
    expect(c.forget.mock.calls).toEqual([['/a.jpg'], ['/b.jpg'], ['/c.jpg']]);
  });

  it('sent: nothing told, what was learnt goes, the same photo picked again is asked again', async () => {
    const c = chat();
    c.pick('/a.jpg');
    await settle();
    await c.send(async () => {});
    expect(c.forget).not.toHaveBeenCalled();
    c.pick('/a.jpg');
    expect(c.ask).toHaveBeenCalledTimes(2);
  });

  it('a photo drawn on: the old file is told once the drawn one stands in its place', async () => {
    const c = chat();
    c.pick('/a.jpg');
    await settle();
    c.edit(c.picked[0].key, '/a-drawn.jpg');
    expect(c.forget.mock.calls).toEqual([['/a.jpg']]);
  });

  it('a sending refused: the photo waits again with what was learnt, nothing told', async () => {
    const c = chat();
    c.pick('/a.jpg');
    await settle();
    await c.send(async () => { throw new Error('err.offline'); });
    expect(c.picked.map((p) => p.file?.path)).toEqual(['/a.jpg']);
    expect(c.book.of('/a.jpg', 'sd')).toEqual(plan());
    expect(c.forget).not.toHaveBeenCalled();
    expect(c.ask).toHaveBeenCalledTimes(1);
  });
});


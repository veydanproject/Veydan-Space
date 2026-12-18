// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The state of the picture editor: what its promise waits for, what a way
// back does while there is something to lose, and that one editor is open at
// a time. The history is a fake one, driven by hand.

import { beforeEach, describe, expect, it } from 'vitest';
import { ImageEditorState } from './editor.svelte';
import { confirmState } from '$lib/core/ui/confirm.svelte';
import { resetBacks, type SheetBackEnv } from '$lib/core/ui/sheetBack';
import type { EditedImage } from './types';

const src = { src: 'data:image/png;base64,AA==', name: 'a.png' };
const result: EditedImage = { blob: new Blob(['x']), name: 'a.png', width: 1, height: 1 };

function history() {
  let here = false;
  const listeners = new Set<() => void>();
  const calls: string[] = [];
  const env: SheetBackEnv = {
    push: () => { here = true; calls.push('push'); },
    stepped: () => here,
    back: () => calls.push('back'),
    events: {
      addEventListener: (_t, f) => listeners.add(f as () => void),
      removeEventListener: (_t, f) => listeners.delete(f as () => void),
    },
  };
  // A back (the user's, or the one the editor asked for) leaves the place, then the page hears.
  const pop = () => { here = false; for (const f of [...listeners]) f(); };
  return { env, calls, pop };
}

/** Whether a promise has settled, after the microtasks that can settle it. */
async function settled(p: Promise<unknown>): Promise<boolean> {
  let s = false;
  p.then(() => (s = true));
  await new Promise((r) => setTimeout(r, 0));
  return s;
}

beforeEach(() => {
  resetBacks();
  confirmState.answer(false);
});

describe('the picture editor', () => {
  it('resolves a result only after the place of the history came back', async () => {
    const { env, calls, pop } = history();
    const ed = new ImageEditorState(env);
    const out = ed.open(src);
    expect(ed.current).toEqual(src);
    ed.done(result);
    expect(ed.current).toBeNull();
    expect(calls).toEqual(['push', 'back']);
    expect(await settled(out)).toBe(false);
    pop();
    expect(await out).toBe(result);
  });

  it('closes on cancel when nothing was changed, with null', async () => {
    const { env, pop } = history();
    const ed = new ImageEditorState(env);
    const out = ed.open(src);
    void ed.cancel();
    expect(await settled(out)).toBe(false);
    pop();
    expect(await out).toBeNull();
    expect(confirmState.current).toBeNull();
  });

  it('asks before leaving a changed picture: no keeps it, yes closes', async () => {
    const { env, pop } = history();
    const ed = new ImageEditorState(env);
    const out = ed.open(src);
    ed.setDirty(true);
    const c = ed.cancel();
    expect(confirmState.current?.title).toBe('Discard changes?');
    expect(confirmState.current?.variant).toBe('danger');
    confirmState.answer(false);
    await c;
    expect(ed.current).toEqual(src);
    expect(await settled(out)).toBe(false);

    const c2 = ed.cancel();
    confirmState.answer(true);
    await new Promise((r) => setTimeout(r, 0));
    pop();
    await c2;
    expect(await out).toBeNull();
    expect(ed.current).toBeNull();
  });

  it('closes on a back when clean, without a second back', async () => {
    const { env, calls, pop } = history();
    const ed = new ImageEditorState(env);
    const out = ed.open(src);
    pop();
    expect(await out).toBeNull();
    expect(ed.current).toBeNull();
    expect(calls).toEqual(['push']);
  });

  it('takes the place again and asks on a back when changed', async () => {
    const { env, calls, pop } = history();
    const ed = new ImageEditorState(env);
    const out = ed.open(src);
    ed.setDirty(true);
    pop();
    expect(calls).toEqual(['push', 'push']);
    expect(confirmState.current?.title).toBe('Discard changes?');
    confirmState.answer(false);
    expect(await settled(out)).toBe(false);
    expect(ed.current).toEqual(src);

    pop();
    confirmState.answer(true);
    expect(await out).toBeNull();
    expect(ed.current).toBeNull();
  });

  it('takes a back over the question for its no: the picture stays and is asked about once', async () => {
    const { env, calls, pop } = history();
    const ed = new ImageEditorState(env);
    const out = ed.open(src);
    ed.setDirty(true);
    pop();
    const first = confirmState.current;
    expect(first?.title).toBe('Discard changes?');
    pop();
    expect(await settled(out)).toBe(false);
    expect(confirmState.current).toBeNull();
    expect(ed.current).toEqual(src);
    expect(calls).toEqual(['push', 'push', 'push']);

    // The next back asks again, and its yes closes.
    pop();
    expect(confirmState.current).not.toBeNull();
    expect(confirmState.current).not.toBe(first);
    confirmState.answer(true);
    pop();
    expect(await out).toBeNull();
  });

  it('gives null to a second open and leaves the first', async () => {
    const { env, pop } = history();
    const ed = new ImageEditorState(env);
    const first = ed.open(src);
    expect(await ed.open({ src: 'data:,', name: 'b.png' })).toBeNull();
    expect(ed.current).toEqual(src);
    ed.done(result);
    pop();
    expect(await first).toBe(result);
  });

  it('resolves null when the host goes, and lets the place go', async () => {
    const { env, calls } = history();
    const ed = new ImageEditorState(env);
    const out = ed.open(src);
    ed.dismiss();
    expect(await out).toBeNull();
    expect(ed.current).toBeNull();
    expect(calls).toEqual(['push', 'back']);
  });
});

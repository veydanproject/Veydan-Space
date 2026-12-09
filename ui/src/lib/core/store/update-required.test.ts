// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it, vi } from 'vitest';
import { exportWay, UpdateRequiredStore, type UpdateRequiredDeps } from './update-required.svelte';
import type { BusyKind } from '$lib/core/ui/busy';
import type { UpdateRequired } from '$lib/core/types';
import type { DataSave } from '$lib/core/module';

const answer = (
  level: UpdateRequired['level'],
  below: string | null = level === 'none' ? null : '5.3.0',
  held = false,
  held_since: number | null = held ? 1_000 : null,
): UpdateRequired => ({
  level,
  current: '5.2.5',
  below,
  can_open: level !== 'none',
  serial: level === 'none' ? null : 20,
  held,
  held_since,
});

/** Deps whose `tell` plays the shell's event; `order` names the calls in turn. */
function deps(first: UpdateRequired, checked: UpdateRequired = first) {
  let told: ((a: UpdateRequired) => void) | null = null;
  const order: string[] = [];
  const said: string[] = [];
  const busy = new Set<BusyKind>();
  const busySaid: string[] = [];
  const d: UpdateRequiredDeps = {
    ask: vi.fn(async () => {
      order.push('ask');
      return first;
    }),
    subscribe: vi.fn(async (take) => {
      order.push('subscribe');
      told = take;
      return () => {};
    }),
    open: vi.fn(async () => {}),
    check: vi.fn(async () => checked),
    wait: vi.fn(async () => {}),
    shown: vi.fn(async (screen) => {
      said.push(screen);
    }),
    busy: (kind) => busy.has(kind),
    tellBusy: vi.fn(async (call, editor) => {
      busySaid.push(`${call}/${editor}`);
    }),
  };
  return { d, order, said, busy, busySaid, tell: (a: UpdateRequired) => told?.(a) };
}

describe('the update the network asks for', () => {
  it('blocks the app on block, shows a banner on warn and nothing on none', async () => {
    for (const [level, blocked, warned] of [
      ['block', true, false],
      ['warn', false, true],
      ['none', false, false],
    ] as const) {
      const store = new UpdateRequiredStore(deps(answer(level)).d);
      expect([store.blocked, store.warned]).toEqual([false, false]);
      await store.start();
      expect([store.blocked, store.warned]).toEqual([blocked, warned]);
    }
  });

  it('hears the shell before it asks, so no answer told in between is lost', async () => {
    const { d, order } = deps(answer('none'));
    await new UpdateRequiredStore(d).start();
    expect(order).toEqual(['subscribe', 'ask']);
  });

  it('shows the banner for a block the shell holds and the screen for one it does not', async () => {
    const { d, tell } = deps(answer('none'));
    const store = new UpdateRequiredStore(d);
    await store.start();
    store.markShown();
    tell(answer('block', '5.3.0', true));
    expect([store.blocked, store.heldBlock, store.warned]).toEqual([false, true, true]);
    const held = new UpdateRequiredStore(deps(answer('block', '5.3.0', true)).d);
    await held.start();
    expect([held.blocked, held.heldBlock, held.warned]).toEqual([false, true, true]);
  });

  it('follows what the shell tells while the app runs', async () => {
    const { d, tell } = deps(answer('none'));
    const store = new UpdateRequiredStore(d);
    await store.start();
    await store.listen();
    expect(d.subscribe).toHaveBeenCalledTimes(1);
    tell(answer('warn'));
    expect(store.warned).toBe(true);
    tell(answer('none'));
    expect(store.warned).toBe(false);
  });

  it('shows the screen when the shell applies a held block, and the app again when it is lifted', async () => {
    const { d, said, tell } = deps(answer('none'));
    const store = new UpdateRequiredStore(d);
    await store.start();
    store.markShown();
    tell(answer('block', '5.3.0', true));
    expect([store.blocked, store.heldBlock]).toEqual([false, true]);
    // The shell applied it at a safe moment: every answer is the block now.
    tell(answer('block', '5.3.0', false));
    expect([store.blocked, store.heldBlock, store.warned]).toEqual([true, false, false]);
    store.markScreen();
    expect(said).toEqual(['app', 'update']);
    tell(answer('none'));
    store.markShown();
    expect(said).toEqual(['app', 'update', 'app']);
  });

  it('tells the shell what this window is in the middle of, once per change, and again when it was not heard', async () => {
    const { d, busy, busySaid } = deps(answer('none'));
    const store = new UpdateRequiredStore(d);
    store.reportBusy();
    store.reportBusy();
    busy.add('editor');
    store.reportBusy();
    busy.add('call');
    store.reportBusy();
    expect(busySaid).toEqual(['false/false', 'false/true', 'true/true']);
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
    d.tellBusy = vi.fn(async () => {
      throw new Error('not allowed');
    });
    busy.clear();
    store.reportBusy();
    await new Promise((r) => setTimeout(r, 0));
    store.reportBusy();
    expect(d.tellBusy).toHaveBeenCalledTimes(2);
    errors.mockRestore();
  });

  it('tells the shell what the page shows until it hears it', async () => {
    const { d } = deps(answer('block'));
    let refusals = 2;
    const heard: string[] = [];
    let wasHeard: () => void = () => {};
    const heardOnce = new Promise<void>((resolve) => (wasHeard = resolve));
    d.shown = vi.fn(async (screen) => {
      if (refusals-- > 0) throw new Error('not allowed');
      heard.push(screen);
      wasHeard();
    });
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
    const store = new UpdateRequiredStore(d);
    store.markScreen();
    await heardOnce;
    expect(heard).toEqual(['update']);
    expect(d.shown).toHaveBeenCalledTimes(3);
    errors.mockRestore();
  });

  it('keeps the banner of a held block: it cannot be closed', async () => {
    const { d } = deps(answer('block', '5.3.0', true));
    const store = new UpdateRequiredStore(d);
    await store.start();
    store.markShown();
    store.close();
    expect([store.heldBlock, store.warned]).toEqual([true, true]);
  });

  it('tells the shell what the page shows, once per change', async () => {
    const { d, said } = deps(answer('block'));
    const store = new UpdateRequiredStore(d);
    await store.start();
    store.markScreen();
    store.markScreen();
    expect(said).toEqual(['update']);
  });

  it('«Check again» that reaches nothing says so and keeps the screen', async () => {
    const { d } = deps(answer('block'));
    d.check = async () => {
      throw { code: 'other', message: 'update_required_check_failed: HTTP 404' };
    };
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
    const store = new UpdateRequiredStore(d);
    await store.start();
    await store.check();
    expect(store.error).toContain('update_required_check_failed');
    expect(store.blocked).toBe(true);
    errors.mockRestore();
  });

  it('saves by what the product has: the backup set up, else the notes; nothing for Pass, Chat and a phone', async () => {
    const has = (ids: string[]) => (id: string) => ids.includes(id);
    const run = async () => '';
    // The saves the modules give (ModuleDef.dataSave): the backup's, the notes'.
    const backup = (ready: boolean | Error): DataSave => ({
      title: 'update_required_save_backup',
      order: 10,
      ready: async () => {
        if (ready instanceof Error) throw ready;
        return ready;
      },
      run,
    });
    const notes: DataSave = { title: 'update_required_save_notes', order: 20, run, part: true };
    const space = ['backup', 'notes', 'pass', 'messenger'];
    const set = backup(true);
    expect(await exportWay({ desktop: true, saves: [notes, set], has: has(space) })).toEqual({ save: set, notesOnly: false });
    expect(await exportWay({ desktop: true, saves: [backup(false), notes], has: has(space) })).toEqual({ save: notes, notesOnly: true });
    // A backup that cannot say whether it is set up counts as not set up.
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
    expect(await exportWay({ desktop: true, saves: [backup(new Error('no')), notes], has: has(space) })).toEqual({
      save: notes,
      notesOnly: true,
    });
    errors.mockRestore();
    expect(await exportWay({ desktop: true, saves: [notes], has: has(['notes']) })).toEqual({ save: notes, notesOnly: false });
    expect(await exportWay({ desktop: true, saves: [], has: has(['pass']) })).toBe(null);
    expect(await exportWay({ desktop: true, saves: [], has: has(['messenger']) })).toBe(null);
    expect(await exportWay({ desktop: true, saves: [backup(false)], has: has(['backup']) })).toBe(null);
    expect(await exportWay({ desktop: false, saves: [set, notes], has: has(space) })).toBe(null);
  });

  it('closes the banner for this run until another version is asked for', async () => {
    const { d, tell } = deps(answer('warn'));
    const store = new UpdateRequiredStore(d);
    await store.start();
    store.markShown();
    store.close();
    expect(store.warned).toBe(false);
    tell(answer('warn'));
    expect(store.warned).toBe(false); // the same version: still closed
    tell(answer('warn', '5.3.1'));
    expect(store.warned).toBe(true);
  });

  it('«Check again» lets the app in when the network lifted the block', async () => {
    const { d } = deps(answer('block'), answer('none'));
    const store = new UpdateRequiredStore(d);
    await store.start();
    expect(store.blocked).toBe(true);
    await store.check();
    expect(d.check).toHaveBeenCalledTimes(1);
    expect(store.blocked).toBe(false);
  });

  it('asks again while the shell refuses, never taking a refusal for no block', async () => {
    let refusals = 2;
    const d: UpdateRequiredDeps = {
      ask: vi.fn(async () => {
        if (refusals-- > 0) throw new Error('not allowed');
        return answer('block');
      }),
      subscribe: async () => () => {},
      open: async () => {},
      check: async () => answer('block'),
      wait: vi.fn(async () => {}),
      shown: async () => {},
      busy: () => false,
      tellBusy: async () => {},
    };
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
    const store = new UpdateRequiredStore(d);
    await store.start();
    expect(d.ask).toHaveBeenCalledTimes(3);
    expect(store.blocked).toBe(true);

    // Never answering: the page goes on, the asks go on in the background.
    let later = 0;
    let secondLater: () => void = () => {};
    const reached = new Promise<void>((resolve) => (secondLater = resolve));
    const never = new UpdateRequiredStore({
      ...d,
      ask: async () => {
        throw new Error('not allowed');
      },
      wait: async (ms) => {
        if (ms === 30_000 && ++later >= 2) {
          secondLater();
          await new Promise(() => {});
        }
      },
    });
    await never.start();
    await reached;
    expect(later).toBe(2);
    errors.mockRestore();
  });

  it('says why the place did not open', async () => {
    const failing = new UpdateRequiredStore({
      ...deps(answer('block')).d,
      open: async () => {
        throw 'no place to update from';
      },
    });
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
    await failing.open();
    expect(failing.error).toContain('no place to update from');
    errors.mockRestore();
  });
});

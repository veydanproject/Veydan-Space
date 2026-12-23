// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// «Save as» of the viewer writes through whoever opened the item (a channel's
// post through the channels), and a failure is told, never swallowed.

import { afterEach, describe, expect, it, vi } from 'vitest';
import { messengerApi } from '../api';
import { saveViewed, saverOf, type SavePlace } from './saveViewed';
import type { ViewerItem } from './viewer.svelte';
import viewerSource from './MediaViewer.svelte?raw';

const item = (over: Partial<ViewerItem> = {}): ViewerItem => ({ messageId: 'm1', kind: 'image', src: 'data:', name: 'a.jpg', ...over });
/** The dialog: the user picks `/picked/a.jpg`. */
const place: SavePlace = async (_options, write) => { await write('/picked/a.jpg'); return true; };
const options = { defaultPath: 'a.jpg' };

afterEach(() => vi.restoreAllMocks());

describe('«Save as» of the viewer', () => {
  it('writes through the item\'s own saver when it has one, never the messenger\'s', async () => {
    const messenger = vi.spyOn(messengerApi.media, 'saveAs').mockResolvedValue(undefined);
    const save = vi.fn(async () => undefined);
    const fail = vi.fn();
    expect(await saveViewed(item({ save }), place, options, fail)).toBe(true);
    expect(save).toHaveBeenCalledWith('/picked/a.jpg');
    expect(messenger).not.toHaveBeenCalled();
    expect(fail).not.toHaveBeenCalled();
  });

  it('writes a chat\'s message through the messenger when the item has no saver', async () => {
    const messenger = vi.spyOn(messengerApi.media, 'saveAs').mockResolvedValue(undefined);
    expect(await saveViewed(item(), place, options, vi.fn())).toBe(true);
    expect(messenger).toHaveBeenCalledWith('m1', '/picked/a.jpg');
    expect(saverOf(item({ save: undefined }))).toBeTypeOf('function');
  });

  it('a refused writing is told with its reason, and the save is not taken as done', async () => {
    const refusal = new Error('err.not_downloaded');
    const fail = vi.fn();
    expect(await saveViewed(item({ save: async () => { throw refusal; } }), place, options, fail)).toBe(false);
    expect(fail).toHaveBeenCalledWith(refusal);
  });

  it('the user giving up is no failure', async () => {
    const save = vi.fn(async () => undefined);
    const fail = vi.fn();
    expect(await saveViewed(item({ save }), async () => false, options, fail)).toBe(false);
    expect(save).not.toHaveBeenCalled();
    expect(fail).not.toHaveBeenCalled();
  });

  it('the viewer tells a failure as the messenger tells a failure of a file, in a toast', () => {
    expect(viewerSource).toMatch(/const name = saveName\(it\.name, it\.kind\);\s*await saveViewed\(it, saveToPlace, \{ defaultPath: name, filters: saveFilters\(name, \$t\('msg_media_all_files'\)\) \},\s*\(e\) => toast\.error\(mediaErrorText\(e, \(key\) => \$t\(key\)\), \{ action: false \}\)\);/);
    expect(viewerSource).not.toMatch(/\.catch\(\(\) => \{\}\)/);
  });
});

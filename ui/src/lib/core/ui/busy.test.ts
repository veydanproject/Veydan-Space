// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { FormMark, isBusy, registerBusy, TYPED_MS, typed, typedRecently } from './busy';

describe('what the person is in the middle of', () => {
  it('is what a module says, until it takes it back', () => {
    let editing = true;
    const off = registerBusy('editor', () => editing);
    expect([isBusy('editor'), isBusy('call')]).toEqual([true, false]);
    editing = false;
    expect(isBusy('editor')).toBe(false);
    editing = true;
    off();
    expect(isBusy('editor')).toBe(false);
  });

  it('counts typing for two minutes', () => {
    const now = 1_000_000;
    expect(typedRecently(now)).toBe(false);
    typed(now);
    expect(typedRecently(now + TYPED_MS - 1)).toBe(true);
    expect(typedRecently(now + TYPED_MS)).toBe(false);
  });

  it('says a form is dirty once it differs from what it was opened with', () => {
    let form = { title: '', tags: [] as string[] };
    const mark = new FormMark(() => form);
    form = { title: 'half', tags: [] };
    expect(mark.dirty()).toBe(false); // not opened yet: still filling
    form = { title: 'Mail', tags: ['work'] };
    mark.mark();
    expect(mark.dirty()).toBe(false);
    form = { title: 'Mail', tags: ['work', 'home'] };
    expect(mark.dirty()).toBe(true);
    form = { title: 'Mail', tags: ['work'] };
    expect(mark.dirty()).toBe(false);
  });
});

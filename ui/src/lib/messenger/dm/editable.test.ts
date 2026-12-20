// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { canEdit, editTarget, lastEditable } from './editable';

const msg = (over: Partial<Parameters<typeof canEdit>[0]> = {}) =>
  ({ id: 'm1', direction: 'out', status: 'sent', content_type: 'text', deleted: false, ...over }) as Parameters<typeof canEdit>[0];

describe('canEdit', () => {
  it('takes my own text', () => {
    expect(canEdit(msg(), true)).toBe(true);
  });

  it('takes the caption of my own photo or file once it has left', () => {
    expect(canEdit(msg({ content_type: 'media' }), true)).toBe(true);
    expect(canEdit(msg({ content_type: 'media', status: 'queued' }), true)).toBe(true);
  });

  it('leaves an upload on its way, a paused one and a failed one alone', () => {
    expect(canEdit(msg({ content_type: 'media', status: 'uploading', id: 'm9' }), true)).toBe(false);
    expect(canEdit(msg({ content_type: 'media', status: 'paused', id: 'm9' }), true)).toBe(false);
    expect(canEdit(msg({ content_type: 'media', status: 'failed', id: 'm9' }), true)).toBe(false);
    expect(canEdit(msg({ content_type: 'media', id: 'local:1' }), true)).toBe(false);
  });

  it('does not take somebody else\'s message, a card, a sticker or a deleted one', () => {
    expect(canEdit(msg({ direction: 'in' }), true)).toBe(false);
    expect(canEdit(msg({ direction: 'in', content_type: 'media' }), true)).toBe(false);
    expect(canEdit(msg({ content_type: 'contact' }), true)).toBe(false);
    expect(canEdit(msg({ content_type: 'sticker' }), true)).toBe(false);
    expect(canEdit(msg({ deleted: true }), true)).toBe(false);
  });

  it('offers nothing where I may not write', () => {
    expect(canEdit(msg(), false)).toBe(false);
    expect(canEdit(msg({ content_type: 'media' }), false)).toBe(false);
  });
});

describe('editTarget', () => {
  const part = (id: string, text: string | null) => ({ id, text });

  it('is the pressed message when it stands alone', () => {
    const m = part('a', 'hi');
    expect(editTarget(m)).toBe(m);
    expect(editTarget(m, [])).toBe(m);
  });

  it('is the part that carries the caption, whichever part is pressed', () => {
    const album = [part('a', null), part('b', 'look'), part('c', null)];
    expect(editTarget(album[0], album)).toBe(album[1]);
    expect(editTarget(album[2], album)).toBe(album[1]);
  });

  it('takes the last caption when several parts carry one', () => {
    const album = [part('a', 'one'), part('b', 'two'), part('c', ' ')];
    expect(editTarget(album[0], album)).toBe(album[1]);
  });

  it('is the last part of an album without a caption', () => {
    const album = [part('a', null), part('b', null)];
    expect(editTarget(album[0], album)).toBe(album[1]);
  });
});

describe('lastEditable', () => {
  const m = (id: string, over: Partial<Parameters<typeof lastEditable>[0][number]> = {}) =>
    ({ id, direction: 'out', status: 'sent', content_type: 'text', deleted: false, text: id, ...over }) as Parameters<typeof lastEditable>[0][number];

  it('is the newest of mine that may be edited', () => {
    const list = [m('a'), m('b'), m('c', { direction: 'in' })];
    expect(lastEditable(list, true)).toBe(list[1]);
  });

  it('is nothing while the newest of mine is still on its way', () => {
    expect(lastEditable([m('a'), m('local:sending:1')], true)).toBeNull();
    expect(lastEditable([m('a'), m('local:sending:1'), m('b', { direction: 'in' })], true)).toBeNull();
    // A file going up (or one that failed and stays) is not a text on its way: the text before it is still mine to fix.
    expect(lastEditable([m('a'), m('local:9', { content_type: 'media', text: null })], true)?.id).toBe('a');
  });

  it('is not moved by a message of the peer after mine', () => {
    const list = [m('a'), m('b'), m('c', { direction: 'in' }), m('d', { direction: 'in' })];
    expect(lastEditable(list, true)).toBe(list[1]);
  });

  it('passes over a message of mine that holds no words to edit', () => {
    const list = [m('a'), m('b', { content_type: 'sticker' }), m('c', { content_type: 'media', text: null })];
    expect(lastEditable(list, true)).toBe(list[0]);
    expect(lastEditable(list, false)).toBeNull();
  });
});

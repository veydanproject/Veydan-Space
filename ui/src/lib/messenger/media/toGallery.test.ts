// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// «В галерею» of the viewer: what it is offered for, who puts the file into
// the gallery (the one that opened it, else the messenger), the name it goes
// under, and what a failure says.

import { describe, expect, it, vi } from 'vitest';
import viewerSource from './MediaViewer.svelte?raw';
import { galleryErrorKey, galleryOf, galleryTakes, saveToGallery } from './toGallery';
import type { ViewerItem } from './viewer.svelte';

const item = (over: Partial<ViewerItem> = {}): ViewerItem => ({ messageId: 'm1', kind: 'image', src: 'x', name: 'IMG_20210301_101500.jpg', ...over });
const now = new Date(2026, 11, 24, 12, 5, 9);

describe('galleryTakes', () => {
  it('offers the gallery for the photos and videos both phones keep', () => {
    for (const name of ['a.jpg', 'a.JPEG', 'a.png', 'a.gif', 'a.webp', 'a.heic']) expect(galleryTakes(name, 'image'), name).toBe(true);
    for (const name of ['a.mp4', 'a.MOV', 'a.m4v']) expect(galleryTakes(name, 'video'), name).toBe(true);
  });

  it('offers nothing for what a gallery keeps none of', () => {
    for (const [name, kind] of [['a.svg', 'image'], ['a.avif', 'image'], ['a.webm', 'video'], ['a.mkv', 'video'], ['a.mp4', 'image'], ['a.jpg', 'video'], ['a.pdf', 'file'], ['a.mp3', 'audio'], ['photo', 'image'], ['.jpg', 'image']]) {
      expect(galleryTakes(name, kind), `${name} as ${kind}`).toBe(false);
    }
  });
});

describe('saveToGallery', () => {
  it('has the one that opened the item put it there, under a name of now', async () => {
    const toGallery = vi.fn(async () => {});
    const fail = vi.fn();
    expect(await saveToGallery(item({ toGallery }), fail, now)).toBe(true);
    expect(toGallery).toHaveBeenCalledExactlyOnceWith('IMG_20261224_120509.jpg');
    expect(fail).not.toHaveBeenCalled();
  });

  it('keeps a name that tells no day, and names a video as one', async () => {
    const toGallery = vi.fn(async (_name: string) => {});
    await saveToGallery(item({ toGallery, name: 'кот.png' }), vi.fn(), now);
    await saveToGallery(item({ toGallery, kind: 'video', name: 'VID_2021-03-01.mp4' }), vi.fn(), now);
    expect(toGallery.mock.calls.map((c) => c[0])).toEqual(['кот.png', 'VID_20261224_120509.mp4']);
  });

  it('falls back to the messenger for a message of a chat', () => {
    expect(galleryOf(item())).toBeTypeOf('function');
    const own = async () => {};
    expect(galleryOf(item({ toGallery: own }))).toBe(own);
  });

  it('tells a failure and answers false', async () => {
    const fail = vi.fn();
    expect(await saveToGallery(item({ toGallery: async () => { throw { code: 'other', message: 'storage_denied' }; } }), fail, now)).toBe(false);
    expect(fail).toHaveBeenCalledExactlyOnceWith('msg_media_gallery_denied');
  });
});

describe('galleryErrorKey', () => {
  it('says what went wrong in words the screens have', () => {
    expect(galleryErrorKey({ code: 'other', message: 'storage_denied' })).toBe('msg_media_gallery_denied');
    expect(galleryErrorKey('storage_denied')).toBe('msg_media_gallery_denied');
    expect(galleryErrorKey({ code: 'other', message: 'err.not_downloaded' })).toBe('msg_media_err_not_downloaded');
    expect(galleryErrorKey({ code: 'other', message: 'gallery_unsupported' })).toBe('msg_media_gallery_failed');
    expect(galleryErrorKey(new Error('the picture was not saved'))).toBe('msg_media_gallery_failed');
  });
});

describe('the viewer', () => {
  it('offers «В галерею» on a phone only, for what a gallery keeps, and never twice at once', () => {
    expect(viewerSource).toMatch(/\{#if onPhone && isTauriHost && galleryTakes\(viewer\.item\.name, viewer\.item\.kind\)\}\s*<button onclick=\{toGallery\} disabled=\{toGalleryBusy\} aria-label=\{\$t\('msg_media_to_gallery'\)\}/);
    expect(viewerSource).toMatch(/if \(!it \|\| !isTauriHost \|\| toGalleryBusy\) return;\s*toGalleryBusy = true;/);
    expect(viewerSource).toMatch(/toast\.success\(\$t\('msg_media_saved_gallery'\)\)/);
  });
});

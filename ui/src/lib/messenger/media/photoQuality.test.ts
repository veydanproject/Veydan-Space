// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The level a photo is sent at (the owner, 2026-12-19): «SD · HD · Full», SD at
// every new sending. The composer of a chat keeps the choice for the files picked
// now, sends it with each of them, and goes back to SD after the send, when the
// picked files are gone and on a change of chat; the gallery's choice reaches it.
// A file the sheet's «Файл» gave goes as it is and leaves the level of the others.

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_PHOTO_QUALITY, PHOTO_QUALITIES, levelOf, qualityApplies } from './photoQuality';
import { QualityChoice } from './qualityChoice.svelte';
import pickerSource from './PhotoQualityPicker.svelte?raw';
import windowSource from '../dm/ChatWindow.svelte?raw';
import buttonSource from './AttachButton.svelte?raw';
import apiSource from '../api.ts?raw';

const api = vi.hoisted(() => ({ sendFile: vi.fn(async () => ({ id: 'm1', chat_id: 'x', created_at: 1 })) }));
vi.mock('../api', () => ({
  messengerApi: {
    media: { sendFile: api.sendFile },
    chats: { list: vi.fn(async () => []), messages: vi.fn(async () => []), markRead: vi.fn(async () => {}), open: vi.fn() },
    profiles: { request: vi.fn(async () => {}) },
  },
}));
vi.mock('../store.svelte', () => ({ messengerStore: { refreshContacts: vi.fn(async () => {}), status: { runtime: { session_active: true } } } }));

const { chatStore } = await import('../chats/chatStore.svelte');

/** The body of a function of the component's script, from its name to the next function. */
function body(source: string, name: string): string {
  const from = source.search(new RegExp(`function ${name}[(<]`));
  expect(from, name).toBeGreaterThan(-1);
  const next = source.indexOf('\n  function ', from + 1);
  const nextAsync = source.indexOf('\n  async function ', from + 1);
  const ends = [next, nextAsync].filter((i) => i > -1);
  return source.slice(from, ends.length ? Math.min(...ends) : undefined);
}

describe('the levels of a photo', () => {
  it('are SD, HD and Full, SD by default, the names of the messenger', () => {
    expect(PHOTO_QUALITIES).toEqual(['sd', 'hd', 'full']);
    expect(DEFAULT_PHOTO_QUALITY).toBe('sd');
  });

  it('apply to the photos the messenger makes smaller, by their names', () => {
    for (const name of ['a.jpg', 'B.JPEG', 'c.png', 'd.webp', 'IMG_1.heic']) expect(qualityApplies(name), name).toBe(true);
    for (const name of ['a.gif', 'b.svg', 'c.mp4', 'd.pdf', 'noext']) expect(qualityApplies(name), name).toBe(false);
  });
});

describe('the level of one picked file', () => {
  it('is the level of the sending, and Full for a file «Файл» gave', () => {
    for (const level of PHOTO_QUALITIES) {
      expect(levelOf({}, level)).toBe(level);
      expect(levelOf({ asFile: false }, level)).toBe(level);
      expect(levelOf({ asFile: true }, level)).toBe('full');
    }
  });

  it('«Файл» and then photos of the gallery at SD: the photos go at SD, the file as it is', () => {
    const q = new QualityChoice();
    // As the composer's `attach` takes what the sheet gives: «Файл» marks its files and leaves the level.
    const fromSheet = (asFile: boolean, quality: 'sd' | 'hd' | 'full') => { if (!asFile) q.fromSheet(quality); return { asFile }; };
    const files = [fromSheet(true, 'sd'), fromSheet(false, 'sd'), fromSheet(false, 'sd')];
    const level = q.take();
    expect(files.map((f) => levelOf(f, level))).toEqual(['full', 'sd', 'sd']);
  });

  it('photos at HD and then «Файл»: the photos still go at HD', () => {
    const q = new QualityChoice();
    const fromSheet = (asFile: boolean, quality: 'sd' | 'hd' | 'full') => { if (!asFile) q.fromSheet(quality); return { asFile }; };
    const files = [fromSheet(false, 'hd'), fromSheet(false, 'hd'), fromSheet(true, 'sd')];
    expect(q.value).toBe('hd');
    const level = q.take();
    expect(files.map((f) => levelOf(f, level))).toEqual(['hd', 'hd', 'full']);
  });
});

describe('the choice of a sending', () => {
  it('starts at SD, takes the gallery\'s, goes back to SD when its files go', () => {
    const q = new QualityChoice();
    expect(q.value).toBe('sd');
    q.fromSheet('hd');
    expect(q.value).toBe('hd');
    // A later pick in SD (the gallery opened anew, the file picker) leaves the choice.
    q.fromSheet('sd');
    q.fromSheet(undefined);
    expect(q.value).toBe('hd');
    expect(q.take()).toBe('hd');
    expect(q.value).toBe('sd');
  });

  it('waits again with its level when a file was refused, and is SD when reset', () => {
    const q = new QualityChoice();
    q.value = 'full';
    const level = q.take();
    q.restore(level);
    expect(q.value).toBe('full');
    q.reset();
    expect(q.value).toBe('sd');
  });
});

describe('the composer of a chat', () => {
  it('sends the chosen level with each file and goes back to SD after the send', () => {
    const send = body(windowSource, 'sendPicked');
    expect(send).toMatch(/const level = quality\.take\(\);/);
    expect(send).toMatch(/chatStore\.sendFile\(f\.path, [^;]*, levelOf\(f, level\), f\.poster, fmt\)/);
    expect(send).toMatch(/quality\.restore\(level\);\s*throw e;/);
    // Each file carries its mark of «Файл» to the send and back into the tray when it did not go.
    expect(send).toMatch(/poster: x\.poster \?\? null, asFile: !!x\.asFile/);
    expect(send).toMatch(/\(\{ poster, asFile, \.\.\.file \}\) => \(\{ key: \+\+pickSeq, file, poster, \.\.\.\(asFile \? \{ asFile \} : \{\}\) \}\)/);
  });

  it('goes back to SD when the picked files are taken out and on a change of chat', () => {
    expect(body(windowSource, 'unpick')).toMatch(/if \(!picked\.length\) quality\.reset\(\);/);
    expect(windowSource).toMatch(/if \(chat\.id !== lastChat\) \{[^}]*picked = \[\]; quality\.reset\(\);/);
    expect(body(windowSource, 'attachEach')).toMatch(/if \(!picked\.length\) quality\.reset\(\);/);
  });

  it('takes the level the sheet\'s gallery chose; what its «Файл» gives is marked to go as it is and leaves the level', () => {
    const attach = body(windowSource, 'attach');
    expect(attach).toMatch(/if \(canAttachNow && !opts\.asFile\) quality\.fromSheet\(opts\.quality\);/);
    expect(attach).toMatch(/attachEach\([^;]*, !!opts\.asFile\);/);
    expect(attach).not.toMatch(/'full'/);
    const each = body(windowSource, 'attachEach');
    expect(each).toMatch(/picked = \[\.\.\.picked, \{ key, file: null, \.\.\.\(asFile \? \{ asFile \} : \{\}\) \}\];/);
    // The file read in and its frame keep the mark of the entry.
    expect(each).not.toMatch(/\{ key, file \}|\{ key, file: \{/);
    expect(buttonSource).toMatch(/onfiles\(f\.paths, \{ quality: f\.quality, asFile: f\.asFile \}\)/);
  });

  it('pastes, drops and shares without the mark', () => {
    expect(body(windowSource, 'attachFiles')).toMatch(/attachEach\(files, [^;]*\)\);\s*\}/);
    expect(body(windowSource, 'attachFiles')).not.toMatch(/asFile|true\)/);
  });

  it('shows «SD · HD · Full» at the end of the strip of picked files while a photo waits', () => {
    // A photo «Файл» gave goes as it is: alone it shows no choice. A video counts where this device compresses videos.
    expect(windowSource).toMatch(/const pictures = \$derived\(picked\.some\(\(p\) => !p\.asFile && \(\(p\.file\?\.kind === 'image' && qualityApplies\(p\.file\.name\)\) \|\| \(p\.file\?\.kind === 'video' && videoPlans\.transcoder\)\)\)\)/);
    const tray = windowSource.slice(windowSource.indexOf('{#snippet tray()}'), windowSource.indexOf('{/snippet}', windowSource.indexOf('{#snippet tray()}')));
    expect(tray).toMatch(/\{#if pictures\}<PhotoQualityPicker value=\{quality\.value\} onpick=\{\(q\) => \(quality\.value = q\)\} keepFocus videos=\{governedVideos\} \/>\{\/if\}/);
    // Named for photos and videos while a video the level governs is picked.
    expect(windowSource).toMatch(/const governedVideos = \$derived\(picked\.some\(\(p\) => !p\.asFile && p\.file\?\.kind === 'video'\) && videoPlans\.transcoder\);/);
    expect(windowSource).not.toMatch(/\boriginal\b/);
  });

  describe('its store', () => {
    beforeEach(() => {
      api.sendFile.mockClear();
      const PEER = 'ab'.repeat(32);
      chatStore.chats = [{ id: `dm:${PEER}`, kind: 'dm', peer_pubkey: PEER, title: 'B', unread: 0, can_send: true } as never];
      chatStore.activeId = `dm:${PEER}`;
    });

    it('hands the level to the command, SD when none is given', async () => {
      await chatStore.sendFile('/tmp/a.jpg', undefined, undefined, 'hd');
      await chatStore.sendFile('/tmp/b.jpg', undefined, undefined, 'full');
      await chatStore.sendFile('/tmp/c.jpg');
      expect(api.sendFile.mock.calls.map((c) => (c as unknown[])[4])).toEqual(['hd', 'full', 'sd']);
    });
  });

  it('names the level to the command as `quality`', () => {
    expect(apiSource).toMatch(/sendFile: \(to: string, path: string, caption\?: string, batch\?: MessengerBatch, quality: PhotoQuality = 'sd',/);
    expect(apiSource).toMatch(/invoke<MessengerMessage>\('messenger_dm_send_file', \{[^}]*\bquality, poster \}\)/);
  });
});

describe('the control', () => {
  it('is a radio group with its label and three options, each saying what it means', () => {
    expect(pickerSource).toMatch(/role="radiogroup" aria-label=\{\$t\(videos \? 'msg_quality_photo_video' : 'msg_photo_quality'\)\}/);
    expect(pickerSource).toMatch(/\{#each PHOTO_QUALITIES as q \(q\)\}/);
    expect(pickerSource).toMatch(/role="radio"\s+aria-checked=\{value === q\}/);
    expect(pickerSource).toMatch(/title=\{hint\(q\)\}/);
    for (const key of ['msg_photo_quality_sd_hint', 'msg_photo_quality_hd_hint', 'msg_photo_quality_full_hint', 'msg_photo_quality_full']) expect(pickerSource).toContain(key);
    // One stop of the Tab key; the arrows move the choice.
    expect(pickerSource).toMatch(/tabindex=\{value === q \? 0 : -1\}/);
    expect(pickerSource).toMatch(/ArrowRight/);
    // The segmented control of the design system.
    expect(pickerSource).toMatch(/class="seg quality"/);
    expect(pickerSource).toMatch(/class="seg-btn"/);
  });
});

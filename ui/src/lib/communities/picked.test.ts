// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The tray shows a picture as a small square of itself: asked once for
// each path, the icon when there is none, let go with the tray.

import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ImportedFile } from './api';
import type { PhotoPlan, PhotoQuality } from '$lib/messenger/seams/shared';
import { isPhoneFile, kindUnknown, Picked, pickedIcon } from './picked.svelte';
import { PhotoPlans } from '$lib/messenger/seams/shared';
import editorSource from './PostEditor.svelte?raw';

/** A preview that answers when told to. */
function deferred() {
  const waiting = new Map<string, { ok: (v: string | null) => void; fail: (e: unknown) => void }>();
  const previewOf = vi.fn((path: string) => new Promise<string | null>((ok, fail) => waiting.set(path, { ok, fail })));
  return { previewOf, waiting };
}

const settle = () => new Promise((r) => setTimeout(r, 0));

afterEach(() => vi.restoreAllMocks());

describe('the pictures of the tray', () => {
  it('are asked once for each path', async () => {
    const previewOf = vi.fn(async (p: string) => `data:image/jpeg;base64,${p.length}`);
    const picked = new Picked(previewOf);
    picked.add(['/a.jpg', '/b.png']);
    picked.add(['/a.jpg']);
    await settle();
    expect(previewOf.mock.calls.map((c) => c[0])).toEqual(['/a.jpg', '/b.png']);
    expect(picked.previews).toEqual({ '/a.jpg': 'data:image/jpeg;base64,6', '/b.png': 'data:image/jpeg;base64,6' });
    // One of the two of a path taken out: the other still shows it.
    picked.remove(picked.files[2].key);
    expect(picked.previews['/a.jpg']).toBeTruthy();
  });

  it('are absent while asked, and the icon shows', async () => {
    const { previewOf, waiting } = deferred();
    const picked = new Picked(previewOf);
    picked.add(['/a.jpg']);
    expect('/a.jpg' in picked.previews).toBe(false);
    waiting.get('/a.jpg')?.ok('data:x');
    await settle();
    expect(picked.previews['/a.jpg']).toBe('data:x');
  });

  it('fall back to the icon when there is none, a refusal or a picture the page cannot draw', async () => {
    const { previewOf, waiting } = deferred();
    const picked = new Picked(previewOf);
    picked.add(['/doc.pdf', '/broken.jpg', '/a.jpg']);
    waiting.get('/doc.pdf')?.ok(null);
    waiting.get('/broken.jpg')?.fail(new Error('err.io'));
    waiting.get('/a.jpg')?.ok('data:a');
    await settle();
    expect(picked.previews).toEqual({ '/doc.pdf': null, '/broken.jpg': null, '/a.jpg': 'data:a' });
    picked.failed('/a.jpg');
    expect(picked.previews['/a.jpg']).toBeNull();
    // Not asked again for that.
    expect(previewOf).toHaveBeenCalledTimes(3);
  });

  it('go when their file is taken out, and an answer late for it is let go', async () => {
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const { previewOf, waiting } = deferred();
    const picked = new Picked(previewOf);
    picked.add(['/a.jpg', '/b.jpg']);
    waiting.get('/a.jpg')?.ok('blob:a');
    await settle();
    picked.remove(picked.files[0].key);
    expect(picked.previews).toEqual({});
    expect(revoke).toHaveBeenCalledWith('blob:a');
    picked.remove(picked.files[0].key);
    waiting.get('/b.jpg')?.ok('blob:b');
    await settle();
    expect(picked.previews).toEqual({});
    expect(revoke).toHaveBeenCalledWith('blob:b');
    // Picked again: asked again.
    picked.add(['/a.jpg']);
    expect(previewOf).toHaveBeenCalledTimes(3);
  });

  it('go with the tray cleared', async () => {
    const picked = new Picked(async () => 'data:x');
    picked.add(['/a.jpg', '/b.jpg']);
    await settle();
    picked.clear();
    expect(picked.previews).toEqual({});
  });

  it('go once their files are sent, and stay with those that wait again', async () => {
    const previewOf = vi.fn(async (p: string) => `data:${p}`);
    const picked = new Picked(previewOf);
    picked.add(['/a.jpg', '/b.jpg', '/c.jpg']);
    await settle();
    let i = 0;
    await expect(picked.send(async () => { if (++i === 2) throw new Error('no host'); })).rejects.toThrow('no host');
    expect(Object.keys(picked.previews).sort()).toEqual(['/a.jpg', '/b.jpg', '/c.jpg']);
    await picked.send(async () => {});
    expect(picked.files).toEqual([]);
    expect(picked.previews).toEqual({});
    expect(previewOf).toHaveBeenCalledTimes(3);
  });
});

describe('a phone\'s file added to the tray', () => {
  const heic = 'content://media/external/images/media/41';
  const broken = 'content://media/external/images/media/42';
  const copies: Record<string, ImportedFile> = {
    [heic]: { path: '/outgoing/1-IMG_1.jpg', name: 'IMG_1.jpg', preview: 'data:image/jpeg;base64,AAAA' },
    [broken]: { path: '/outgoing/2-IMG_2.heic', name: 'IMG_2.heic', note: 'unsupported_format' },
  };

  it('is the module\'s copy before it is sent: a HEIC a JPEG with its picture, an unreadable one a file the tray tells of', async () => {
    const previewOf = vi.fn(async () => null);
    const importOf = vi.fn(async (path: string) => copies[path]);
    const picked = new Picked(previewOf, undefined, importOf);
    picked.add([heic, broken, '/disk/a.png']);
    await settle();
    expect(importOf.mock.calls).toEqual([[heic, false], [broken, false]]);
    expect(picked.files.map((f) => [f.path, f.name, f.note])).toEqual([
      ['/outgoing/1-IMG_1.jpg', 'IMG_1.jpg', undefined],
      ['/outgoing/2-IMG_2.heic', 'IMG_2.heic', 'unsupported_format'],
      ['/disk/a.png', 'a.png', undefined],
    ]);
    expect(picked.previews).toEqual({ '/outgoing/1-IMG_1.jpg': 'data:image/jpeg;base64,AAAA', '/outgoing/2-IMG_2.heic': null, '/disk/a.png': null });
    // The phone's files are not asked of the decoder of pictures again; a file of the disk is.
    expect(previewOf.mock.calls.map((c) => (c as unknown[])[0])).toEqual(['/disk/a.png']);
    expect(picked.unsupported).toEqual(['IMG_2.heic']);

    const go = vi.fn(async () => {});
    await picked.send(go);
    expect(go.mock.calls.map((c) => (c as unknown as [string])[0])).toEqual(['/outgoing/1-IMG_1.jpg', '/outgoing/2-IMG_2.heic', '/disk/a.png']);
    expect(picked.unsupported).toEqual([]);
  });

  it('goes by «Файл» as it is, and is sent only once its copy is made', async () => {
    let done: (f: ImportedFile) => void = () => {};
    const importOf = vi.fn((path: string) => new Promise<ImportedFile>((ok) => { done = ok; void path; }));
    const picked = new Picked(async () => null, undefined, importOf);
    picked.add([heic], { asFile: true });
    expect(importOf).toHaveBeenCalledWith(heic, true);
    // The mark is the file's: the level of the sending stays, and a lone photo of «Файл» shows no choice of it.
    expect(picked.quality).toBe('sd');
    expect(picked.pictures).toBe(false);
    const go = vi.fn(async () => {});
    const sent = picked.send(go);
    await settle();
    expect(go).not.toHaveBeenCalled();
    done({ path: '/outgoing/3-IMG_1.heic', name: 'IMG_1.heic' });
    await sent;
    // As it is in every way: a photo given by «Файл» is not made smaller either.
    expect(go.mock.calls).toEqual([['/outgoing/3-IMG_1.heic', { caption: undefined, fmt: undefined, batch: undefined, quality: 'full', asFile: true }]]);
  });

  it('taken out while it is copied stays out; one that could not be copied waits as picked', async () => {
    let done: (f: ImportedFile) => void = () => {};
    const picked = new Picked(async () => 'data:x', undefined, vi.fn(() => new Promise<ImportedFile>((ok) => { done = ok; })));
    picked.add([heic]);
    picked.remove(picked.files[0].key);
    done(copies[heic]);
    await settle();
    expect(picked.files).toEqual([]);
    expect(picked.previews).toEqual({});

    const failing = new Picked(async () => null, undefined, async () => { throw new Error('err.io'); });
    failing.add([heic]);
    await settle();
    expect(failing.files.map((f) => f.path)).toEqual([heic]);
    expect(failing.previews).toEqual({ [heic]: null });
  });

  it('a video goes with the frame of its copy', async () => {
    const poster = { jpeg: 'AAAA', width: 1920, height: 1080 };
    const posterOf = vi.fn(async () => poster);
    const videoOf = vi.fn();
    const clip = 'content://media/external/video/media/7';
    const picked = new Picked(async () => null, videoOf, async () => ({ path: '/outgoing/4-clip.mp4', name: 'clip.mp4', url: 'http://127.0.0.1:1/v' }), posterOf);
    picked.add([clip]);
    const go = vi.fn(async () => {});
    await picked.send(go);
    expect(go.mock.calls.map((c) => c as unknown as [string, { poster?: unknown }]).map((c) => [c[0], c[1].poster])).toEqual([['/outgoing/4-clip.mp4', poster]]);
    expect(posterOf).toHaveBeenCalledWith('http://127.0.0.1:1/v');
    expect(videoOf).not.toHaveBeenCalled();
  });
});

describe('the icon of a file without a picture', () => {
  it('tells a picture, a video and any other file', () => {
    expect(pickedIcon('Снимок экрана.png')).toBe('image');
    expect(pickedIcon('IMG_1.HEIC')).toBe('image');
    expect(pickedIcon('clip.mp4')).toBe('video');
    expect(pickedIcon('notes.pdf')).toBe('file');
    expect(pickedIcon('1234')).toBe('file');
  });
});

describe('the files a phone hands over', () => {
  it('are told by their address on Android and on iOS', () => {
    expect(isPhoneFile('content://media/picker/0/com.android.providers.media.photopicker/media/1000012345')).toBe(true);
    // iOS: an item of the grid, a shot of the camera, a copy of the Photo Picker.
    expect(isPhoneFile('ph://ED7AC36B-A150-4C38-BB8C-B6D696F4F2ED/L0/001')).toBe(true);
    const caches = 'file:///private/var/mobile/Containers/Data/Application/1F2E/Library/Caches/net.veydan.mobile';
    expect(isPhoneFile(`${caches}/attach-capture/9C1D.jpg`)).toBe(true);
    expect(isPhoneFile(`${caches}/attach-picked/77AB/IMG_0001.HEIC`)).toBe(true);
    // A file the document picker copied, a thumbnail, a path of a computer: not the phone's.
    expect(isPhoneFile(`${caches}/IMG_0001.HEIC`)).toBe(false);
    expect(isPhoneFile(`${caches}/attach-thumbs/ab12.jpg`)).toBe(false);
    expect(isPhoneFile('/home/u/attach-picked/a.jpg')).toBe(false);
    // An item of the grid names no kind: it goes the way a video may.
    expect(kindUnknown('ph://ED7AC36B/L0/001', '001')).toBe(true);
  });
});

describe('«Файл» among the files of a sending', () => {
  type Opts = { quality?: string; asFile?: boolean };
  const sent = (go: ReturnType<typeof vi.fn>) => go.mock.calls.map((c) => {
    const [path, o] = c as unknown as [string, Opts];
    return [path, o.quality ?? 'sd', !!o.asFile];
  });

  it('goes as it is, and the photos of the gallery picked after it at SD go at SD', async () => {
    const picked = new Picked(async () => null);
    picked.add(['/doc.pdf'], { asFile: true });
    picked.add(['/a.jpg', '/b.jpg', '/c.jpg', '/d.jpg', '/e.jpg'], { quality: 'sd' });
    expect(picked.quality).toBe('sd');
    expect(picked.pictures).toBe(true);
    const go = vi.fn(async () => {});
    await picked.send(go, 'six');
    expect(sent(go)).toEqual([
      ['/doc.pdf', 'full', true],
      ...['/a.jpg', '/b.jpg', '/c.jpg', '/d.jpg', '/e.jpg'].map((p) => [p, 'sd', false]),
    ]);
  });

  it('picked after photos at HD leaves them at HD; its own photo goes as it is', async () => {
    const picked = new Picked(async () => null);
    picked.add(['/a.jpg', '/b.jpg'], { quality: 'hd' });
    picked.add(['/c.jpg'], { asFile: true });
    expect(picked.quality).toBe('hd');
    const go = vi.fn(async () => {});
    await picked.send(go);
    expect(sent(go)).toEqual([['/a.jpg', 'hd', false], ['/b.jpg', 'hd', false], ['/c.jpg', 'full', true]]);
  });

  it('a sending that failed gives the files back with their marks', async () => {
    const picked = new Picked(async () => null);
    picked.add(['/a.jpg'], { quality: 'hd' });
    picked.add(['/b.jpg'], { asFile: true });
    let i = 0;
    await expect(picked.send(async () => { if (++i === 1) throw new Error('no host'); })).rejects.toThrow('no host');
    expect(picked.files.map((f) => [f.path, !!f.asFile])).toEqual([['/a.jpg', false], ['/b.jpg', true]]);
    expect(picked.quality).toBe('hd');
    const go = vi.fn(async () => {});
    await picked.send(go);
    expect(sent(go)).toEqual([['/a.jpg', 'hd', false], ['/b.jpg', 'full', true]]);
  });

  it('pasted, dropped or shared files carry no mark', () => {
    const picked = new Picked(async () => null);
    picked.add(['/a.jpg']);
    expect(picked.files[0].asFile).toBeUndefined();
    expect(picked.pictures).toBe(true);
  });
});

describe('the extended editor of a post', () => {
  it('shows the level of the tray at the end of its files, while a photo waits, as the tray does', () => {
    const files = editorSource.slice(editorSource.indexOf('<div class="tray-row">'), editorSource.indexOf('<PickedNotes {picked} />'));
    expect(files).toMatch(/\{#each files as f \(f\.key\)\}/);
    // After the strip of files (and its button to add), in the row with it.
    expect(files).toMatch(/<\/div>\s*\{#if picked\.pictures\}<PhotoQualityPicker value=\{picked\.quality\} onpick=\{\(q\) => picked && \(picked\.quality = q\)\} keepFocus videos=\{picked\.videos\} \/>\{\/if\}\s*<\/div>\s*$/);
  });
});

describe('a video of the tray and the level of its sending', () => {
  const MB = 1024 * 1024;
  /** The messenger's book of plans as the tray reads it: this device compresses videos or not. */
  function plans(transcoder: boolean) {
    const of = vi.fn((_path: string, quality: string) =>
      transcoder
        ? { transcoder, as_is: quality === 'full', size: 212 * MB, expected: quality === 'full' ? null : quality === 'hd' ? 20 * MB : 8 * MB, duration_ms: 60_000 }
        : { transcoder, as_is: true, size: 212 * MB, expected: null, duration_ms: null });
    return { of, transcoder };
  }

  it('shows the choice for videos alone where this device compresses them; not where they go as they are', () => {
    const phone = new Picked(async () => null, undefined, undefined, undefined, plans(true));
    phone.add(['/clip.mp4']);
    expect(phone.pictures).toBe(true);
    // The choice is named for photos and videos where it governs a video.
    expect(phone.videos).toBe(true);
    const desk = new Picked(async () => null, undefined, undefined, undefined, plans(false));
    desk.add(['/clip.mp4']);
    expect(desk.pictures).toBe(false);
    // A photo beside it shows the choice anyway.
    desk.add(['/a.jpg']);
    expect(desk.pictures).toBe(true);
    expect(desk.videos).toBe(false);
  });

  it('a video «Файл» gave shows no choice and is asked of at Full', () => {
    const book = plans(true);
    const picked = new Picked(async () => null, undefined, undefined, undefined, book);
    picked.add(['/clip.mp4'], { asFile: true });
    expect(picked.pictures).toBe(false);
    expect(picked.planOf(picked.files[0])).toMatchObject({ quality: 'full', plan: { as_is: true } });
  });

  it('asks the plan of a video at the level chosen, again when it changes; never of a photo or of a phone\'s file not copied yet', () => {
    const book = plans(true);
    const picked = new Picked(async () => null, undefined, undefined, undefined, book);
    picked.add(['/clip.mp4', '/a.jpg']);
    expect(picked.planOf(picked.files[0])).toMatchObject({ quality: 'sd', plan: { expected: 8 * MB } });
    picked.quality = 'hd';
    expect(picked.planOf(picked.files[0])).toMatchObject({ quality: 'hd', plan: { expected: 20 * MB } });
    expect(picked.planOf(picked.files[1])).toBeNull();
    expect(book.of.mock.calls.map((c) => c.slice(0, 2))).toEqual([['/clip.mp4', 'sd'], ['/clip.mp4', 'hd']]);
    const phone = new Picked(async () => null, undefined, () => new Promise<ImportedFile>(() => {}), undefined, book);
    phone.add(['content://media/picker/0/video/12.mp4']);
    expect(phone.planOf(phone.files[0])).toEqual({ quality: 'sd', plan: undefined });
  });

  it('is asked of the channels\' own command, a chat\'s of the messenger\'s', async () => {
    const api = (await import('./api.ts?raw')).default;
    expect(api).toMatch(/videoPlan: planAsker\(\(command, args\) => call<unknown>\(command, args\), 'channel_video_plan'\)/);
    const tray = (await import('./picked.svelte.ts?raw')).default;
    expect(tray).toMatch(/export const channelPlans = new VideoPlans\(\(path, quality\) => channelsApi\.videoPlan\(path, quality\)\);/);
    expect(tray).toMatch(/private plans: PlansOf = channelPlans,/);
    expect(tray).not.toMatch(/messenger_video_plan|\bvideoPlans\b/);
  });

  it('the line of its tile is the messenger\'s, in both trays', async () => {
    const tray = (await import('./PickedTray.svelte?raw')).default;
    expect(tray).toMatch(/<PickedVideoSize \{picked\} file=\{p\} \/>/);
    expect(editorSource).toMatch(/<PickedVideoSize \{picked\} file=\{f\} \/>/);
    const line = (await import('./PickedVideoSize.svelte?raw')).default;
    expect(line).toMatch(/import \{ bytes, planLabel \} from '\$lib\/messenger\/seams\/shared';/);
    expect(line).toMatch(/msg_video_not_compressed/);
  });
});

describe('a photo of the tray and the level of its sending', () => {
  const KB = 1024;
  const MB = 1024 * KB;
  const fmt = (n: number) => (n >= MB ? `${Math.round(n / MB)} MB` : `${Math.round(n / KB)} KB`);
  /** The messenger's book of photos as the tray reads it: what each level makes of a 16 MB photo. */
  function photos(answer: (path: string, quality: PhotoQuality) => PhotoPlan | null | undefined = (_p, quality) =>
    ({ as_is: false, size: 16 * MB, expected: quality === 'hd' ? 900 * KB : 227 * KB, dim: [1280, 960] })) {
    return { of: vi.fn(answer), forget: vi.fn<(path: string) => void>(), sent: vi.fn<(path: string) => void>() };
  }
  const tray = (book: ReturnType<typeof photos>, importOf?: () => Promise<ImportedFile>) =>
    new Picked(async () => null, undefined, importOf, undefined, undefined, book);

  it('asks a photo at the level chosen, again when it changes; never at Full, of one «Файл» gave, of a GIF or a video', () => {
    const book = photos();
    const picked = tray(book);
    picked.add(['/a.jpg', '/b.gif', '/clip.mp4']);
    picked.add(['/c.png'], { asFile: true });
    expect(picked.photoWords(picked.files[0], fmt)).toEqual({ size: '16 MB', to: '227 KB', line: '16 MB → 227 KB', uncompressed: false, pending: false });
    picked.quality = 'hd';
    expect(picked.photoWords(picked.files[0], fmt)?.to).toBe('900 KB');
    for (const f of picked.files.slice(1)) expect(picked.photoPlanOf(f), f.name).toBeNull();
    picked.quality = 'full';
    expect(picked.photoPlanOf(picked.files[0])).toBeNull();
    expect(picked.photoWords(picked.files[0], fmt)).toBeNull();
    expect(book.of.mock.calls).toEqual([['/a.jpg', 'sd'], ['/a.jpg', 'hd']]);
  });

  it('says the size alone of a photo that goes as it is, nothing while it is made or when its question failed', () => {
    const asIs = tray(photos(() => ({ as_is: true, size: 40 * KB, expected: 40 * KB, dim: null })));
    asIs.add(['/small.jpg']);
    expect(asIs.photoWords(asIs.files[0], fmt)).toMatchObject({ size: '40 KB', to: '', line: '40 KB' });
    const making = tray(photos(() => undefined));
    making.add(['/a.jpg']);
    expect(making.photoPlanOf(making.files[0])).toEqual({ plan: undefined });
    expect(making.photoWords(making.files[0], fmt)).toBeNull();
    const failed = tray(photos(() => null));
    failed.add(['/a.jpg']);
    expect(failed.photoWords(failed.files[0], fmt)).toBeNull();
  });

  it('a phone\'s photo is asked of its copy, never of what the picker handed over', () => {
    const book = photos();
    const picked = tray(book, () => new Promise<ImportedFile>(() => {}));
    picked.add(['content://media/picker/0/image/12.jpg']);
    expect(picked.photoPlanOf(picked.files[0])).toEqual({ plan: undefined });
    expect(book.of).not.toHaveBeenCalled();
  });

  it('is asked of the channels\' own command', async () => {
    const api = (await import('./api.ts?raw')).default;
    expect(api).toMatch(/photoPlan: planAsker\(\(command, args\) => call<unknown>\(command, args\), 'channel_photo_plan'\)/);
    const src = (await import('./picked.svelte.ts?raw')).default;
    expect(src).toMatch(/export const channelPhotoPlans = new PhotoPlans\(\(path, quality\) => channelsApi\.photoPlan\(path, quality\), /);
    expect(src).toMatch(/private photoPlans: PhotoPlansOf = channelPhotoPlans,/);
    expect(src).not.toMatch(/messenger_photo_plan|\bphotoPlans\.of\(p/);
  });

  it('both trays show its badge beside a video\'s, and the tile\'s title says what is sent', async () => {
    const trayRaw = (await import('./PickedTray.svelte?raw')).default;
    expect(trayRaw).toMatch(/<PickedVideoSize \{picked\} file=\{p\} \/>\s*<PickedPhotoSize \{picked\} file=\{p\} \/>/);
    expect(editorSource).toMatch(/<PickedVideoSize \{picked\} file=\{f\} \/>\s*<PickedPhotoSize \{picked\} file=\{f\} \/>/);
    expect(trayRaw).toMatch(/title=\{photo \? `\$\{p\.name\} · \$\{photo\.line\}` : p\.name\}/);
    expect(editorSource).toMatch(/title=\{photo \? `\$\{f\.name\} · \$\{photo\.line\}` : f\.name\}/);
    const badge = (await import('./PickedPhotoSize.svelte?raw')).default;
    expect(badge).toMatch(/picked\.photoWords\(file, \(n\) => bytes\(n, localeTag\(\$locale\)\)\)/);
    expect(badge).toMatch(/<span>\{label\.size\}<\/span>\{#if label\.to\}<span>\{label\.to\}<\/span>\{\/if\}/);
    // The same class as a video's badge: a tile with no picture puts its icon over it.
    expect(badge).toMatch(/<span class="vsize">/);
  });
});

describe('a photo let go of', () => {
  const KB = 1024;
  /** The messenger's real book of photos, over a runtime that answers at once and is told what is let go. */
  function book() {
    const ask = vi.fn(async (_path: string, quality: string) => ({ as_is: false, size: 4096 * KB, expected: quality === 'hd' ? 900 * KB : 227 * KB, dim: null }));
    const forget = vi.fn(async (_path: string) => undefined);
    return { ask, forget, plans: new PhotoPlans(ask, forget) };
  }
  const tray = (plans: PhotoPlans) => new Picked(async () => null, undefined, undefined, undefined, undefined, plans);
  /** The answers already given have run their `then`s. */
  const turns = async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); };

  it('taken out: the runtime is told once, what was learnt goes, picked again it is asked again', async () => {
    const { ask, forget, plans } = book();
    const picked = tray(plans);
    picked.add(['/a.jpg']);
    picked.photoPlanOf(picked.files[0]);
    await turns();
    expect(picked.photoPlanOf(picked.files[0])?.plan?.expected).toBe(227 * KB);
    picked.remove(picked.files[0].key);
    expect(forget.mock.calls).toEqual([['/a.jpg']]);
    picked.add(['/a.jpg']);
    expect(picked.photoPlanOf(picked.files[0])).toEqual({ plan: undefined });
    expect(ask).toHaveBeenCalledTimes(2);
  });

  it('the same file picked twice: one tile taken out lets nothing go while the other holds it', async () => {
    const { forget, plans } = book();
    const picked = tray(plans);
    picked.add(['/a.jpg', '/a.jpg']);
    picked.photoPlanOf(picked.files[0]);
    await turns();
    picked.remove(picked.files[0].key);
    expect(forget).not.toHaveBeenCalled();
    expect(picked.photoPlanOf(picked.files[0])?.plan?.expected).toBe(227 * KB);
    picked.remove(picked.files[0].key);
    expect(forget.mock.calls).toEqual([['/a.jpg']]);
  });

  it('the tray emptied unsent (another channel, the page closed): each photo asked of is let go, nothing else', async () => {
    const { forget, plans } = book();
    const picked = tray(plans);
    picked.add(['/a.jpg', '/b.png', '/c.gif', '/clip.mp4']);
    picked.add(['/d.jpg'], { asFile: true });
    for (const f of picked.files) picked.photoPlanOf(f);
    picked.clear();
    expect(forget.mock.calls).toEqual([['/a.jpg'], ['/b.png']]);
  });

  it('never asked (Full): nothing to tell', () => {
    const { forget, plans } = book();
    const picked = tray(plans);
    picked.quality = 'full';
    picked.add(['/a.jpg']);
    picked.photoPlanOf(picked.files[0]);
    picked.clear();
    expect(forget).not.toHaveBeenCalled();
  });

  it('sent: nothing is told, what was learnt goes, and the same file picked again is asked again', async () => {
    const { ask, forget, plans } = book();
    const picked = tray(plans);
    picked.add(['/a.jpg', '/a.jpg']);
    picked.photoPlanOf(picked.files[0]);
    await turns();
    await picked.send(async () => undefined);
    expect(forget).not.toHaveBeenCalled();
    picked.add(['/a.jpg']);
    expect(picked.photoPlanOf(picked.files[0])).toEqual({ plan: undefined });
    expect(ask).toHaveBeenCalledTimes(2);
  });

  it('a sending refused: the photo waits again with what was learnt of it, nothing told', async () => {
    const { ask, forget, plans } = book();
    const picked = tray(plans);
    picked.add(['/a.jpg']);
    picked.photoPlanOf(picked.files[0]);
    await turns();
    await expect(picked.send(async () => { throw new Error('err.offline'); })).rejects.toThrow('err.offline');
    expect(picked.files.map((f) => f.path)).toEqual(['/a.jpg']);
    expect(picked.photoPlanOf(picked.files[0])?.plan?.expected).toBe(227 * KB);
    expect(forget).not.toHaveBeenCalled();
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it('a runtime that refuses the telling: nothing is thrown, nothing said', async () => {
    const error = vi.spyOn(console, 'error');
    const plans = new PhotoPlans(async () => ({ as_is: false, size: 4096 * KB, expected: 227 * KB, dim: null }), async () => { throw new Error('unknown command'); });
    const picked = tray(plans);
    picked.add(['/a.jpg']);
    picked.photoPlanOf(picked.files[0]);
    expect(() => picked.clear()).not.toThrow();
    await turns();
    expect(error).not.toHaveBeenCalled();
  });

  it('is told through the channels\' own command, and the pages empty their tray when they close', async () => {
    const api = (await import('./api.ts?raw')).default;
    expect(api).toMatch(/photoForget: \(path: string\) => call<void>\('channel_photo_forget', \{ path \}\)/);
    const src = (await import('./picked.svelte.ts?raw')).default;
    expect(src).toMatch(/new PhotoPlans\(\(path, quality\) => channelsApi\.photoPlan\(path, quality\), \(path\) => channelsApi\.photoForget\(path\)\);/);
    for (const page of [(await import('./ChannelFeed.svelte?raw')).default, (await import('./ThreadView.svelte?raw')).default]) {
      expect(page).toMatch(/onDestroy\(\(\) => tray\.clear\(\)\);/);
    }
  });
});


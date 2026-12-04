// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { attachmentOfAssetUrl, attachmentSrc, unresolveAssetSrc, unresolveBlobSrc } from '$lib/notes/unresolveSrc';

const enc = encodeURIComponent;
const ID = '3f2b8c1e-0d4a-4c55-9a17-6b2d8e5f1a90';

describe('unresolveAssetSrc', () => {
  it('maps the three forms convertFileSrc makes back to the relative path', () => {
    const path = `/Users/me/notes/attachments/${ID}/photo.png`;
    for (const prefix of ['asset://localhost/', 'http://asset.localhost/', 'https://asset.localhost/']) {
      expect(unresolveAssetSrc(prefix + enc(path))).toBe(`attachments/${ID}/photo.png`);
    }
  });

  it('takes Windows paths with backslashes', () => {
    const path = `C:\\Users\\me\\notes\\attachments\\${ID}\\photo.png`;
    expect(unresolveAssetSrc(`http://asset.localhost/${enc(path)}`)).toBe(`attachments/${ID}/photo.png`);
    expect(unresolveAssetSrc(`http://asset.localhost/${enc(`C:/Users/me/attachments/n1/a.png`)}`)).toBe('attachments/n1/a.png');
  });

  it('writes the name as the editor writes a link: spaces, parentheses, unicode', () => {
    const name = "my photo (1) é 日本.png";
    const url = `asset://localhost/${enc(`/base/attachments/${ID}/${name}`)}`;
    expect(unresolveAssetSrc(url)).toBe(attachmentSrc(ID, name));
    expect(unresolveAssetSrc(url)).toBe(`attachments/${ID}/my%20photo%20%281%29%20%C3%A9%20%E6%97%A5%E6%9C%AC.png`);
  });

  it('takes any note id of a plain shape, not only the open one', () => {
    expect(attachmentOfAssetUrl(`asset://localhost/${enc('/b/attachments/other-note_2/x.png')}`)).toEqual({ noteId: 'other-note_2', name: 'x.png' });
  });

  it('leaves foreign and malformed URLs as they are', () => {
    const same = [
      'https://example.org/attachments/n1/a.png',
      'data:image/png;base64,AAAA',
      'attachments/n1/a.png',
      './pic.png',
      'blob:http://localhost/abc',
      `asset://localhost/${enc('/base/images/n1/a.png')}`,
      `asset://localhost/${enc('/base/attachments/n1/sub/a.png')}`,
      `asset://localhost/${enc('/base/attachments/a.b/a.png')}`,
      `asset://localhost/${enc('/base/attachments/n1/')}`,
      'asset://localhost/%E0%A4%A',
      '',
    ];
    for (const s of same) expect(unresolveAssetSrc(s)).toBe(s);
  });
});

describe('unresolveBlobSrc', () => {
  const table: Record<string, string> = { 'a b.png': 'blob:http://x/1', 'c.png': 'blob:http://x/2' };
  const un = unresolveBlobSrc(() => 'n1', () => table);

  it('maps a blob URL of the table back to its attachment', () => {
    expect(un('blob:http://x/1')).toBe('attachments/n1/a%20b.png');
    expect(un('blob:http://x/2')).toBe('attachments/n1/c.png');
  });

  it('leaves an unknown blob URL and anything else', () => {
    expect(un('blob:http://x/9')).toBe('blob:http://x/9');
    expect(un('https://example.org/a.png')).toBe('https://example.org/a.png');
    expect(un('attachments/n1/a.png')).toBe('attachments/n1/a.png');
  });

  it('takes a Map too', () => {
    const m = new Map([['d.png', 'blob:http://x/3']]);
    expect(unresolveBlobSrc(() => 'n2', () => m)('blob:http://x/3')).toBe('attachments/n2/d.png');
  });
});

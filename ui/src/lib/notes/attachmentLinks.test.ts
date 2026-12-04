// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { hasAttachmentLink, stripAttachmentLinks } from '$lib/notes/attachmentLinks';
import { attachmentHref, markdownDestination } from '$lib/notes/markdown';

const ID = 'n1';
const strip = (t: string, name = 'a.png') => stripAttachmentLinks(t, ID, name);

describe('stripAttachmentLinks', () => {
  it('takes an image alone on its line with the line', () => {
    expect(strip('Hello\n![a.png](attachments/n1/a.png)\nWorld')).toBe('Hello\nWorld');
    expect(strip('![a.png](attachments/n1/a.png)\nWorld')).toBe('World');
    expect(strip('Hello\n![a.png](attachments/n1/a.png)')).toBe('Hello');
    expect(strip('![x](attachments/n1/a.png)')).toBe('');
  });

  it('leaves no double blank line behind', () => {
    expect(strip('A\n\n![a.png](attachments/n1/a.png)\n\nB')).toBe('A\n\nB');
  });

  it('replaces a link in a sentence by its text, drops an image in a sentence', () => {
    expect(strip('See [the file](attachments/n1/a.png) now', 'a.png')).toBe('See the file now');
    expect(strip('Look ![x](attachments/n1/a.png) here')).toBe('Look  here');
  });

  it('knows the name raw, as encodeURIComponent and in the app encoding', () => {
    const name = "my file (1)'.png";
    const rel = `attachments/${ID}/${name}`;
    const app = markdownDestination(attachmentHref(rel));
    expect(stripAttachmentLinks(`![x](${app})`, ID, name)).toBe('');
    expect(stripAttachmentLinks(`![x](attachments/${ID}/${encodeURIComponent(name)})`, ID, name)).toBe('');
    expect(stripAttachmentLinks(`![x](<${rel}>)`, ID, name)).toBe('');
    expect(stripAttachmentLinks(`pre [t](attachments/${ID}/${encodeURIComponent('é ü.png')}) post`, ID, 'é ü.png')).toBe('pre t post');
    expect(stripAttachmentLinks(`![x](attachments/${ID}/%c3%a9.png)`, ID, 'é.png')).toBe('');
  });

  it('takes a title and a leading ./', () => {
    expect(strip('![a](./attachments/n1/a.png "A title")')).toBe('');
    expect(strip("[a](attachments/n1/a.png 'T') end")).toBe('a end');
  });

  it('takes an <img> the editor writes for a resized picture', () => {
    expect(strip('x\n<img src="attachments/n1/a.png" alt="a" width="200">\ny')).toBe('x\ny');
    expect(stripAttachmentLinks('<img src="attachments/n1/my%20pic.png" alt="" width="10">', ID, 'my pic.png')).toBe('');
  });

  it('matches the name as a whole segment', () => {
    const t = '![a](attachments/n1/a.png.bak)\n![b](attachments/n1/aa.png)\n![c](attachments/n1/xa.png)';
    expect(strip(t)).toBe(t);
    expect(strip('![a](attachments/n1/a.png)\n![b](attachments/n1/a.png.bak)')).toBe('![b](attachments/n1/a.png.bak)');
  });

  it('leaves other notes, other names and other text alone', () => {
    const t = '![a](attachments/n2/a.png)\n![b](attachments/n1/b.png)\n[a.png](https://example.com/attachments/n1/a.png-not)\nplain a.png';
    expect(strip(t)).toBe(t);
  });

  it('removes every link to the file', () => {
    expect(strip('![a](attachments/n1/a.png)\ntext [a](attachments/n1/a.png)\n![a](<attachments/n1/a.png>)')).toBe('text a');
  });
});

describe('hasAttachmentLink', () => {
  it('tells whether the text links the file', () => {
    expect(hasAttachmentLink('![a](attachments/n1/a.png)', ID, 'a.png')).toBe(true);
    expect(hasAttachmentLink('![a](attachments/n1/a.png.bak)', ID, 'a.png')).toBe(false);
    expect(hasAttachmentLink('nothing', ID, 'a.png')).toBe(false);
  });
});

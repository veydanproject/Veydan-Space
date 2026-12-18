// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { addItem, newDoc } from './model';
import { drawOut } from './paint';
import { drawText, layout, LINE_HEIGHT, OUTLINE, PLATE_PAD_X, PLATE_PAD_Y, readableOn, typed, wrapLines, type TextKit, type Typing } from './text';
import type { Stroke, TextItem, TextStyle } from './types';

// Every character 10 px wide, as a fixed-width face would be.
const ten = (s: string) => Array.from(s).length * 10;

describe('the lines of a text', () => {
  it('break between words at the width', () => {
    expect(wrapLines('hello world foo', 110, ten)).toEqual(['hello world', 'foo']);
    expect(wrapLines('hello world foo', 109, ten)).toEqual(['hello', 'world foo']);
    expect(wrapLines('a b c', 1000, ten)).toEqual(['a b c']);
  });

  it('cut a word longer than a line where it no longer fits', () => {
    expect(wrapLines('abcdefghijklmnop', 50, ten)).toEqual(['abcde', 'fghij', 'klmno', 'p']);
    expect(wrapLines('hi abcdefghij k', 50, ten)).toEqual(['hi', 'abcde', 'fghij', 'k']);
  });

  it('cut Chinese, which has no spaces, where a line is full', () => {
    expect(wrapLines('我们今天去公园散步', 40, ten)).toEqual(['我们今天', '去公园散', '步']);
  });

  it('keep the user’s own line breaks and empty lines', () => {
    expect(wrapLines('a\n\nb', 100, ten)).toEqual(['a', '', 'b']);
    expect(wrapLines('', 100, ten)).toEqual(['']);
  });

  it('drop the spaces at the end of a broken line', () => {
    expect(wrapLines('aaaa    bbbb', 60, ten)).toEqual(['aaaa', 'bbbb']);
  });
});

const item = (text: string, style: TextStyle = 'plain', color = '#ffffff'): TextItem => ({
  kind: 'text', id: 1, text, color, style, at: { x: 100, y: 50 }, size: 20, scale: 2, angle: 0.5,
});
// Half the size per character.
const half = (s: string, px: number) => s.length * px * 0.5;

describe('the box of a text', () => {
  it('is the widest line by the lines, at scale 1', () => {
    expect(layout(item('ab\nabcd'), half)).toEqual({ lines: ['ab', 'abcd'], box: { w: 40, h: 2 * LINE_HEIGHT * 20 } });
  });

  it('takes the plate and the outline in', () => {
    expect(layout(item('abcd', 'plate'), half).box).toEqual({ w: 40 + 2 * PLATE_PAD_X * 20, h: LINE_HEIGHT * 20 + 2 * PLATE_PAD_Y * 20 });
    const o = layout(item('abcd', 'outline'), half).box;
    expect(o.w).toBeCloseTo(40 + OUTLINE * 20, 9);
    expect(o.h).toBeCloseTo(LINE_HEIGHT * 20 + OUTLINE * 20, 9);
  });

  it('is empty for an empty text', () => {
    expect(layout(item(''), half).box.w).toBe(0);
  });
});

describe('the letters that read on a colour', () => {
  it('are near-black on light colours and white on dark and strong ones', () => {
    for (const c of ['#ffffff', '#fff', '#ffcc00', '#ff9500', '#34c759', 'rgb(255, 255, 255)']) expect(readableOn(c), c).toBe('#111111');
    for (const c of ['#000000', '#000', '#ff3b30', '#0a84ff', '#af52de', 'rgba(10, 20, 30, 0.5)']) expect(readableOn(c), c).toBe('#ffffff');
  });

  it('are white for a colour it cannot read', () => {
    expect(readableOn('papayawhip')).toBe('#ffffff');
  });
});

describe('the typing done', () => {
  const doc = newDoc({ w: 800, h: 600 });
  const typing = (over: Partial<Typing> = {}): Typing => ({
    id: null, at: { x: 10, y: 20 }, size: 40, angle: -Math.PI / 2, color: '#ff3b30', style: 'plate', text: '', ...over,
  });

  it('adds a new text, level, at scale 1, and selects it', () => {
    const r = typed(doc, typing(), 'hi\nthere');
    expect(r.id).toBe(1);
    expect(r.doc.items).toEqual([{ kind: 'text', id: 1, text: 'hi\nthere', color: '#ff3b30', style: 'plate', at: { x: 10, y: 20 }, size: 40, scale: 1, angle: -Math.PI / 2 }]);
  });

  it('adds nothing for no words', () => {
    expect(typed(doc, typing(), '  \n ')).toEqual({ doc, id: null });
  });

  it('changes the words, colour and style of a text, or takes it away when its words are gone', () => {
    const one = typed(doc, typing(), 'old').doc;
    const old = one.items[0] as TextItem;
    const changed = typed(one, typing({ id: 1, color: '#ffffff', style: 'outline' }), 'new');
    expect(changed.doc.items[0]).toEqual({ ...old, text: 'new', color: '#ffffff', style: 'outline' });
    expect(changed.id).toBe(1);
    const gone = typed(one, typing({ id: 1 }), ' ');
    expect(gone.id).toBeNull();
    expect(gone.doc.items).toEqual([]);
    expect(typed(one, typing({ id: 1 }), 'old')).toEqual({ doc: one, id: 1 });
  });
});

// A context that writes down what is done to it.
function fake(log: string[]) {
  const state: Record<string, unknown> = {};
  return new Proxy({} as Record<string, unknown>, {
    get(_, k) {
      if (k === 'getTransform') return () => ({ a: 2, b: 0 });
      if (k === 'canvas') return { width: 100, height: 100 };
      if (typeof k === 'string' && k in state) return state[k];
      return (...args: unknown[]) => log.push(`${String(k)}(${args.map((a) => (typeof a === 'number' ? Math.round(a * 100) / 100 : typeof a === 'string' ? a : 'x')).join(',')})`);
    },
    set(_, k, v) {
      state[k as string] = v;
      log.push(`${String(k)}=${typeof v === 'number' ? Math.round(v * 100) / 100 : v}`);
      return true;
    },
  }) as unknown as CanvasRenderingContext2D;
}
const drawn = (it: TextItem) => {
  const log: string[] = [];
  drawText(fake(log), it, layout(it, half), 'Face');
  return log;
};
const idx = (log: string[], s: string) => log.findIndex((l) => l.startsWith(s));

describe('a text drawn', () => {
  it('stands at its place, turned and scaled, in the app’s face, centred', () => {
    const log = drawn(item('ab'));
    expect(log.slice(0, 7)).toEqual(['save()', 'translate(100,50)', 'rotate(0.5)', 'scale(2,2)', 'font=600 20px Face', 'textAlign=center', 'textBaseline=middle']);
    expect(log).toContain('fillText(ab,0,0)');
    expect(log[log.length - 1]).toBe('restore()');
  });

  it('puts its lines a line apart round the middle', () => {
    const log = drawn(item('a\nb'));
    expect(log).toContain('fillText(a,0,-12.5)');
    expect(log).toContain('fillText(b,0,12.5)');
  });

  it('lays a plate of its colour under letters that read on it', () => {
    const log = drawn(item('ab', 'plate', '#ffcc00'));
    expect(idx(log, 'fill()')).toBeLessThan(idx(log, 'fillText('));
    expect(log.filter((l) => l.startsWith('fillStyle='))).toEqual(['fillStyle=#ffcc00', 'fillStyle=#111111']);
  });

  it('draws the line round outlined letters first, in the colour that reads', () => {
    const log = drawn(item('ab', 'outline', '#ff3b30'));
    expect(log).toContain('strokeStyle=#ffffff');
    expect(log).toContain(`lineWidth=${Math.round((20 / 7) * 100) / 100}`);
    expect(log).toContain('lineJoin=round');
    expect(log.filter((l) => l.startsWith('strokeText(')).length).toBe(1);
    expect(idx(log, 'strokeText(')).toBeLessThan(idx(log, 'fillText('));
  });

  it('gives light plain letters a shadow the size of the device’s pixels, and dark ones none', () => {
    const light = drawn(item('ab', 'plain', '#ffffff'));
    expect(light).toContain(`shadowBlur=${Math.round(0.18 * 20 * 2 * 100) / 100}`);
    expect(drawn(item('ab', 'plain', '#000000')).some((l) => l.startsWith('shadow'))).toBe(false);
  });

  it('draws nothing for no words', () => {
    expect(drawn(item(''))).toEqual([]);
  });
});

describe('the picture with its texts', () => {
  it('draws the texts after the paint, in their order, leaving out the one being typed', () => {
    const line: Stroke = { kind: 'stroke', id: 1, ink: 'pen', color: '#fff', width: 2, points: [{ x: 1, y: 1 }] };
    let doc = addItem(newDoc({ w: 200, h: 100 }), { ...item('one'), id: 2 });
    doc = addItem(doc, line);
    doc = addItem(doc, { ...item('two'), id: 3 });
    doc = addItem(doc, { ...item('three'), id: 4 });
    const kit: TextKit = { family: 'Face', measure: half, layout: (it) => layout(it, half) };
    const log: string[] = [];
    drawOut(fake(log), doc, {} as CanvasImageSource, {} as CanvasImageSource, 1, { kit, skip: 3 });
    const texts = log.filter((l) => l.startsWith('fillText(')).map((l) => l.split(',')[0]);
    expect(texts).toEqual(['fillText(one', 'fillText(three']);
    expect(log.filter((l) => l.startsWith('drawImage(')).length).toBe(2);
    expect(idx(log, 'drawImage(')).toBeLessThan(idx(log, 'fillText('));
  });
});

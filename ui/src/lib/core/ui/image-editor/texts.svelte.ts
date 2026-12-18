// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the screen keeps about the texts: the selected one, the one whose
// words are being typed, and the colour and look the next text starts with.
// The colour and the look picked go to the text being typed or the selected
// one (one step) and stay the choice for the next.

import { removeItem, replaceItem } from './model';
import { typed, type Typing } from './text';
import { last, nextStyle } from './tools';
import type { Doc, Point, TextItem } from './types';

export interface TextsHost {
  /** The history's document. */
  readonly doc: Doc | null;
  /** What is shown: the document of a gesture under way, or the history's. */
  readonly shown: Doc | null;
  step(doc: Doc): void;
}

const textOf = (d: Doc | null, id: number | null) =>
  !d || id === null ? null : (d.items.find((i): i is TextItem => i.kind === 'text' && i.id === id) ?? null);

export class Texts {
  selected = $state<number | null>(null);
  typing = $state<Typing | null>(null);
  /** How wide a typed line may be for the text to fit across the picture (Stage's `room`). */
  room = $state(Infinity);
  color = $state(last.textColor);
  style = $state(last.textStyle);

  constructor(private host: TextsHost) {}

  /** The selected text as it is shown. */
  get sel(): TextItem | null {
    return textOf(this.host.shown, this.selected);
  }

  get any(): boolean {
    return !!this.host.shown?.items.some((i) => i.kind === 'text');
  }

  /** An undo, a redo or a clear may take the selected text away: the selection goes with it. */
  prune() {
    if (this.selected !== null && this.host.doc && !textOf(this.host.doc, this.selected)) this.selected = null;
  }

  add(at: Point, size: number, angle: number, room: number) {
    this.selected = null;
    this.room = room;
    this.typing = { id: null, at, size, angle, color: this.color, style: this.style, text: '' };
  }

  edit(id: number, room: number) {
    const it = textOf(this.host.doc, id);
    if (!it) return;
    this.room = room;
    this.selected = id;
    this.typing = { id, at: it.at, size: it.size, angle: it.angle, color: it.color, style: it.style, text: it.text };
  }

  /** The words of the field kept: empty ones take the text away or add nothing. */
  typed(words: string) {
    const ty = this.typing;
    this.typing = null;
    const doc = this.host.doc;
    if (!ty || !doc) return;
    const r = typed(doc, ty, words);
    if (r.doc !== doc) this.host.step(r.doc);
    this.selected = r.id;
  }

  pickColor(c: string) {
    this.color = c;
    const sel = this.sel;
    const doc = this.host.doc;
    if (this.typing) this.typing = { ...this.typing, color: c };
    else if (sel && doc && sel.color !== c) this.host.step(replaceItem(doc, { ...sel, color: c }));
  }

  stepStyle() {
    const sel = this.sel;
    const doc = this.host.doc;
    const next = nextStyle(this.typing?.style ?? sel?.style ?? this.style);
    this.style = next;
    if (this.typing) this.typing = { ...this.typing, style: next };
    else if (sel && doc) this.host.step(replaceItem(doc, { ...sel, style: next }));
  }

  remove(id: number) {
    const doc = this.host.doc;
    if (doc && textOf(doc, id)) this.host.step(removeItem(doc, id));
    this.selected = null;
  }
}

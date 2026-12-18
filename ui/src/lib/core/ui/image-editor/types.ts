// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The picture editor (platform-spec 6.3): what a module hands to it, what it
// hands back, and the document it keeps while the user draws.
//
// Every coordinate of the document is in the pixels of the source picture as
// it was given, before the crop and the turn: a crop or a turn made later
// never moves what was drawn. The screen and the file that leaves are both
// drawn from the document by one function (`render.ts`), each at its scale.

export interface Point {
  x: number;
  y: number;
}

export interface Size {
  w: number;
  h: number;
}

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** What a module gives: the picture as a `data:` or `blob:` address or its bytes (never another origin's address: it would taint the canvas). */
export interface EditSource {
  src: string | Blob;
  /** The file's name; the result keeps it, with the extension of what it became. */
  name: string;
  /** The type of the source when the address does not say it (`image/png` keeps the result a PNG). */
  mime?: string;
}

/** What the editor gives back on «Готово». */
export interface EditedImage {
  blob: Blob;
  name: string;
  width: number;
  height: number;
}

/** What a stroke leaves: paint, see-through paint, paint with a head, the blurred picture, or the paint gone. */
export type Ink = 'pen' | 'marker' | 'arrow' | 'blur' | 'eraser';

export interface StrokePoint extends Point {
  /** The pressure of a stylus, 0–1; none for a finger or a mouse. */
  p?: number;
}

export interface Stroke {
  kind: 'stroke';
  id: number;
  ink: Ink;
  /** A CSS colour; means nothing to `blur` and `eraser`. */
  color: string;
  /** The width of the line, in pixels of the source. */
  width: number;
  points: StrokePoint[];
}

/** Letters alone, letters on a plate of the colour, letters with a line around them. */
export type TextStyle = 'plain' | 'plate' | 'outline';

export interface TextItem {
  kind: 'text';
  id: number;
  /** Lines are parted by `\n`. */
  text: string;
  color: string;
  style: TextStyle;
  /** The centre of the text. */
  at: Point;
  /** The height of the letters at `scale` 1, in pixels of the source. */
  size: number;
  scale: number;
  /** Radians, clockwise. */
  angle: number;
}

export type Item = Stroke | TextItem;

/** Quarter turns clockwise. */
export type Turn = 0 | 90 | 180 | 270;

export interface Doc {
  /** The size of the source picture. */
  source: Size;
  /** The part that is kept, in the source's own pixels (before the turn). */
  crop: Rect;
  /** How the kept part is turned on the way out. */
  turn: Turn;
  /** In the order they were made: strokes are painted in it, texts lie over all the paint. */
  items: Item[];
}

/** The steps of the editing: `now` is what is shown; a document is never changed in place. */
export interface History {
  past: Doc[];
  now: Doc;
  future: Doc[];
}

/** What the screen of the editor takes (`ImageEditor.svelte`); the host gives it. */
export interface ImageEditorProps {
  source: EditSource;
  ondone: (result: EditedImage) => void;
  /** The user leaves without a result; the host asks about unsaved changes before calling the editor's own close. */
  oncancel: () => void;
  /** Tells the host whether there is anything to lose, so its way back can ask first. */
  ondirty?: (dirty: boolean) => void;
}

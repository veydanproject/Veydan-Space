// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What Stage.svelte gives the hand of each tab (drawHand.ts, textHand.ts,
// cropHand.svelte.ts) and what it asks of it. The stage owns the canvas, the
// view and the pointers; the hand of the tab turns the pointers into strokes,
// texts or the frame.

import type { PointerIn, WheelIn } from './gestures';
import type { Doc, Point, StrokePoint } from './types';

/** Where the picture shown lies on the stage: `stage = out * scale + (x, y)`. */
export interface Place {
  scale: number;
  x: number;
  y: number;
}

/** The view's part of the gestures: a two-finger move or a pan, and the wheel's zoom. */
export type ViewAction =
  | { type: 'view-start' }
  | { type: 'view'; scale: number; from: Point; to: Point }
  | { type: 'zoom'; factor: number; at: Point };

export interface StageCtx {
  /** The document the hand works on: the history's, or the one of a gesture under way. */
  readonly doc: Doc;
  place(): Place;
  /** A point of the stage in the source (through the picture shown). */
  toSource(p: Point & { p?: number }, pl: Place): StrokePoint;
  /** A point of the source on the stage. */
  toStage(p: Point, pl: Place): Point;
  /** Whether a point of the stage lies on the picture shown. */
  inside(p: Point): boolean;
  /** How wide a line typed at TEXT_SCREEN_PX may be so that, `px` tall on the screen, it fits across the picture seen. */
  roomFor(px: number, pl: Place): number;
  view(a: ViewAction): void;
  capture(id: number): void;
  invalidate(): void;
}

export interface Hand {
  down(e: PointerIn): void;
  /** `points`: the coalesced moves of this event, the event's own when there are none. */
  move(e: PointerIn, points: PointerIn[]): void;
  up(e: PointerIn): void;
  cancel(e: PointerIn): void;
  wheel(w: WheelIn): void;
  /** A gesture still runs. */
  readonly busy: boolean;
  /** The space bar is held: a drag pans. */
  space: boolean;
  /** The cursor of a mouse resting at a point of the stage. */
  cursorAt(p: Point): string;
  destroy(): void;
}

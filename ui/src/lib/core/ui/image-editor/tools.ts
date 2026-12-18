// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The drawing tools of the picture editor: which there are, the colours on
// offer, how wide each one paints, and the choice the user made last, kept
// while the app runs so the next picture opens with the same pen in hand.

import type { TranslationKey } from '$lib/core/i18n';
import type { Ink, TextStyle } from './types';

/** The tools in the order of the bar, with their icon and the key of their name. */
export const INKS: { ink: Ink; icon: string; label: TranslationKey }[] = [
  { ink: 'pen', icon: 'brush', label: 'imged_tool_pen' },
  { ink: 'marker', icon: 'highlighter', label: 'imged_tool_marker' },
  { ink: 'arrow', icon: 'arrow-up-right', label: 'imged_tool_arrow' },
  { ink: 'blur', icon: 'blur', label: 'imged_tool_blur' },
  { ink: 'eraser', icon: 'eraser', label: 'imged_tool_eraser' },
];

/** The colours on offer: white, black, red, orange, yellow, green, blue, purple. */
export const COLORS = ['#ffffff', '#000000', '#ff3b30', '#ff9500', '#ffcc00', '#34c759', '#0a84ff', '#af52de'];

/** The width the slider gives, in pixels of the screen. */
export const WIDTH_MIN = 2;
export const WIDTH_MAX = 40;

/** How many times the chosen width each tool paints: a marker and a blur cover more than a pen. */
export const INK_WIDTH: Record<Ink, number> = { pen: 1, arrow: 1, marker: 2.5, blur: 4, eraser: 2.5 };

/** Whether the colour means anything to the tool. */
export const inkHasColor = (ink: Ink) => ink !== 'blur' && ink !== 'eraser';

/** The styles of a text in the order the style button steps through them, with their icon and name. */
export const TEXT_STYLES: { style: TextStyle; icon: string; label: TranslationKey }[] = [
  { style: 'plain', icon: 'case-sensitive', label: 'imged_text_plain' },
  { style: 'plate', icon: 'text-plate', label: 'imged_text_plate' },
  { style: 'outline', icon: 'case-sensitive', label: 'imged_text_outline' },
];

/** The style after `style` on the button. */
export function nextStyle(style: TextStyle): TextStyle {
  const i = TEXT_STYLES.findIndex((s) => s.style === style);
  return TEXT_STYLES[(i + 1) % TEXT_STYLES.length].style;
}

/** How tall a new text stands on the screen, in CSS pixels, and the size its words are typed at. */
export const TEXT_SCREEN_PX = 32;

/** The last choice, for the next picture while the app runs: the drawing tool, and the colour and style of a text. */
export const last: { ink: Ink; color: string; width: number; textColor: string; textStyle: TextStyle } = {
  ink: 'pen',
  color: '#ff3b30',
  width: 6,
  textColor: '#ffffff',
  textStyle: 'plain',
};

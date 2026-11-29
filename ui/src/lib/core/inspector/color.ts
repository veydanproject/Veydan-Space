// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

export async function pickColor(): Promise<string | null> {
  if ('EyeDropper' in window) {
    try {
      // @ts-expect-error EyeDropper is not yet in TS lib
      const dropper = new window.EyeDropper();
      const result = await dropper.open();
      return result.sRGBHex as string;
    } catch {
      return null;
    }
  }
  return null;
}

export function getElementColor(el: Element): string {
  return getComputedStyle(el).backgroundColor;
}

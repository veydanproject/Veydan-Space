// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The name a photo or a video is offered to be saved under. A picture is
// saved without its metadata, so that it is as new as its saving and stands
// last in the gallery of the device; a camera's name says the day of the shot
// all the same (`IMG_20210301_101500.jpg`), and a gallery that finds no date
// in the file reads it there. Such a name gives way to one of the moment of
// the saving; a name with no date in it is the user's and stays.

/** A day written in a name: `20210301`, `2021-03-01`, `2021_03_01`, `2021.03.01`. */
const DAY_IN_NAME = /(?<!\d)(?:19|20)\d{2}[-_.]?(?:0[1-9]|1[0-2])[-_.]?(?:0[1-9]|[12]\d|3[01])(?!\d{3})/;

const two = (n: number) => String(n).padStart(2, '0');

/**
 * `name` as it is offered at a saving: a photo or a video whose name tells a
 * day is named by `now` instead (`IMG_20261224_101500.jpg`, `VID_…` for a
 * video), its extension kept; any other name stays as it is.
 */
export function saveName(name: string, kind: string, now: Date = new Date()): string {
  if ((kind !== 'image' && kind !== 'video') || !DAY_IN_NAME.test(name)) return name;
  const dot = name.lastIndexOf('.');
  const ext = dot > 0 ? name.slice(dot) : '';
  const stamp = `${now.getFullYear()}${two(now.getMonth() + 1)}${two(now.getDate())}_${two(now.getHours())}${two(now.getMinutes())}${two(now.getSeconds())}`;
  return `${kind === 'video' ? 'VID' : 'IMG'}_${stamp}${ext}`;
}

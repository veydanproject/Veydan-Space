// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The level a composer's picked photos go at, for one sending (the owner,
// 2026-12-19): SD at every new sending; the gallery of the sheet hands its
// choice on; the files that go take it and the next sending starts at SD
// again; what did not go waits again with its level.

import { DEFAULT_PHOTO_QUALITY, type PhotoQuality } from './photoQuality';

export class QualityChoice {
  value = $state<PhotoQuality>(DEFAULT_PHOTO_QUALITY);

  /** What the gallery of the sheet chose for the files it hands over; SD leaves a choice made in the tray. */
  fromSheet(q: PhotoQuality | undefined) {
    if (q && q !== DEFAULT_PHOTO_QUALITY) this.value = q;
  }

  /** The level of the files that go now; the choice goes back to SD. */
  take(): PhotoQuality {
    const q = this.value;
    this.value = DEFAULT_PHOTO_QUALITY;
    return q;
  }

  /** What did not go waits again, with the level it was to go at. */
  restore(q: PhotoQuality) {
    this.value = q;
  }

  /** Nothing waits any more, or another chat is open: SD. */
  reset() {
    this.value = DEFAULT_PHOTO_QUALITY;
  }
}

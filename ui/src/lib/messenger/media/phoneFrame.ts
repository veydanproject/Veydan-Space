// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The preview of a video that came with none, on Android: a frame the phone's
// own decoders draw of the file (`messenger_media_frame`). The WebView of
// Android draws no frame of a video by itself before it plays (`preload`
// metadata), and none at all of a codec its engine does not take; the
// sender's poster (poster.ts) is missing when its webview could not draw
// one either (a user, 2026-12-18). Asked once per message while the app runs.

import { isTauriHost, messengerApi } from '../api';
import { PHONE_OS } from '../phone';

const asked = new Map<string, Promise<string | null>>();

/** Whether this host asks the phone for frames. */
export const phoneFrames = isTauriHost && PHONE_OS === 'android';

/** The frame of the video of `messageId` on this device, as a `data:` url; `null` when none can be drawn. */
export function phoneFrame(messageId: string): Promise<string | null> {
  if (!phoneFrames) return Promise.resolve(null);
  let p = asked.get(messageId);
  if (!p) {
    p = messengerApi.media.frame(messageId).catch(() => null);
    asked.set(messageId, p);
    // Nothing drawn: asked again once the bubble is made anew (the file may be whole by then).
    void p.then((url) => { if (!url) asked.delete(messageId); });
  }
  return p;
}

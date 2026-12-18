// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A video the webview plays without its picture. A codec or a profile the
// engine does not take (an HEVC of a phone's camera on an Android whose
// WebView has no decoder for it): Chromium plays the sound alone, the time
// goes on and the grey mark of the WebView stays where the picture should be
// (a user, 2026-12-18). The viewer says so and offers to save the file, which
// the gallery of the phone plays.

/** How far the video plays with no frame drawn before it counts as one without a picture. */
export const NO_FRAME_AFTER_S = 1;

/** What of a `<video>` the watch reads; a part of HTMLVideoElement, so a test hands a plain object. */
export interface Watched {
  readonly videoWidth: number;
  readonly videoHeight: number;
  readonly currentTime: number;
  /** WebKit and Chromium: the frames decoded so far. */
  readonly webkitDecodedFrameCount?: number;
  requestVideoFrameCallback?: (cb: () => void) => number;
  cancelVideoFrameCallback?: (handle: number) => void;
  addEventListener(type: 'loadedmetadata' | 'timeupdate', fn: () => void): void;
  removeEventListener(type: 'loadedmetadata' | 'timeupdate', fn: () => void): void;
}

/**
 * Calls `blind` once when `video` turns out to have no picture: its size is
 * none once its metadata is read, or it played a second and drew no frame.
 * Returns the stop.
 */
export function watchPicture(video: Watched, blind: () => void): () => void {
  let told = false;
  let drawn = false;
  let handle: number | null = null;
  const tell = () => {
    if (told) return;
    told = true;
    blind();
  };
  const metadata = () => {
    if (!video.videoWidth || !video.videoHeight) tell();
  };
  const time = () => {
    if (drawn || video.currentTime < NO_FRAME_AFTER_S) return;
    if (video.requestVideoFrameCallback) tell();
    else if (video.webkitDecodedFrameCount === 0) tell();
  };
  if (video.requestVideoFrameCallback) {
    handle = video.requestVideoFrameCallback(() => {
      drawn = true;
      handle = null;
    });
  }
  video.addEventListener('loadedmetadata', metadata);
  video.addEventListener('timeupdate', time);
  return () => {
    video.removeEventListener('loadedmetadata', metadata);
    video.removeEventListener('timeupdate', time);
    if (handle !== null) video.cancelVideoFrameCallback?.(handle);
  };
}

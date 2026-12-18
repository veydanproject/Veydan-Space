// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.media

import org.junit.Assert.assertEquals
import org.junit.Test

/** Where `VideoFrame.kt` takes a frame and the size it makes it. */
class VideoFrameTest {
  /** A tenth of the video, between 0.1 s and 1 s, as poster.ts takes it in the page. */
  @Test
  fun theFrameIsTakenALittleAfterTheStart() {
    assertEquals(100_000L, VideoFrame.timeUs(0))
    assertEquals(100_000L, VideoFrame.timeUs(500))
    assertEquals(500_000L, VideoFrame.timeUs(5_000))
    assertEquals(1_000_000L, VideoFrame.timeUs(46_000))
  }

  /** The longer side at most `side`, the proportions kept, never made larger. */
  @Test
  fun theFrameIsMadeSmallerOnly() {
    assertEquals(Pair(270, 480), VideoFrame.scaled(1080, 1920, 480))
    assertEquals(Pair(480, 270), VideoFrame.scaled(3840, 2160, 480))
    assertEquals(Pair(320, 240), VideoFrame.scaled(320, 240, 480))
    assertEquals(Pair(1, 480), VideoFrame.scaled(1, 10_000, 480))
  }
}

// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.media

import android.graphics.Bitmap
import android.media.MediaMetadataRetriever
import android.os.Build
import java.io.ByteArrayOutputStream
import java.io.File

/** A frame of a video: a JPEG of `side` pixels at most on its longer side, and the size of the video as it is shown. */
class Frame(val jpeg: ByteArray, val width: Int, val height: Int)

/**
 * A frame of a video file by the phone's own decoders (MediaMetadataRetriever),
 * for a video the WebView draws none of: a codec or a profile its engine does
 * not take (an HEVC of a phone's camera), where the gallery of the phone still
 * shows the picture (a user, 2026-12-18: a received video with no preview and
 * only the grey mark of the WebView in the viewer).
 */
object VideoFrame {
  /** Where the frame is taken: a little after the start, past a black first frame (poster.ts, `frameTime`). */
  fun timeUs(durationMs: Long): Long = (durationMs / 10).coerceIn(100, 1000) * 1000

  /** The size a frame of `w`×`h` is made to, `side` at most on its longer side, never larger than it is. */
  fun scaled(w: Int, h: Int, side: Int): Pair<Int, Int> {
    val k = minOf(1.0, side.toDouble() / maxOf(w, h).coerceAtLeast(1))
    return Pair(maxOf(1, Math.round(w * k).toInt()), maxOf(1, Math.round(h * k).toInt()))
  }

  fun of(file: File, side: Int): Frame {
    val r = MediaMetadataRetriever()
    try {
      r.setDataSource(file.absolutePath)
      val duration = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toLongOrNull() ?: 0
      var w = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)?.toIntOrNull() ?: 0
      var h = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)?.toIntOrNull() ?: 0
      if (w <= 0 || h <= 0) throw IllegalStateException("no video track")
      // A phone holds its video turned: the frame comes upright, the size is said as it is shown.
      val turn = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION)?.toIntOrNull() ?: 0
      if (turn == 90 || turn == 270) w = h.also { h = w }
      val at = timeUs(duration)
      val (fw, fh) = scaled(w, h, side)
      val bitmap: Bitmap = (
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
          r.getScaledFrameAtTime(at, MediaMetadataRetriever.OPTION_CLOSEST_SYNC, fw, fh)
        } else {
          r.getFrameAtTime(at, MediaMetadataRetriever.OPTION_CLOSEST_SYNC)
        }
      ) ?: throw IllegalStateException("no frame")
      val out = ByteArrayOutputStream()
      bitmap.compress(Bitmap.CompressFormat.JPEG, 80, out)
      bitmap.recycle()
      return Frame(out.toByteArray(), w, h)
    } finally {
      r.release()
    }
  }
}

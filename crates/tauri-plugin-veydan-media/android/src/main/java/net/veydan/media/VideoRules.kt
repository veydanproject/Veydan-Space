// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.media

import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.ByteBuffer

/**
 * The decisions of a video written anew (VideoTranscode.kt), as plain
 * functions the JVM tests read: what a file is, the size of the picture
 * written, whether frames are dropped, and an MP4 with its index first.
 * The same rules as the app's (`messenger_media::video`).
 */
object VideoRules {
  /** Bits a second the app reads as "not known". */
  const val UNKNOWN = 0L

  // ─── What a file is ──────────────────────────────────────────────────────

  /**
   * The container by the first box of the file: `mov` for QuickTime (the
   * brand `qt  `, or an old file that starts with no `ftyp`), `mp4` for an
   * ISO file of MP4's brands, `other` for anything else (a 3GP, a Matroska,
   * a WebM).
   */
  fun containerOf(head: ByteArray): String {
    if (head.size < 8) return "other"
    val type = String(head, 4, 4, Charsets.ISO_8859_1)
    if (type != "ftyp") {
      return if (type in setOf("moov", "mdat", "wide", "free", "skip", "pnot")) "mov" else "other"
    }
    if (head.size < 12) return "other"
    val brand = String(head, 8, 4, Charsets.ISO_8859_1)
    return when {
      brand == "qt  " -> "mov"
      brand.startsWith("3g") -> "other"
      brand.startsWith("iso") || brand.startsWith("mp4") || brand in setOf("avc1", "M4V ", "M4VH", "M4VP", "MSNV", "dash", "f4v ") -> "mp4"
      else -> "other"
    }
  }

  /** The codec of a video track by its MIME type, in the app's names. */
  fun videoCodecOf(mime: String?): String = when (mime) {
    "video/avc" -> "h264"
    "video/hevc" -> "hevc"
    "video/av01" -> "av1"
    "video/x-vnd.on2.vp9" -> "vp9"
    "video/x-vnd.on2.vp8" -> "vp8"
    else -> "other"
  }

  fun audioCodecOf(mime: String?): String = if (mime == "audio/mp4a-latm") "aac" else "other"

  // The constants of MediaFormat and MediaCodecInfo.CodecProfileLevel, by
  // value: the JVM tests have no Android.
  private const val TRANSFER_ST2084 = 6
  private const val TRANSFER_HLG = 7
  private val TEN_BIT_PROFILES = mapOf(
    // AVCProfileHigh10, High422, High444.
    "video/avc" to setOf(0x10, 0x20, 0x40),
    // HEVCProfileMain10, Main10HDR10, Main10HDR10Plus.
    "video/hevc" to setOf(0x2, 0x1000, 0x2000),
    // VP9Profile2, Profile3, Profile2HDR, Profile3HDR, Profile2HDR10Plus, Profile3HDR10Plus.
    "video/x-vnd.on2.vp9" to setOf(0x4, 0x8, 0x1000, 0x2000, 0x4000, 0x8000),
    // AV1ProfileMain10, Main10HDR10, Main10HDR10Plus.
    "video/av01" to setOf(0x2, 0x1000, 0x2000),
  )

  /**
   * More than 8 bits a colour or a transfer other than SDR's: PQ or HLG, a
   * 10-bit profile, Dolby Vision. `transfer` and `profile` are null when the
   * file does not say.
   */
  fun isHdr(mime: String?, transfer: Int?, profile: Int?): Boolean {
    if (mime == "video/dolby-vision") return true
    if (transfer == TRANSFER_ST2084 || transfer == TRANSFER_HLG) return true
    return profile != null && TEN_BIT_PROFILES[mime]?.contains(profile) == true
  }

  // ─── The bounds of what a file says ──────────────────────────────────────
  // A damaged file says anything: every number read of it passes here, so
  // that neither the sums below nor the JSON of the answer meet a NaN, a
  // negative or an absurd value. What is out of bounds is "not known" (0),
  // a duration is cut to a day.

  /** The longest side read: larger is a damaged file. */
  const val MAX_SIDE = 16_384L
  /** A day: a longer video is a damaged file (or nothing the app sends). */
  const val MAX_DURATION_US = 24L * 3600 * 1_000_000
  /** Frames a second: more is a damaged file. */
  const val MAX_FPS = 1_000.0
  /** Bits a second of a track: more is a damaged file. */
  const val MAX_BPS = 2_000_000_000L

  private fun finite(v: Number?): Double? = v?.toDouble()?.takeIf { !it.isNaN() && !it.isInfinite() }

  /** A side of the picture: 1..MAX_SIDE, else 0. */
  fun side(v: Number?): Int = finite(v)?.takeIf { it >= 1 && it <= MAX_SIDE }?.toInt() ?: 0

  /** A turn of the picture: 0, 90, 180 or 270 (-90 is 270); any other is 0. */
  fun rotation(v: Number?): Int {
    val d = finite(v) ?: return 0
    if (d != Math.floor(d) || Math.abs(d) > 3600) return 0
    val r = ((d.toInt() % 360) + 360) % 360
    return if (r % 90 == 0) r else 0
  }

  /** Frames a second: above 0 and at most MAX_FPS, else 0. */
  fun fps(v: Number?): Float = finite(v)?.takeIf { it > 0 && it <= MAX_FPS }?.toFloat() ?: 0f

  /** A duration in microseconds: at most a day; none or a negative is 0. */
  fun durationUs(v: Number?): Long = finite(v)?.takeIf { it > 0 }?.let { minOf(it, MAX_DURATION_US.toDouble()).toLong() } ?: 0L

  /** Bits a second: above 0 and at most MAX_BPS, else 0. */
  fun bps(v: Number?): Long = finite(v)?.takeIf { it > 0 && it <= MAX_BPS }?.toLong() ?: 0L

  /** Channels of the sound: 1..64, else 0. */
  fun channels(v: Number?): Int = finite(v)?.takeIf { it >= 1 && it <= 64 }?.toInt() ?: 0

  /** Samples a second of the sound: 1..768 000, else 0. */
  fun sampleRate(v: Number?): Int = finite(v)?.takeIf { it >= 1 && it <= 768_000 }?.toInt() ?: 0

  /**
   * Bits a second of the picture: what the file says; else its samples
   * counted; else the whole file less the sound (when that is known); else
   * not known. Never made up; out of bounds is not known.
   */
  fun videoBps(declared: Long?, trackBytes: Long?, fileBytes: Long, durationUs: Long, audioBps: Long?): Long {
    if (declared != null && declared > 0) return bps(declared)
    if (durationUs <= 0) return UNKNOWN
    val seconds = durationUs / 1_000_000.0
    if (trackBytes != null && trackBytes > 0) return bps(trackBytes * 8.0 / seconds)
    if (fileBytes > 0) return bps(fileBytes * 8.0 / seconds - (audioBps ?: 0))
    return UNKNOWN
  }

  // ─── What is written ─────────────────────────────────────────────────────

  private fun even(v: Long): Int = ((maxOf(v, 2) / 2) * 2).coerceAtMost(Int.MAX_VALUE.toLong()).toInt()

  /**
   * The picture written of `w`×`h` (as it is shown): the shorter side at most
   * `shortSide`, never larger than the source, the same shape, both sides
   * even. The same numbers as `messenger_media::video::output_dim`.
   */
  fun outputDim(w: Int, h: Int, shortSide: Int): Pair<Int, Int> {
    val short = minOf(w, h)
    if (short <= 0) return Pair(0, 0)
    if (short <= shortSide) return Pair(even(w.toLong()), even(h.toLong()))
    // To the nearest even number: 3840 × 2160 at 480 lines is 854 wide.
    fun scaled(side: Int) = even(side.toLong() * shortSide / short + 1)
    return Pair(scaled(w), scaled(h))
  }

  /**
   * Every how many frames one is kept to stay at most at `maxFps` with the
   * frames evenly spaced: 60, 120 and 240 become 30 (2, 4, 8), 50 becomes 25,
   * 48 becomes 24, 40 becomes 20 (2); 24, 25, 29.97 and 30 stay whole (1),
   * as a rate a few per cent above the level does. 0 when the file does not
   * say its rate (then the frames nearest to `maxFps` are kept).
   */
  fun frameStep(fps: Float, maxFps: Int): Int {
    if (fps <= 0f || maxFps <= 0) return 0
    return Math.ceil(fps / (maxFps * 1.05)).toInt().coerceAtLeast(1)
  }

  /** The rate written: the source's divided by its `frameStep`; `maxFps` when the source does not say. */
  fun keptFps(fps: Float, maxFps: Int): Float {
    val step = frameStep(fps, maxFps)
    return if (step == 0) maxFps.toFloat() else fps / step
  }

  /**
   * The room kept for the index right after `ftyp`, so that the muxer writes
   * it first: 1.5 KiB a second of video and 32 KiB more, at most 16 MiB (an
   * index of 30 frames and the sound of 48 kHz takes about 0.95 KB a second
   * with Media3's muxer; B-frames add up to 0.25). What is not used stays as
   * a `free` box; an index larger than the room goes to the end and the file
   * is rewritten (`faststart`).
   */
  fun indexRoom(durationMs: Long): Int {
    val seconds = durationMs.coerceIn(0, MAX_DURATION_US / 1000) / 1000
    return (32L * 1024 + seconds * 1536).coerceAtMost(MAX_INDEX_ROOM).toInt()
  }

  /** The room of the index at most (a day of video needs less than this at 30 frames). */
  const val MAX_INDEX_ROOM = 16L * 1024 * 1024

  // ─── The index first ─────────────────────────────────────────────────────

  /** A box of the top level of an MP4: its type, where it starts and its whole size. */
  data class Box(val type: String, val start: Long, val size: Long)

  /** The boxes of the top level of `file`; throws when they do not add up to the file. */
  fun topBoxes(file: File): List<Box> {
    val boxes = ArrayList<Box>()
    RandomAccessFile(file, "r").use { f ->
      val length = f.length()
      var at = 0L
      val head = ByteArray(16)
      while (at < length) {
        if (length - at < 8) throw IOException("a box cut short at $at")
        f.seek(at)
        f.readFully(head, 0, 8)
        var size = ByteBuffer.wrap(head, 0, 4).int.toLong() and 0xFFFFFFFFL
        val type = String(head, 4, 4, Charsets.ISO_8859_1)
        when (size) {
          1L -> {
            f.readFully(head, 8, 8)
            size = ByteBuffer.wrap(head, 8, 8).long
          }
          0L -> size = length - at
        }
        if (size < 8 || at + size > length) throw IOException("a box of $size bytes at $at")
        boxes.add(Box(type, at, size))
        at += size
      }
    }
    return boxes
  }

  /** Whether the index (`moov`) of `file` comes before its data (`mdat`); null when either is missing. */
  fun indexFirst(file: File): Boolean? {
    val boxes = topBoxes(file)
    val moov = boxes.indexOfFirst { it.type == "moov" }
    val mdat = boxes.indexOfFirst { it.type == "mdat" }
    if (moov < 0 || mdat < 0) return null
    return moov < mdat
  }

  private const val COPY_PIECE = 8L * 1024 * 1024

  /** An index larger than this is not moved (no file of a level has one). */
  private const val MAX_INDEX = 64 * 1024 * 1024

  /**
   * `src`, an MP4 whose index comes after its data, written at `dst` with
   * the index first: the `moov` moved before the first `mdat`, and every
   * chunk offset of its tracks (`stco`, `co64`) moved by the size of the
   * index. Throws when an offset no longer fits a `stco`, and as soon as
   * `stop` says so (it is asked between pieces of 8 MiB).
   */
  fun faststart(src: File, dst: File, stop: () -> Boolean = { false }) {
    val boxes = topBoxes(src)
    val moovBox = boxes.firstOrNull { it.type == "moov" } ?: throw IOException("no moov")
    val firstMdat = boxes.indexOfFirst { it.type == "mdat" }
    if (firstMdat < 0) throw IOException("no mdat")
    if (moovBox.size > MAX_INDEX) throw IOException("an index of ${moovBox.size} bytes")
    val moov = ByteArray(moovBox.size.toInt())
    RandomAccessFile(src, "r").use { f ->
      f.seek(moovBox.start)
      f.readFully(moov)
    }
    // Only what was after the place of the index moves: every mdat is.
    if (boxes.indexOf(moovBox) > firstMdat) shiftChunkOffsets(moov, moovBox.size)
    FileInputStream(src).channel.use { input ->
      FileOutputStream(dst).channel.use { out ->
        for ((i, box) in boxes.withIndex()) {
          if (box === moovBox) continue
          if (i == firstMdat) out.write(ByteBuffer.wrap(moov))
          var done = 0L
          while (done < box.size) {
            if (stop()) throw IOException("stopped")
            val n = input.transferTo(box.start + done, minOf(box.size - done, COPY_PIECE), out)
            if (n <= 0) throw IOException("the copy stopped at ${box.start + done}")
            done += n
          }
        }
      }
    }
  }

  private val CONTAINERS = setOf("moov", "trak", "mdia", "minf", "stbl")

  /** Adds `by` to every chunk offset under the `moov` box held in `moov`. */
  internal fun shiftChunkOffsets(moov: ByteArray, by: Long) {
    val b = ByteBuffer.wrap(moov)
    fun walk(from: Int, to: Int) {
      var at = from
      while (at + 8 <= to) {
        var size = b.getInt(at).toLong() and 0xFFFFFFFFL
        val type = String(moov, at + 4, 4, Charsets.ISO_8859_1)
        var header = 8
        if (size == 1L) {
          size = b.getLong(at + 8)
          header = 16
        } else if (size == 0L) {
          size = (to - at).toLong()
        }
        if (size < header || at + size > to) throw IOException("a box of $size bytes in the index")
        val end = (at + size).toInt()
        when (type) {
          in CONTAINERS -> walk(at + header, end)
          "stco" -> {
            val n = b.getInt(at + header + 4)
            for (k in 0 until n) {
              val p = at + header + 8 + 4 * k
              val moved = (b.getInt(p).toLong() and 0xFFFFFFFFL) + by
              if (moved > 0xFFFFFFFFL) throw IOException("a chunk offset past 4 GiB")
              b.putInt(p, moved.toInt())
            }
          }
          "co64" -> {
            val n = b.getInt(at + header + 4)
            for (k in 0 until n) {
              val p = at + header + 8 + 8 * k
              b.putLong(p, b.getLong(p) + by)
            }
          }
        }
        at = end
      }
    }
    walk(0, moov.size)
  }
}

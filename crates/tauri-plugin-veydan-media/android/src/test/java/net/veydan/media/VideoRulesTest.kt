// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.media

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/** The decisions of `VideoRules.kt`: what a file is, what is written, the index first. */
class VideoRulesTest {
  private fun ftyp(brand: String) = ByteBuffer.allocate(12).putInt(24).put("ftyp".toByteArray()).put(brand.toByteArray()).array()

  @Test
  fun theContainerIsReadOfTheFirstBox() {
    assertEquals("mov", VideoRules.containerOf(ftyp("qt  ")))
    for (brand in listOf("isom", "mp42", "mp41", "avc1", "M4V ", "iso6")) assertEquals(brand, "mp4", VideoRules.containerOf(ftyp(brand)))
    assertEquals("other", VideoRules.containerOf(ftyp("3gp4")))
    assertEquals("other", VideoRules.containerOf(ftyp("heic")))
    // An old QuickTime file starts with no ftyp.
    assertEquals("mov", VideoRules.containerOf(ByteBuffer.allocate(12).putInt(8).put("wide".toByteArray()).array()))
    // A Matroska, a file cut short.
    assertEquals("other", VideoRules.containerOf(byteArrayOf(0x1A, 0x45, 0xDF.toByte(), 0xA3.toByte(), 0, 0, 0, 0)))
    assertEquals("other", VideoRules.containerOf(ByteArray(3)))
  }

  @Test
  fun theCodecsHaveTheAppsNames() {
    assertEquals("h264", VideoRules.videoCodecOf("video/avc"))
    assertEquals("hevc", VideoRules.videoCodecOf("video/hevc"))
    assertEquals("av1", VideoRules.videoCodecOf("video/av01"))
    assertEquals("vp9", VideoRules.videoCodecOf("video/x-vnd.on2.vp9"))
    assertEquals("vp8", VideoRules.videoCodecOf("video/x-vnd.on2.vp8"))
    assertEquals("other", VideoRules.videoCodecOf("video/dolby-vision"))
    assertEquals("other", VideoRules.videoCodecOf(null))
    assertEquals("aac", VideoRules.audioCodecOf("audio/mp4a-latm"))
    assertEquals("other", VideoRules.audioCodecOf("audio/opus"))
  }

  @Test
  fun hdrIsATransferOrTenBitsOrDolbyVision() {
    assertTrue(VideoRules.isHdr("video/hevc", 6, null))
    assertTrue(VideoRules.isHdr("video/hevc", 7, 1))
    assertTrue(VideoRules.isHdr("video/hevc", null, 2))
    assertTrue(VideoRules.isHdr("video/hevc", 3, 0x1000))
    assertTrue(VideoRules.isHdr("video/dolby-vision", null, null))
    assertTrue(VideoRules.isHdr("video/x-vnd.on2.vp9", null, 0x4))
    assertTrue(VideoRules.isHdr("video/av01", null, 0x2))
    assertTrue(VideoRules.isHdr("video/avc", null, 0x10))
    // SDR: BT.709 or not said, 8-bit profiles.
    assertFalse(VideoRules.isHdr("video/hevc", 3, 1))
    assertFalse(VideoRules.isHdr("video/avc", null, 8))
    assertFalse(VideoRules.isHdr("video/avc", null, null))
    // AV1 Main is 0x1, VP9 Profile0 is 0x1: not ten bits.
    assertFalse(VideoRules.isHdr("video/av01", null, 0x1))
    assertFalse(VideoRules.isHdr("video/x-vnd.on2.vp9", null, 0x1))
  }

  @Test
  fun theBitrateIsReadNeverMadeUp() {
    assertEquals(5_000_000L, VideoRules.videoBps(5_000_000, 1, 1, 1, null))
    // Counted: 10 MB in 8 s.
    assertEquals(10_000_000L, VideoRules.videoBps(null, 10_000_000, 99_000_000, 8_000_000, null))
    // The whole file less the sound.
    assertEquals(9_872_000L, VideoRules.videoBps(0, null, 10_000_000, 8_000_000, 128_000))
    assertEquals(10_000_000L, VideoRules.videoBps(null, null, 10_000_000, 8_000_000, null))
    // No duration: not known.
    assertEquals(0L, VideoRules.videoBps(null, 10_000_000, 10_000_000, 0, null))
    assertEquals(0L, VideoRules.videoBps(null, null, 0, 8_000_000, null))
  }

  /** What a damaged file says passes its bounds: no NaN, no negative, nothing absurd reaches the sums or the JSON. */
  @Test
  fun hostileNumbersOfAFileAreBounded() {
    for (v in listOf<Number?>(null, Float.NaN, Double.NaN, Double.POSITIVE_INFINITY, -1, 0, 1e12, Long.MAX_VALUE, Long.MIN_VALUE, Int.MIN_VALUE)) {
      assertEquals("$v", 0, VideoRules.side(v))
      assertEquals("$v", 0f, VideoRules.fps(v))
      assertEquals("$v", 0L, VideoRules.bps(v))
      assertEquals("$v", 0, VideoRules.channels(v))
      assertEquals("$v", 0, VideoRules.sampleRate(v))
    }
    assertEquals(1920, VideoRules.side(1920))
    assertEquals(59.94f, VideoRules.fps(59.94f))
    assertEquals(0f, VideoRules.fps(1e6))
    assertEquals(128_000L, VideoRules.bps(128_000))
    assertEquals(2, VideoRules.channels(2))
    assertEquals(48_000, VideoRules.sampleRate(48_000))
    // A duration: none or negative is 0, absurd is a day.
    assertEquals(0L, VideoRules.durationUs(-1))
    assertEquals(0L, VideoRules.durationUs(Double.NaN))
    assertEquals(VideoRules.MAX_DURATION_US, VideoRules.durationUs(Long.MAX_VALUE))
    assertEquals(0L, VideoRules.durationUs(Double.POSITIVE_INFINITY))
    assertEquals(5_000_000L, VideoRules.durationUs(5_000_000))
    // A turn: a quarter, or nothing.
    for ((v, r) in listOf<Pair<Number?, Int>>(0 to 0, 90 to 90, 180 to 180, 270 to 270, -90 to 270, 450 to 90, 45 to 0, 90.5 to 0, Int.MIN_VALUE to 0, Float.NaN to 0, null to 0)) {
      assertEquals("$v", r, VideoRules.rotation(v))
    }
    // The bitrate's sums neither overflow nor go below zero.
    assertEquals(0L, VideoRules.videoBps(null, Long.MAX_VALUE, Long.MAX_VALUE, 1, null))
    assertEquals(0L, VideoRules.videoBps(null, null, 1_000, 8_000_000, 5_000_000))
    assertEquals(0L, VideoRules.videoBps(Long.MAX_VALUE, null, 0, 1, null))
  }

  /** The same numbers as `messenger_media::video::output_dim`. */
  @Test
  fun thePictureKeepsItsShapeAndIsNeverMadeLarger() {
    assertEquals(Pair(854, 480), VideoRules.outputDim(3840, 2160, 480))
    assertEquals(Pair(1280, 720), VideoRules.outputDim(1920, 1080, 720))
    assertEquals(Pair(480, 854), VideoRules.outputDim(1080, 1920, 480))
    assertEquals(Pair(640, 360), VideoRules.outputDim(641, 361, 480))
    assertEquals(Pair(480, 480), VideoRules.outputDim(1080, 1080, 480))
    assertEquals(Pair(0, 0), VideoRules.outputDim(0, 0, 480))
    // A screen of a phone, 1080 × 2424, at 720 lines.
    assertEquals(Pair(720, 1616), VideoRules.outputDim(1080, 2424, 720))
  }

  /** Every n-th frame, evenly spaced: the same steps as the iOS side's. */
  @Test
  fun framesAreDroppedEvenlyAboveTheLevelOnly() {
    for ((fps, step) in listOf(60f to 2, 59.94f to 2, 120f to 4, 240f to 8, 50f to 2, 48f to 2, 40f to 2, 44f to 2)) {
      assertEquals("$fps", step, VideoRules.frameStep(fps, 30))
    }
    assertEquals(30f, VideoRules.keptFps(60f, 30))
    assertEquals(25f, VideoRules.keptFps(50f, 30))
    assertEquals(24f, VideoRules.keptFps(48f, 30))
    assertEquals(20f, VideoRules.keptFps(40f, 30))
    assertEquals(30f, VideoRules.keptFps(240f, 30))
    // Whole: at or a few per cent above the level.
    for (fps in listOf(24f, 25f, 29.97f, 30f, 31f)) assertEquals("$fps", 1, VideoRules.frameStep(fps, 30))
    assertEquals(29.97f, VideoRules.keptFps(29.97f, 30))
    // A rate the file does not say: the frames nearest to the level.
    assertEquals(0, VideoRules.frameStep(0f, 30))
    assertEquals(30f, VideoRules.keptFps(0f, 30))
  }

  @Test
  fun theRoomOfTheIndexGrowsWithTheVideo() {
    assertEquals(32 * 1024, VideoRules.indexRoom(0))
    assertEquals(32 * 1024 + 60 * 1536, VideoRules.indexRoom(60_000))
    // The index of a minute on the emulator was 56 767 bytes.
    assertTrue(VideoRules.indexRoom(60_000) > 56_767)
    // A damaged file's duration: neither a negative room nor an overflow.
    assertEquals(32 * 1024, VideoRules.indexRoom(-5))
    assertEquals(16 * 1024 * 1024, VideoRules.indexRoom(Long.MAX_VALUE))
    assertEquals(16 * 1024 * 1024, VideoRules.indexRoom(Long.MAX_VALUE / 1000))
    assertEquals(16 * 1024 * 1024, VideoRules.indexRoom(10L * 3600 * 1000))
  }

  // ─── The index first ─────────────────────────────────────────────────────

  private fun box(type: String, body: ByteArray): ByteArray =
    ByteBuffer.allocate(8 + body.size).putInt(8 + body.size).put(type.toByteArray()).put(body).array()

  private fun fullBox(type: String, body: ByteArray) = box(type, ByteArray(4) + body)

  private fun stco(offsets: List<Long>): ByteArray {
    val b = ByteBuffer.allocate(4 + 4 * offsets.size).putInt(offsets.size)
    offsets.forEach { b.putInt(it.toInt()) }
    return fullBox("stco", b.array())
  }

  private fun co64(offsets: List<Long>): ByteArray {
    val b = ByteBuffer.allocate(4 + 8 * offsets.size).putInt(offsets.size)
    offsets.forEach { b.putLong(it) }
    return fullBox("co64", b.array())
  }

  private fun trak(table: ByteArray) =
    box("trak", box("tkhd", ByteArray(12)) + box("mdia", box("minf", box("stbl", box("stsz", ByteArray(12)) + table))))

  /** ftyp | free | mdat (two tracks' chunks) | moov at the end, as a muxer that ran out of room writes it. */
  private fun movieWithIndexLast(): Pair<ByteArray, List<ByteArray>> {
    val head = box("ftyp", "isom".toByteArray() + ByteArray(4)) + box("free", ByteArray(16))
    val chunks = listOf("video-one".toByteArray(), "audio-one".toByteArray(), "video-two!".toByteArray())
    val mdatStart = head.size + 8
    val offsets = ArrayList<Long>()
    var at = mdatStart.toLong()
    for (c in chunks) {
      offsets.add(at)
      at += c.size
    }
    val mdat = box("mdat", chunks.reduce { a, b -> a + b })
    val moov = box("moov", box("mvhd", ByteArray(20)) + trak(stco(listOf(offsets[0], offsets[2]))) + trak(co64(listOf(offsets[1]))) + box("udta", ByteArray(4)))
    return Pair(head + mdat + moov, chunks)
  }

  private fun offsetsOf(file: File): List<Long> {
    val bytes = file.readBytes()
    val out = ArrayList<Long>()
    var i = 0
    while (i + 4 <= bytes.size) {
      val type = String(bytes, i, 4, Charsets.ISO_8859_1)
      val b = ByteBuffer.wrap(bytes)
      if (type == "stco") {
        val n = b.getInt(i + 8)
        for (k in 0 until n) out.add(b.getInt(i + 12 + 4 * k).toLong() and 0xFFFFFFFFL)
      } else if (type == "co64") {
        val n = b.getInt(i + 8)
        for (k in 0 until n) out.add(b.getLong(i + 12 + 8 * k))
      }
      i++
    }
    return out.sorted()
  }

  @Test
  fun theIndexIsMovedFirstAndTheChunksStillFound() {
    val dir = java.nio.file.Files.createTempDirectory("video-rules").toFile()
    try {
      val (movie, chunks) = movieWithIndexLast()
      val src = File(dir, "src.mp4").apply { writeBytes(movie) }
      val dst = File(dir, "dst.mp4")
      assertEquals(false, VideoRules.indexFirst(src))
      VideoRules.faststart(src, dst)
      assertEquals(true, VideoRules.indexFirst(dst))
      assertEquals(src.length(), dst.length())
      assertEquals(listOf("ftyp", "free", "moov", "mdat"), VideoRules.topBoxes(dst).map { it.type })
      // Every offset points at its chunk in the new file.
      val bytes = dst.readBytes()
      val moved = offsetsOf(dst)
      assertEquals(3, moved.size)
      for ((k, off) in moved.withIndex()) {
        val c = chunks[k]
        assertArrayEquals(c, bytes.copyOfRange(off.toInt(), off.toInt() + c.size))
      }
      assertTrue(src.readBytes().contentEquals(movie))
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test
  fun aFileWithoutAnIndexOrCutShortIsRefused() {
    val dir = java.nio.file.Files.createTempDirectory("video-rules").toFile()
    try {
      val noIndex = File(dir, "a.mp4").apply { writeBytes(box("ftyp", ByteArray(8)) + box("mdat", ByteArray(8))) }
      assertNull(VideoRules.indexFirst(noIndex))
      try {
        VideoRules.faststart(noIndex, File(dir, "b.mp4"))
        fail("no moov")
      } catch (e: IOException) {
      }
      val (movie, _) = movieWithIndexLast()
      val cut = File(dir, "c.mp4").apply { writeBytes(movie.copyOf(movie.size - 5)) }
      try {
        VideoRules.topBoxes(cut)
        fail("cut short")
      } catch (e: IOException) {
      }
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test
  fun theRewriteStopsWhenAsked() {
    val dir = java.nio.file.Files.createTempDirectory("video-rules").toFile()
    try {
      val (movie, _) = movieWithIndexLast()
      val src = File(dir, "src.mp4").apply { writeBytes(movie) }
      try {
        VideoRules.faststart(src, File(dir, "dst.mp4")) { true }
        fail("stopped")
      } catch (e: IOException) {
        assertEquals("stopped", e.message)
      }
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test
  fun anOffsetPastFourGibibytesIsRefused() {
    val moov = box("moov", trak(stco(listOf(0xFFFFFF00L))))
    try {
      VideoRules.shiftChunkOffsets(moov, 0x200)
      fail("past 4 GiB")
    } catch (e: IOException) {
    }
    // A co64 takes it.
    val wide = box("moov", trak(co64(listOf(0xFFFFFF00L))))
    VideoRules.shiftChunkOffsets(wide, 0x200)
    val out = ByteArrayOutputStream().apply { write(wide) }.toByteArray()
    assertEquals(0x1_0000_0100L, ByteBuffer.wrap(out).getLong(out.size - 8))
  }
}

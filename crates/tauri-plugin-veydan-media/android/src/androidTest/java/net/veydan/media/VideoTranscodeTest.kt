// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.media

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaMuxer
import android.os.SystemClock
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

/**
 * The transcode on a device or an emulator, with the phone's own codecs and
 * real files: every video in `files/in/` of this test's app (put there by
 * hand: `adb push`; the argument `only` picks those whose name holds it), and one made here (H.264, mono sound, turned 270°), at
 * SD and at HD; the outputs stay in `files/out/` to be pulled and read on a
 * computer, one line each in `files/report.tsv`. Also a cancel half-way and
 * a cancel that comes before its start.
 */
@RunWith(AndroidJUnit4::class)
class VideoTranscodeTest {
  private val context = InstrumentationRegistry.getInstrumentation().targetContext
  private val root = context.getExternalFilesDir(null)!!
  private val inDir = File(root, "in").apply { mkdirs() }
  private val outDir = File(root, "out").apply { mkdirs() }
  // The app's own folder: `in/`, made by adb, is not the app's to write.
  private val madeDir = File(root, "made").apply { mkdirs() }
  private val report = File(root, "report.tsv")

  private val sd = VideoTarget(480, 30, 1_000_000, 96_000)
  private val hd = VideoTarget(720, 30, 2_500_000, 128_000)

  private class Run(val end: TranscodeEnd, val ms: Long, val ticks: List<Int>)

  private fun run(t: VideoTranscoder, id: String, src: File, dst: File, target: VideoTarget, cancelAt: Int = -1): Run {
    val ticks = java.util.Collections.synchronizedList(ArrayList<Int>())
    val done = CountDownLatch(1)
    var end: TranscodeEnd? = null
    val started = SystemClock.elapsedRealtime()
    t.start(id, src, dst, target, { p ->
      ticks.add(p)
      if (cancelAt in 0..p && p < 1000) t.cancel(id)
    }) { e ->
      end = e
      done.countDown()
    }
    assertTrue("$id did not end in 20 minutes", done.await(20, TimeUnit.MINUTES))
    return Run(end!!, SystemClock.elapsedRealtime() - started, ArrayList(ticks))
  }

  private fun describe(i: VideoInfo, size: Long): String =
    "${i.container}/${i.video} ${i.width}x${i.height} r${i.rotation} ${"%.2f".format(i.fps)}fps " +
      "${i.videoBps / 1000}kbps hdr=${i.hdr} audio=${i.audio?.let { "${it.codec}/${it.channels}ch/${it.sampleRate}/${it.bps / 1000}k" } ?: "none"} " +
      "${i.durationMs}ms ${size}B"

  @Test
  fun everyVideoIsWrittenAsTheLevelAsks() {
    val made = File(madeDir, "synth_h264_720p_mono_rot270.mp4")
    if (!made.exists()) synthesize(made, 1280, 720, 30, 5, 8_000_000, 270, channels = 1, sampleRate = 44_100)
    val only = InstrumentationRegistry.getArguments().getString("only")
    val sources = (inDir.listFiles()!!.toList() + made).filter { it.isFile && (only == null || it.name.contains(only)) }.sortedBy { it.name }
    assertTrue(sources.isNotEmpty())
    // `-e decoders software`: the emulator's decoders of the host drop B-frames (VideoTranscoder.softwareLoader).
    val software = InstrumentationRegistry.getArguments().getString("decoders") == "software"
    val t = VideoTranscoder(context, software)
    report.writeText("name\tlevel\tsource\toutput\tindexFirst\tms\tticks\tend\n")
    var failures = 0
    for (src in sources) {
      val before = src.readBytes().contentHashCode()
      val info = VideoProbe.of(src)
      for ((level, target) in listOf("sd" to sd, "hd" to hd)) {
        val dst = File(outDir, "${src.nameWithoutExtension}.$level.mp4").apply { delete() }
        val r = run(t, "${src.name}-$level", src, dst, target)
        val line = StringBuilder("${src.name}\t$level\t${describe(info, src.length())}\t")
        when (val e = r.end) {
          is TranscodeEnd.Done -> {
            val out = VideoProbe.of(dst)
            line.append("${describe(out, dst.length())}\t${VideoRules.indexFirst(dst)}\t${r.ms}\t${r.ticks.size}:${r.ticks.firstOrNull()}..${r.ticks.lastOrNull()}\tdone ${e.width}x${e.height} ${e.durationMs}ms")
            val (w, h) = info.upright()
            assertEquals(src.name, VideoRules.outputDim(w, h, target.shortSide), Pair(e.width, e.height))
            assertEquals(src.name, Pair(e.width, e.height), out.upright())
            assertEquals("h264", out.video)
            assertFalse(out.hdr)
            assertEquals(true, VideoRules.indexFirst(dst))
            assertEquals(info.audio != null, out.audio != null)
            if (info.audio != null) {
              assertEquals("aac", out.audio!!.codec)
              assertEquals(src.name, info.audio!!.channels, out.audio!!.channels)
            }
            assertTrue(src.name, out.fps <= target.maxFps + 1)
            // Evenly spaced: every n-th frame of the source.
            if (info.fps > 0) assertEquals(src.name, VideoRules.keptFps(info.fps, target.maxFps), out.fps, 1f)
            // Nothing of the source's place, time or maker survives (Mp4Muxer writes none of its own but the time of the writing).
            assertFalse(src.name, String(dst.readBytes().copyOf(minOf(dst.length(), 4L * 1024 * 1024).toInt()), Charsets.ISO_8859_1).let { "\u00a9xyz" in it || "com.apple.quicktime" in it || "\u00a9mak" in it || "\u00a9mod" in it })
            assertEquals(1000, r.ticks.last())
            assertEquals(1000, t.progress("${src.name}-$level"))
          }
          is TranscodeEnd.Failed -> {
            failures++
            line.append("-\t-\t${r.ms}\t${r.ticks.size}\tfailed: ${e.reason}")
            assertFalse(dst.exists())
          }
          TranscodeEnd.Cancelled -> line.append("-\t-\t${r.ms}\t-\tcancelled?!")
        }
        Log.i("VeydanVideoTest", line.toString())
        report.appendText("$line\n")
      }
      assertEquals("the source is never changed", before, src.readBytes().contentHashCode())
    }
    Log.i("VeydanVideoTest", "failures: $failures")
  }

  @Test
  fun aCancelLeavesNothing() {
    val src = inDir.listFiles()!!.filter { it.isFile }.maxByOrNull { it.length() }
    assertNotNull(src)
    val t = VideoTranscoder(context)
    val dst = File(outDir, "cancelled.mp4").apply { delete() }
    val r = run(t, "cancel-1", src!!, dst, sd, cancelAt = 1)
    Log.i("VeydanVideoTest", "cancel of ${src.name} after ${r.ms} ms, ticks ${r.ticks}: ${r.end}")
    assertTrue(r.end === TranscodeEnd.Cancelled)
    assertFalse(dst.exists())
    assertFalse(File(dst.path + ".faststart").exists())
    // A cancel that comes before its start.
    t.cancel("cancel-2")
    val r2 = run(t, "cancel-2", src, dst, sd)
    assertTrue(r2.end === TranscodeEnd.Cancelled)
    assertFalse(dst.exists())
    report.appendText("cancel\t-\t${src.name}\t-\t-\t${r.ms}\t${r.ticks}\tcancelled, no file; early cancel: cancelled, no file\n")
  }

  private fun smallSource(): File = inDir.listFiles()!!.filter { it.isFile }.minByOrNull { it.length() }!!

  /** A cancel while the source is read (on the reading thread, not the looper): it ends at once, nothing written. */
  @Test
  fun aCancelDuringTheProbeLeavesNothing() {
    val t = VideoTranscoder(context, true)
    t.afterProbeForTests = { id -> t.cancel(id) }
    val dst = File(outDir, "cancelled-probe.mp4").apply { delete() }
    val r = run(t, "probe-1", smallSource(), dst, sd)
    assertTrue("${r.end}", r.end === TranscodeEnd.Cancelled)
    assertFalse(dst.exists())
    report.appendText("cancel during the probe\t-\t${smallSource().name}\t-\t-\t${r.ms}\t${r.ticks}\tcancelled, no file\n")
  }

  /** An index that did not fit its room goes last; the file is rewritten with it first, on the device. */
  @Test
  fun theIndexIsMovedFirstWhenItDidNotFit() {
    val t = VideoTranscoder(context, true)
    t.indexRoomForTests = 1
    val src = smallSource()
    val dst = File(outDir, "rewritten.mp4").apply { delete() }
    val r = run(t, "rewrite-1", src, dst, sd)
    assertTrue("${r.end}", r.end is TranscodeEnd.Done)
    assertEquals(true, VideoRules.indexFirst(dst))
    assertFalse(File(dst.path + ".faststart").exists())
    val out = VideoProbe.of(dst)
    assertEquals("h264", out.video)
    report.appendText("rewrite\t-\t${src.name}\t${VideoRules.topBoxes(dst).joinToString(" ") { it.type }}\ttrue\t${r.ms}\t-\tdone\n")
  }

  /** A cancel during that rewrite: it stops it, and nothing is left, neither the file nor its copy. */
  @Test
  fun aCancelDuringTheRewriteLeavesNothing() {
    val t = VideoTranscoder(context, true)
    t.indexRoomForTests = 1
    var rewrote = false
    t.beforeRewriteForTests = { id ->
      rewrote = true
      t.cancel(id)
    }
    val dst = File(outDir, "cancelled-rewrite.mp4").apply { delete() }
    val r = run(t, "rewrite-2", smallSource(), dst, sd)
    assertTrue(rewrote)
    assertTrue("${r.end}", r.end === TranscodeEnd.Cancelled)
    assertFalse(dst.exists())
    assertFalse(File(dst.path + ".faststart").exists())
    report.appendText("cancel during the rewrite\t-\t-\t-\t-\t${r.ms}\t-\tcancelled, no file, no copy\n")
  }

  // ─── A video made here ───────────────────────────────────────────────────

  private class Sample(val data: ByteArray, val ptsUs: Long, val flags: Int)

  /** Encodes until the input is spent; `fill` gives the input of each buffer and its time, or null at the end. */
  private fun encode(codec: MediaCodec, fill: (index: Int) -> Long?): Pair<MediaFormat, List<Sample>> {
    val samples = ArrayList<Sample>()
    var format: MediaFormat? = null
    val info = MediaCodec.BufferInfo()
    var inputDone = false
    while (true) {
      if (!inputDone) {
        val i = codec.dequeueInputBuffer(10_000)
        if (i >= 0) {
          val pts = fill(i)
          if (pts == null) {
            codec.queueInputBuffer(i, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
            inputDone = true
          }
        }
      }
      val o = codec.dequeueOutputBuffer(info, 10_000)
      when {
        o == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> format = codec.outputFormat
        o >= 0 -> {
          if (info.size > 0 && info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) {
            val b = codec.getOutputBuffer(o)!!
            b.position(info.offset)
            val bytes = ByteArray(info.size)
            b.get(bytes)
            samples.add(Sample(bytes, info.presentationTimeUs, info.flags))
          }
          codec.releaseOutputBuffer(o, false)
          if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
        }
      }
    }
    codec.stop()
    codec.release()
    return Pair(format!!, samples)
  }

  /** A moving picture of `w`×`h` (H.264) and a tone of `channels` (AAC), turned by `rotation`, written by MediaMuxer. */
  private fun synthesize(out: File, w: Int, h: Int, fps: Int, seconds: Int, bps: Int, rotation: Int, channels: Int, sampleRate: Int) {
    val frames = fps * seconds
    val video = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
    video.configure(
      MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
        setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible)
        setInteger(MediaFormat.KEY_BIT_RATE, bps)
        setInteger(MediaFormat.KEY_FRAME_RATE, fps)
        setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
      },
      null, null, MediaCodec.CONFIGURE_FLAG_ENCODE,
    )
    video.start()
    val row = ByteArray(w * 3) { (it * 7 % 256).toByte() }
    var frame = 0
    val (videoFormat, videoSamples) = encode(video) { i ->
      if (frame >= frames) return@encode null
      val image = video.getInputImage(i)!!
      val y = image.planes[0]
      for (r in 0 until h) {
        val shift = (frame * 13 + r) % w
        y.buffer.position(r * y.rowStride)
        y.buffer.put(row, shift, w)
      }
      for (p in 1..2) {
        val plane = image.planes[p]
        val v = ((frame * 3 + p * 80) % 256).toByte()
        for (r in 0 until h / 2) for (c in 0 until w / 2) plane.buffer.put(r * plane.rowStride + c * plane.pixelStride, v)
      }
      val pts = frame * 1_000_000L / fps
      video.queueInputBuffer(i, 0, w * h * 3 / 2, pts, 0)
      frame++
      pts
    }

    val audio = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
    audio.configure(
      MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, sampleRate, channels).apply {
        setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
        setInteger(MediaFormat.KEY_BIT_RATE, 128_000)
      },
      null, null, MediaCodec.CONFIGURE_FLAG_ENCODE,
    )
    audio.start()
    val total = sampleRate.toLong() * seconds
    var written = 0L
    val (audioFormat, audioSamples) = encode(audio) { i ->
      if (written >= total) return@encode null
      val b = audio.getInputBuffer(i)!!.order(java.nio.ByteOrder.LITTLE_ENDIAN)
      b.clear()
      val n = minOf(1024L, total - written).toInt()
      for (k in 0 until n) {
        val s = (Math.sin(2 * Math.PI * 440 * (written + k) / sampleRate) * 8000).toInt().toShort()
        repeat(channels) { b.putShort(s) }
      }
      val pts = written * 1_000_000 / sampleRate
      audio.queueInputBuffer(i, 0, n * 2 * channels, pts, 0)
      written += n
      pts
    }

    val muxer = MediaMuxer(out.absolutePath, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
    muxer.setOrientationHint(rotation)
    val vt = muxer.addTrack(videoFormat)
    val at = muxer.addTrack(audioFormat)
    muxer.start()
    val all = videoSamples.map { vt to it } + audioSamples.map { at to it }
    val info = MediaCodec.BufferInfo()
    for ((track, s) in all.sortedBy { it.second.ptsUs }) {
      info.set(0, s.data.size, s.ptsUs, s.flags)
      muxer.writeSampleData(track, ByteBuffer.wrap(s.data), info)
    }
    muxer.stop()
    muxer.release()
  }
}

// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.media

import android.content.Context
import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import androidx.annotation.OptIn
import androidx.media3.common.Effect
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.Clock
import androidx.media3.common.util.UnstableApi
import androidx.media3.container.Mp4OrientationData
import androidx.media3.effect.FrameDropEffect
import androidx.media3.effect.Presentation
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.transformer.AudioEncoderSettings
import androidx.media3.transformer.Composition
import androidx.media3.transformer.DefaultAssetLoaderFactory
import androidx.media3.transformer.DefaultDecoderFactory
import androidx.media3.transformer.DefaultEncoderFactory
import androidx.media3.transformer.EditedMediaItem
import androidx.media3.transformer.EditedMediaItemSequence
import androidx.media3.transformer.Effects
import androidx.media3.transformer.ExportException
import androidx.media3.transformer.ExportResult
import androidx.media3.transformer.InAppMp4Muxer
import androidx.media3.transformer.ProgressHolder
import androidx.media3.transformer.Transformer
import androidx.media3.transformer.VideoEncoderSettings
import java.io.File
import java.io.FileInputStream
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors

private const val TAG = "VeydanVideo"

/** The sound of a video file, as the app reads it (`messenger_media::video::AudioInfo`). */
class AudioInfo(val codec: String, val bps: Long, val channels: Int, val sampleRate: Int)

/** What a video file is, as the app reads it (`messenger_media::video::VideoInfo`): the answer of `videoProbe`. */
class VideoInfo(
  val container: String,
  val video: String,
  /** As it is coded, before `rotation`. */
  val width: Int,
  val height: Int,
  val rotation: Int,
  /** 0 when the file does not say. */
  val fps: Float,
  /** 0 when not known. */
  val videoBps: Long,
  val hdr: Boolean,
  val audio: AudioInfo?,
  val durationMs: Long,
) {
  /** The picture as it is shown. */
  fun upright(): Pair<Int, Int> = if (rotation % 180 == 90) Pair(height, width) else Pair(width, height)
}

/** What a level asks (`messenger_media::video::Target`). */
class VideoTarget(val shortSide: Int, val maxFps: Int, val videoBps: Int, val audioBps: Int)

/** How a transcode ended. */
sealed class TranscodeEnd {
  /** The picture as it is shown, and how long the new file is. */
  class Done(val width: Int, val height: Int, val durationMs: Long) : TranscodeEnd()
  object Cancelled : TranscodeEnd()
  class Failed(val reason: String) : TranscodeEnd()
}

/** What a video file is, read by MediaExtractor (and MediaMetadataRetriever where the track does not say). */
object VideoProbe {
  /** The samples of a track are counted for this long at most, for a file that says neither its bitrate nor its rate. */
  private const val COUNT_MS = 2_000L

  private fun MediaFormat.num(key: String): Number? {
    if (!containsKey(key)) return null
    return try {
      getInteger(key)
    } catch (e: ClassCastException) {
      try {
        getFloat(key)
      } catch (e: ClassCastException) {
        try {
          getLong(key)
        } catch (e: ClassCastException) {
          null
        }
      }
    }
  }

  private fun head(file: File): ByteArray {
    val head = ByteArray(12)
    FileInputStream(file).use { input ->
      var n = 0
      while (n < head.size) {
        val r = input.read(head, n, head.size - n)
        if (r < 0) break
        n += r
      }
      return if (n == head.size) head else head.copyOf(n)
    }
  }

  fun of(file: File): VideoInfo {
    if (!file.isFile) throw IOException("no such file")
    val container = VideoRules.containerOf(head(file))
    val ex = MediaExtractor()
    try {
      ex.setDataSource(file.absolutePath)
      var videoTrack = -1
      var audioTrack = -1
      for (i in 0 until ex.trackCount) {
        val mime = ex.getTrackFormat(i).getString(MediaFormat.KEY_MIME) ?: continue
        if (videoTrack < 0 && mime.startsWith("video/")) videoTrack = i
        if (audioTrack < 0 && mime.startsWith("audio/")) audioTrack = i
      }
      if (videoTrack < 0) throw IOException("no video track")
      val vf = ex.getTrackFormat(videoTrack)
      val mime = vf.getString(MediaFormat.KEY_MIME)
      // Every number of the file through its bounds (VideoRules): a damaged file says anything.
      val width = VideoRules.side(vf.num(MediaFormat.KEY_WIDTH))
      val height = VideoRules.side(vf.num(MediaFormat.KEY_HEIGHT))
      var rotation: Number? = vf.num(MediaFormat.KEY_ROTATION)
      var durationUs = VideoRules.durationUs(vf.num(MediaFormat.KEY_DURATION))
      if (rotation == null || durationUs <= 0) {
        val r = MediaMetadataRetriever()
        try {
          r.setDataSource(file.absolutePath)
          if (rotation == null) rotation = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION)?.toIntOrNull()
          if (durationUs <= 0) {
            val ms = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toLongOrNull() ?: 0L
            durationUs = VideoRules.durationUs(ms.coerceIn(0, Long.MAX_VALUE / 1000) * 1000)
          }
        } catch (e: RuntimeException) {
          Log.w(TAG, "the retriever read nothing: ${e.message}")
        } finally {
          r.release()
        }
      }
      val transfer = vf.num(MediaFormat.KEY_COLOR_TRANSFER)?.toInt()
      val profile = vf.num(MediaFormat.KEY_PROFILE)?.toInt()
      var fps = VideoRules.fps(vf.num(MediaFormat.KEY_FRAME_RATE))
      val declared = VideoRules.bps(vf.num(MediaFormat.KEY_BIT_RATE))

      val audio = if (audioTrack >= 0) {
        val af = ex.getTrackFormat(audioTrack)
        AudioInfo(
          codec = VideoRules.audioCodecOf(af.getString(MediaFormat.KEY_MIME)),
          bps = VideoRules.bps(af.num(MediaFormat.KEY_BIT_RATE)),
          channels = VideoRules.channels(af.num(MediaFormat.KEY_CHANNEL_COUNT)),
          sampleRate = VideoRules.sampleRate(af.num(MediaFormat.KEY_SAMPLE_RATE)),
        )
      } else {
        null
      }

      // A file that says neither: its video samples counted (sizes from the index, nothing read).
      var trackBytes: Long? = null
      if ((declared <= 0 || fps <= 0f) && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
        val counted = count(ex, videoTrack)
        if (counted != null) {
          trackBytes = counted.first
          if (fps <= 0f && durationUs > 0 && counted.second > 1) fps = VideoRules.fps(counted.second * 1_000_000.0 / durationUs)
        }
      }
      val videoBps = VideoRules.videoBps(declared, trackBytes, file.length(), durationUs, audio?.bps?.takeIf { it > 0 })
      return VideoInfo(
        container = container,
        video = VideoRules.videoCodecOf(mime),
        width = width,
        height = height,
        rotation = VideoRules.rotation(rotation),
        fps = fps,
        videoBps = videoBps,
        hdr = VideoRules.isHdr(mime, transfer, profile),
        audio = audio,
        durationMs = durationUs / 1000,
      )
    } finally {
      ex.release()
    }
  }

  /** The bytes and the number of the samples of `track`; null when it takes longer than `COUNT_MS`. */
  private fun count(ex: MediaExtractor, track: Int): Pair<Long, Int>? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return null
    ex.selectTrack(track)
    val until = SystemClock.elapsedRealtime() + COUNT_MS
    var bytes = 0L
    var n = 0
    while (true) {
      val size = ex.sampleSize
      if (size < 0) break
      if (bytes > Long.MAX_VALUE / 16 - size) return null
      bytes += size
      n++
      if (!ex.advance()) break
      if ((n and 0xFF) == 0 && SystemClock.elapsedRealtime() > until) return null
    }
    ex.unselectTrack(track)
    return if (n > 0) Pair(bytes, n) else null
  }

  fun json(info: VideoInfo): app.tauri.plugin.JSObject {
    val o = app.tauri.plugin.JSObject()
      .put("container", info.container)
      .put("video", info.video)
      .put("width", info.width)
      .put("height", info.height)
      .put("rotation", info.rotation)
      .put("fps", info.fps.toDouble())
      .put("videoBps", info.videoBps)
      .put("hdr", info.hdr)
      .put("durationMs", info.durationMs)
    val a = info.audio
    if (a != null) {
      o.put(
        "audio",
        app.tauri.plugin.JSObject()
          .put("codec", a.codec)
          .put("bps", a.bps)
          .put("channels", a.channels)
          .put("sampleRate", a.sampleRate),
      )
    } else {
      o.put("audio", org.json.JSONObject.NULL)
    }
    return o
  }
}

/**
 * A video written anew with the phone's own codecs (Media3 Transformer over
 * MediaCodec) as the app asks it (`messenger_media::video::VideoTranscoder`):
 * H.264 + AAC in MP4 with the index first, the picture at most the level's
 * on its shorter side and never larger, upright as the source is shown
 * (coded lying with the turn on the track, as a phone's camera writes it),
 * at most `maxFps` frames a second, SDR (HDR tone-mapped, or a failure),
 * nothing of the place and the time of the source. The source is never
 * changed; on a failure or a cancel nothing is left at `dst`.
 *
 * Transformer lives on a thread of its own (its looper): every start, every
 * cancel and every look at the progress is posted there, so nothing here
 * waits on the thread that called. What reads or copies a file (the probe of
 * a start, the check and the rewrite of a finished file) runs on another
 * (`io`), so that the looper only drives Transformer and a cancel is heard at
 * once in every phase. The app writes one video at a time; two under
 * different ids do not disturb each other.
 */
@OptIn(markerClass = [UnstableApi::class])
class VideoTranscoder internal constructor(context: Context, private val softwareDecoders: Boolean) {
  constructor(context: Context) : this(context, softwareDecoders = false)

  private val context = context.applicationContext
  private val thread = HandlerThread("veydan-video").apply { start() }
  private val handler = Handler(thread.looper)
  private val io = Executors.newSingleThreadExecutor { r -> Thread(r, "veydan-video-io") }
  private val jobs = ConcurrentHashMap<String, Job>()
  /** Cancels that came before their transcode (the two come over different threads), by when. */
  private val cancelledEarly = ConcurrentHashMap<String, Long>()
  /** The last progress of the ids that ended, for a look that comes after. */
  private val ended = object : LinkedHashMap<String, Int>() {
    override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, Int>?) = size > 16
  }

  // For the tests on a device only: a room of the index this small makes the
  // muxer write it last (and the rewrite run); the hooks run on `io` with the
  // id, after the probe of a start and before the rewrite.
  @Volatile internal var indexRoomForTests: Int? = null
  @Volatile internal var afterProbeForTests: ((String) -> Unit)? = null
  @Volatile internal var beforeRewriteForTests: ((String) -> Unit)? = null

  /** Where a job is; read and written on the looper only. */
  private enum class Phase { WAITING, PROBING, RUNNING, CHECKING }

  private inner class Job(
    val id: String,
    val src: File,
    val dst: File,
    val target: VideoTarget,
    val onProgress: (Int) -> Unit,
    val done: (TranscodeEnd) -> Unit,
  ) {
    @Volatile var permille = 0
    /** A cancel came: the check and the rewrite of a finished file look at it. */
    @Volatile var stopping = false
    var phase = Phase.WAITING
    /** Whether what is at `dst` is this job's to delete: from the start of the writing on, never a file that was there before. */
    var ownsDst = false
    var transformer: Transformer? = null
    var info: VideoInfo? = null
    var finished = false
    val holder = ProgressHolder()
    val poll = object : Runnable {
      override fun run() {
        val t = transformer ?: return
        if (finished) return
        if (t.getProgress(holder) == Transformer.PROGRESS_STATE_AVAILABLE) {
          // Below the end until the file is whole and its index first.
          val p = (holder.progress * 10).coerceIn(0, 999)
          if (p != permille) {
            permille = p
            onProgress(p)
          }
        }
        handler.postDelayed(this, POLL_MS)
      }
    }
  }

  /** The last progress of `id` in parts of a thousand; 0 when nothing ran under it. */
  fun progress(id: String): Int = jobs[id]?.permille ?: synchronized(ended) { ended[id] } ?: 0

  /** Starts writing `src` anew at `dst`; `done` is told once, on the transcoder's thread. */
  fun start(id: String, src: File, dst: File, target: VideoTarget, onProgress: (Int) -> Unit, done: (TranscodeEnd) -> Unit) {
    val job = Job(id, src, dst, target, onProgress, done)
    if (jobs.putIfAbsent(id, job) != null) {
      done(TranscodeEnd.Failed("busy"))
      return
    }
    handler.post {
      // Cancelled already: by a cancel posted after this start was registered.
      if (job.finished) return@post
      if (cancelledEarly.remove(id) != null) {
        finish(job, TranscodeEnd.Cancelled)
        return@post
      }
      job.phase = Phase.PROBING
      io.execute {
        val probed: Any = try {
          // Never written over: the app gives a path that is not there.
          if (dst.exists()) throw IOException("dst exists")
          val info = VideoProbe.of(src)
          if (info.width <= 0 || info.height <= 0) throw IOException("no picture")
          if (info.durationMs <= 0) throw IOException("no duration")
          afterProbeForTests?.invoke(id)
          info
        } catch (e: Exception) {
          e
        }
        handler.post {
          // A cancel during the probe ended it already, with nothing written.
          if (job.finished) return@post
          try {
            if (probed !is VideoInfo) throw probed as Exception
            job.info = probed
            begin(job, probed, if (probed.hdr) Composition.HDR_MODE_TONE_MAP_HDR_TO_SDR_USING_OPEN_GL else Composition.HDR_MODE_KEEP_HDR)
          } catch (e: Exception) {
            finish(job, TranscodeEnd.Failed(e.message ?: e.javaClass.simpleName))
          }
        }
      }
    }
  }

  /** Stops the transcode of `id` (it ends with `Cancelled`); one not started yet ends so as soon as it starts. */
  fun cancel(id: String) {
    if (!jobs.containsKey(id) && synchronized(ended) { !ended.containsKey(id) }) {
      val now = SystemClock.elapsedRealtime()
      cancelledEarly.entries.removeIf { now - it.value > EARLY_CANCEL_MS }
      cancelledEarly[id] = now
    }
    handler.post {
      val job = jobs[id] ?: return@post
      cancelledEarly.remove(id)
      job.stopping = true
      // The check and the rewrite of a finished file stop and end it themselves, once their file is gone.
      if (job.phase == Phase.CHECKING) return@post
      job.transformer?.cancel()
      finish(job, TranscodeEnd.Cancelled)
    }
  }

  private fun begin(job: Job, info: VideoInfo, hdrMode: Int) {
    val target = job.target
    val effects = ArrayList<Effect>()
    val (w, h) = info.upright()
    val (ow, oh) = VideoRules.outputDim(w, h, target.shortSide)
    // Transformer hands the effects the frames upright.
    if (ow > 0 && (ow != w || oh != h)) effects.add(Presentation.createForWidthAndHeight(ow, oh, Presentation.LAYOUT_SCALE_TO_FIT))
    // Every n-th frame, so that the frames stay evenly spaced (50 → 25, not judder at 30).
    when (val step = VideoRules.frameStep(info.fps, target.maxFps)) {
      0 -> effects.add(FrameDropEffect.createDefaultFrameDropEffect(target.maxFps.toFloat()))
      1 -> {}
      else -> effects.add(FrameDropEffect.createSimpleFrameDropEffect(info.fps, info.fps / step))
    }

    val encoders = DefaultEncoderFactory.Builder(context)
      .setRequestedVideoEncoderSettings(VideoEncoderSettings.Builder().setBitrate(target.videoBps).build())
      .setRequestedAudioEncoderSettings(AudioEncoderSettings.Builder().setBitrate(target.audioBps).build())
      .setEnableFallback(true)
      .build()
    // Nothing of the source but the turn of its picture: no place, no time, no maker's notes.
    val muxer = InAppMp4Muxer.Factory { entries -> entries.removeAll { it !is Mp4OrientationData } }
      .setFreeSpaceAfterFileTypeBoxBytes(indexRoomForTests ?: VideoRules.indexRoom(info.durationMs))
    val item = EditedMediaItem.Builder(MediaItem.fromUri(Uri.fromFile(job.src)))
      .setEffects(Effects(emptyList(), effects))
      .build()
    val composition = Composition.Builder(EditedMediaItemSequence.Builder(item).build())
      .apply { if (info.hdr) setHdrMode(hdrMode) }
      .build()
    val transformer = Transformer.Builder(context)
      .setLooper(thread.looper)
      .apply { if (softwareDecoders) setAssetLoaderFactory(softwareLoader()) }
      .setVideoMimeType(MimeTypes.VIDEO_H264)
      .setAudioMimeType(MimeTypes.AUDIO_AAC)
      .setEncoderFactory(encoders)
      .setMuxerFactory(muxer)
      .addListener(object : Transformer.Listener {
        override fun onCompleted(composition: Composition, exportResult: ExportResult) {
          if (job.finished) return
          job.phase = Phase.CHECKING
          handler.removeCallbacks(job.poll)
          io.execute {
            val end = completed(job)
            // Posted after any cancel the rewrite heard: that cancel is seen here.
            handler.post { finish(job, if (job.stopping) TranscodeEnd.Cancelled else end) }
          }
        }

        override fun onError(composition: Composition, exportResult: ExportResult, exportException: ExportException) {
          if (job.finished) return
          job.dst.delete()
          // The OpenGL tone mapping is not on every phone (Android 10+); the decoder's is on some others.
          if (info.hdr && hdrMode == Composition.HDR_MODE_TONE_MAP_HDR_TO_SDR_USING_OPEN_GL) {
            Log.w(TAG, "tone mapping by OpenGL failed (${exportException.errorCodeName}), the decoder's next")
            try {
              begin(job, info, Composition.HDR_MODE_TONE_MAP_HDR_TO_SDR_USING_MEDIACODEC)
              return
            } catch (e: Exception) {
              Log.w(TAG, "the decoder's tone mapping did not start: ${e.message}")
            }
          }
          finish(job, TranscodeEnd.Failed("${exportException.errorCodeName}: ${exportException.message}"))
        }
      })
      .build()
    job.transformer = transformer
    job.phase = Phase.RUNNING
    job.ownsDst = true
    transformer.start(composition, job.dst.absolutePath)
    handler.removeCallbacks(job.poll)
    handler.postDelayed(job.poll, POLL_MS)
  }

  /**
   * The decoders of the software alone: the tests on an emulator, whose
   * decoders of the host (`c2.goldfish.*`) hand B-frames to a surface out
   * of order and the encoder drops two frames of three.
   */
  private fun softwareLoader() = DefaultAssetLoaderFactory(
    context,
    DefaultDecoderFactory.Builder(context)
      .setMediaCodecSelector { mime, secure, tunneling ->
        MediaCodecSelector.DEFAULT.getDecoderInfos(mime, secure, tunneling).filter { it.softwareOnly }
      }
      .build(),
    Clock.DEFAULT,
    null,
  )

  /**
   * The file is whole: its index first, what it is read back; a file that is
   * not what was asked is a failure. On `io`; a cancel stops the rewrite.
   */
  private fun completed(job: Job): TranscodeEnd {
    return try {
      when (VideoRules.indexFirst(job.dst)) {
        true -> {}
        false -> {
          beforeRewriteForTests?.invoke(job.id)
          val moved = File(job.dst.path + ".faststart")
          try {
            VideoRules.faststart(job.dst, moved) { job.stopping }
            if (job.stopping) throw IOException("stopped")
            if (!moved.renameTo(job.dst)) throw IOException("the file with its index first was not moved in")
          } finally {
            moved.delete()
          }
        }
        null -> throw IOException("the new file has no index")
      }
      val out = VideoProbe.of(job.dst)
      if (out.video != "h264") throw IOException("written as ${out.video}")
      if (job.info?.audio != null && out.audio?.codec != "aac") throw IOException("the sound was not written as AAC")
      val (w, h) = out.upright()
      TranscodeEnd.Done(w, h, out.durationMs)
    } catch (e: Exception) {
      TranscodeEnd.Failed(e.message ?: e.javaClass.simpleName)
    }
  }

  private fun finish(job: Job, end: TranscodeEnd) {
    if (job.finished) return
    job.finished = true
    handler.removeCallbacks(job.poll)
    jobs.remove(job.id, job)
    if (end is TranscodeEnd.Done) {
      job.permille = 1000
      job.onProgress(1000)
    } else if (job.ownsDst) {
      job.dst.delete()
      File(job.dst.path + ".faststart").delete()
    }
    synchronized(ended) { ended[job.id] = job.permille }
    job.done(end)
  }

  private companion object {
    /** How often the progress is read: at most twice a second. */
    const val POLL_MS = 500L
    /** How long a cancel that came first waits for its transcode. */
    const val EARLY_CANCEL_MS = 60_000L
  }
}

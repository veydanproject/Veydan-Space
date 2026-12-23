// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.media

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import android.provider.Settings
import android.util.Log
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import net.veydan.shell.Permissions
import java.util.concurrent.Executors

@InvokeArg
class PageArgs {
  var cursor: String? = null
  var limit: Int = 60
  /** `image`, `video`, or both when absent. */
  var kind: String? = null
  var album: String? = null
}

@InvokeArg
class ThumbArgs {
  var uri: String? = null
  var side: Int = 256
}

@InvokeArg
class ReadableArgs {
  var uris: Array<String>? = null
}

@InvokeArg
class CaptureArgs {
  /** `photo` or `video`. */
  var kind: String? = null
}

@InvokeArg
class CameraArgs {
  /** The user tapped «Разрешить доступ» on the tile: ask, not only read. */
  var ask: Boolean = false
}

@InvokeArg
class PickArgs {
  var multiple: Boolean = true
  /** `image`, `video`, `media`. */
  var kind: String? = null
}

@InvokeArg
class ConvertArgs {
  var src: String? = null
  var dst: String? = null
  var maxPixels: Long = 50_000_000
  var quality: Int = 92
}

@InvokeArg
class FrameArgs {
  /** A video file of the app's (the cache of the messenger). */
  var src: String? = null
  var side: Int = 480
}

@InvokeArg
class VideoProbeArgs {
  /** A video file of the app's. */
  var src: String? = null
}

@InvokeArg
class VideoTranscodeArgs {
  /** The app's name of this transcode, for `videoCancel` and `videoProgress`. */
  var id: String? = null
  var src: String? = null
  /** A file that is not there, in a folder that is. */
  var dst: String? = null
  var shortSide: Int = 480
  var maxFps: Int = 30
  var videoBps: Int = 1_000_000
  var audioBps: Int = 96_000
  /** `{ permille }` at most twice a second; the app may instead ask `videoProgress`. */
  var onProgress: Channel? = null
}

@InvokeArg
class VideoIdArgs {
  var id: String? = null
}

@InvokeArg
class ForgetArgs {
  var uri: String? = null
}

@InvokeArg
class ShareArgs {
  /** `send` (the system's list of apps), `sms`, `mail`. */
  var via: String? = null
  var text: String? = null
  /** The subject of a letter. */
  var subject: String? = null
}

@InvokeArg
class SavePictureArgs {
  /** The PNG, as base64. */
  var data: String? = null
  /** Its file name in the gallery. */
  var name: String? = null
}

@InvokeArg
class SaveMediaArgs {
  /** The file, in one of the app's own folders. */
  var path: String? = null
  /** Its file name in the gallery. */
  var name: String? = null
  /** What it is: `image/…` or `video/…`. */
  var mime: String? = null
}

private const val TAG = "VeydanMedia"
private const val PREFS = "veydan-media"
private const val ASKED = "asked"
private const val CAMERA_ASKED = "camera-asked"

/**
 * The phone's gallery for the sheet of the paperclip (ROO-110 1b): the
 * access to photos and videos, pages of the newest of them and the albums,
 * thumbnails as files, the system camera, the system's Photo Picker and
 * the photos of HEIC written as JPEG. Called from the app's Rust code only;
 * nothing here is open to the page.
 *
 * Nothing is asked of the user before a tap: the access is only read until
 * the page asks for it (`request`), the camera's permission until the tile
 * of the camera is tapped (`camera` with `ask`, `capture`). The system's
 * questions, the camera app and the Photo Picker come from the app's window
 * live now (Permissions.kt of veydan-shell), not Tauri's launcher of the
 * first window (ROO-1223).
 */
@TauriPlugin
class VeydanMediaPlugin(private val activity: Activity) : Plugin(activity) {
  private val permissions = Permissions.of(activity)
  private val gallery = Gallery(activity)
  private val thumbs = Thumbs(activity)
  // MediaStore, the decoder and the disk off the thread that called.
  private val work = Executors.newFixedThreadPool(3)
  private val captureDir = File(activity.cacheDir, "attach-capture")
  // Its own thread, made at the first video written anew.
  private val videos by lazy { VideoTranscoder(activity) }

  override fun load(webView: WebView) {
    // What a run before left: thumbnails and shots never imported.
    thumbs.clear { work.execute(it) }
    work.execute { captureDir.listFiles()?.forEach { it.delete() } }
  }

  private fun background(invoke: Invoke, job: () -> JSObject) {
    work.execute {
      try {
        invoke.resolve(job())
      } catch (e: Exception) {
        Log.w(TAG, "media command failed: ${e.javaClass.simpleName}: ${e.message}")
        invoke.reject(e.message ?: e.javaClass.simpleName)
      }
    }
  }

  // ─── Access ──────────────────────────────────────────────────────────────

  private fun granted(permission: String) =
    ContextCompat.checkSelfPermission(activity, permission) == PackageManager.PERMISSION_GRANTED

  private fun accessNow(): MediaAccess = MediaPermissions.access(Build.VERSION.SDK_INT, ::granted)

  private fun accessAnswer(): JSObject = JSObject().put("access", accessNow().word)

  /** What the grid may show now; asks nothing. Read again whenever the page looks (a change in the settings is seen without a restart). */
  @Command
  fun access(invoke: Invoke) {
    invoke.resolve(accessAnswer())
  }

  /**
   * The user tapped «Разрешить доступ» (or «Выбрать ещё»): the system's
   * question, when it may still be shown; else the app's page of settings,
   * where the access is given by hand. Answers the access after it.
   */
  @Command
  fun request(invoke: Invoke) {
    val prefs = activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    val access = accessNow()
    val asked = MediaPermissions.asked(Build.VERSION.SDK_INT)
    val rationale = asked.any {
      ActivityCompat.shouldShowRequestPermissionRationale(activity, it)
    }
    if (!MediaPermissions.mayAsk(access, prefs.getBoolean(ASKED, false), rationale)) {
      if (access == MediaAccess.DENIED) openSettings()
      invoke.resolve(accessAnswer())
      return
    }
    prefs.edit().putBoolean(ASKED, true).apply()
    permissions.ask(asked) { invoke.resolve(accessAnswer()) }
  }

  private fun openSettings() {
    try {
      activity.startActivity(
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", activity.packageName, null))
      )
    } catch (e: ActivityNotFoundException) {
      Log.w(TAG, "no page of settings: ${e.message}")
    }
  }

  // ─── The grid ────────────────────────────────────────────────────────────

  /** A page of the newest photos and videos after `cursor`: `{ items, cursor }`, no cursor after the last. */
  @Command
  fun recent(invoke: Invoke) {
    val args = invoke.parseArgs(PageArgs::class.java)
    background(invoke) {
      if (accessNow() == MediaAccess.DENIED) return@background JSObject().put("items", JSArray())
      val page = gallery.page(args.cursor, args.limit, args.kind, args.album)
      val items = JSArray()
      for (it in page.items) {
        items.put(
          JSObject()
            .put("id", it.id.toString())
            .put("kind", if (it.video) "video" else "image")
            .put("path", it.uri)
            .put("width", it.width)
            .put("height", it.height)
            .apply { if (it.video) put("durationMs", it.durationMs) }
        )
      }
      JSObject().put("items", items).apply { page.next?.let { put("cursor", it) } }
    }
  }

  @Command
  fun albums(invoke: Invoke) {
    background(invoke) {
      val list = JSArray()
      if (accessNow() != MediaAccess.DENIED) {
        for (a in gallery.albums()) list.put(JSObject().put("id", a.id).put("title", a.title).put("count", a.count))
      }
      JSObject().put("albums", list)
    }
  }

  /**
   * The file of the thumbnail of an item of the grid (`{ path }`); the app
   * hands it to the page. An item out of the access now: `{ gone }`, the
   * files deleted of it, for the app to forget their addresses.
   */
  @Command
  fun thumb(invoke: Invoke) {
    val args = invoke.parseArgs(ThumbArgs::class.java)
    val uri = args.uri
    if (uri == null || !uri.startsWith("content://media/")) {
      invoke.reject("not an item of the gallery")
      return
    }
    background(invoke) {
      try {
        JSObject().put("path", thumbs.of(uri, args.side).absolutePath)
      } catch (e: NoAccess) {
        val gone = JSArray()
        for (f in e.gone) gone.put(f.absolutePath)
        JSObject().put("gone", gone)
      }
    }
  }

  /**
   * Which of the items chosen in the grid the app may still read
   * (`{ readable }`), each asked of MediaStore by its own row, whatever album
   * or page the grid shows: a partial access the user changed lets out only
   * what it no longer holds. The thumbnails kept of the others are deleted
   * (`{ gone }`, for the app to forget their addresses).
   */
  @Command
  fun readable(invoke: Invoke) {
    val uris = invoke.parseArgs(ReadableArgs::class.java).uris?.toList() ?: emptyList()
    background(invoke) {
      val ok = stillReadable(uris) { thumbs.readable(Uri.parse(it)) }
      val kept = ok.toSet()
      val gone = JSArray()
      for (uri in uris) {
        if (uri in kept || !uri.startsWith("content://media/")) continue
        for (f in thumbs.drop(uri)) gone.put(f.absolutePath)
      }
      val readable = JSArray()
      for (uri in ok) readable.put(uri)
      JSObject().put("readable", readable).put("gone", gone)
    }
  }

  // ─── The camera ──────────────────────────────────────────────────────────

  /**
   * The system's camera app takes a photo or a video into
   * `cacheDir/attach-capture/`, handed over through the app's FileProvider.
   * The app declares CAMERA (calls), so the camera app is not even started
   * without it (SecurityException): it is asked for first, on this tap.
   * Answers `{ path }`, the `content://` address of the shot, or no path
   * when it was given up; `camera_denied`, `no_camera_app` refuse.
   */
  private fun cameraGranted() = granted(Manifest.permission.CAMERA)

  private fun cameraAnswer(): JSObject = JSObject().put("granted", cameraGranted())

  /**
   * Whether the app may use the camera (`{ granted }`), read of the system:
   * the WebView never says it, so the tile of the camera asks here. With
   * `ask` (a tap on «Разрешить доступ»), the system's question when it may
   * still be shown, else the app's page of settings (refused for good).
   */
  @Command
  fun camera(invoke: Invoke) {
    val ask = invoke.parseArgs(CameraArgs::class.java).ask
    if (!ask || cameraGranted()) {
      invoke.resolve(cameraAnswer())
      return
    }
    val prefs = activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    val rationale = ActivityCompat.shouldShowRequestPermissionRationale(activity, Manifest.permission.CAMERA)
    if (!MediaPermissions.mayAsk(MediaAccess.DENIED, prefs.getBoolean(CAMERA_ASKED, false), rationale)) {
      openSettings()
      invoke.resolve(cameraAnswer())
      return
    }
    prefs.edit().putBoolean(CAMERA_ASKED, true).apply()
    permissions.ask(arrayOf(Manifest.permission.CAMERA)) { granted -> cameraRead(invoke, granted, rationale) }
  }

  /** Turned down with no question (refused for good before the tile asked): the settings at once. */
  private fun cameraRead(invoke: Invoke, granted: Boolean, rationaleBefore: Boolean) {
    val rationale = ActivityCompat.shouldShowRequestPermissionRationale(activity, Manifest.permission.CAMERA)
    if (MediaPermissions.refusedUnasked(granted, rationaleBefore, rationale)) openSettings()
    invoke.resolve(cameraAnswer())
  }

  @Command
  fun capture(invoke: Invoke) {
    permissions.ask(arrayOf(Manifest.permission.CAMERA)) { granted ->
      if (granted) startCamera(invoke) else invoke.reject("camera_denied")
    }
  }

  private fun startCamera(invoke: Invoke) {
    val video = invoke.parseArgs(CaptureArgs::class.java).kind == "video"
    captureDir.mkdirs()
    val file = File(captureDir, "${System.currentTimeMillis()}.${if (video) "mp4" else "jpg"}")
    val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.fileprovider", file)
    val intent = Intent(if (video) MediaStore.ACTION_VIDEO_CAPTURE else MediaStore.ACTION_IMAGE_CAPTURE)
      .putExtra(MediaStore.EXTRA_OUTPUT, uri)
      .addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION or Intent.FLAG_GRANT_READ_URI_PERMISSION)
    // The grant reaches the camera app through the clip on every version.
    intent.clipData = ClipData.newRawUri("", uri)
    permissions.launch(intent) { result ->
      if (result == null) {
        invoke.reject("no_camera_app")
      } else {
        captured(invoke, file, result)
      }
    }
  }

  private fun captured(invoke: Invoke, file: File, result: ActivityResult) {
    if (result.resultCode == Activity.RESULT_OK && file.isFile && file.length() > 0) {
      val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.fileprovider", file)
      invoke.resolve(JSObject().put("path", uri.toString()))
    } else {
      file.delete()
      // A camera app that kept the video to itself names where it put it (its gallery: not ours to delete).
      val own = result.data?.data?.takeIf { result.resultCode == Activity.RESULT_OK && it.scheme == "content" }
      invoke.resolve(if (own != null) JSObject().put("path", own.toString()) else JSObject())
    }
  }

  /** A shot was imported (copied into the messenger's folder): its file in the cache goes. Only a file of `attach-capture`. */
  @Command
  fun forgetCapture(invoke: Invoke) {
    val uri = invoke.parseArgs(ForgetArgs::class.java).uri?.let(Uri::parse)
    val name = uri?.lastPathSegment
    if (uri != null && uri.authority == "${activity.packageName}.fileprovider" && name != null &&
      uri.pathSegments.dropLast(1).lastOrNull() == captureDir.name && !name.contains('/') && !name.startsWith(".")
    ) {
      File(captureDir, name).delete()
    }
    invoke.resolve()
  }

  // ─── The system's Photo Picker ───────────────────────────────────────────

  /** The system's Photo Picker (no permission needed): `{ paths }`, none when given up. */
  @Command
  fun pickSystem(invoke: Invoke) {
    val args = invoke.parseArgs(PickArgs::class.java)
    val type = when (args.kind) {
      "image" -> ActivityResultContracts.PickVisualMedia.ImageOnly
      "video" -> ActivityResultContracts.PickVisualMedia.VideoOnly
      else -> ActivityResultContracts.PickVisualMedia.ImageAndVideo
    }
    val request = PickVisualMediaRequest.Builder().setMediaType(type).build()
    val intent = if (args.multiple) {
      ActivityResultContracts.PickMultipleVisualMedia().createIntent(activity, request)
    } else {
      ActivityResultContracts.PickVisualMedia().createIntent(activity, request)
    }
    permissions.launch(intent) { result ->
      when {
        result == null -> invoke.reject("no_picker")
        args.multiple -> pickedMany(invoke, result)
        else -> pickedOne(invoke, result)
      }
    }
  }

  private fun answerPaths(invoke: Invoke, uris: List<Uri>) {
    val paths = JSArray()
    for (u in uris) paths.put(u.toString())
    invoke.resolve(JSObject().put("paths", paths))
  }

  private fun pickedMany(invoke: Invoke, result: ActivityResult) {
    answerPaths(invoke, ActivityResultContracts.PickMultipleVisualMedia().parseResult(result.resultCode, result.data))
  }

  private fun pickedOne(invoke: Invoke, result: ActivityResult) {
    answerPaths(invoke, listOfNotNull(ActivityResultContracts.PickVisualMedia().parseResult(result.resultCode, result.data)))
  }

  // ─── HEIC → JPEG ─────────────────────────────────────────────────────────

  /** The photo at `src` as a JPEG at `dst` (Pictures.kt); the app gives paths in its own folder. */
  @Command
  fun convert(invoke: Invoke) {
    val args = invoke.parseArgs(ConvertArgs::class.java)
    val src = args.src
    val dst = args.dst
    if (src == null || dst == null) {
      invoke.reject("no paths")
      return
    }
    background(invoke) {
      Pictures.toJpeg(File(src), File(dst), args.maxPixels, args.quality)
      JSObject()
    }
  }

  /**
   * A frame of a video file by the phone's decoders (VideoFrame.kt):
   * `{ jpeg (base64), width, height }`, the size as the video is shown.
   * Refused when the phone cannot read the file or draw a frame of it.
   */
  @Command
  fun frame(invoke: Invoke) {
    val args = invoke.parseArgs(FrameArgs::class.java)
    val src = args.src
    if (src == null) {
      invoke.reject("no path")
      return
    }
    background(invoke) {
      val f = VideoFrame.of(File(src), args.side.coerceIn(64, 1280))
      JSObject()
        .put("jpeg", android.util.Base64.encodeToString(f.jpeg, android.util.Base64.NO_WRAP))
        .put("width", f.width)
        .put("height", f.height)
    }
  }

  // ─── A video written anew ────────────────────────────────────────────────

  /** What a video file of the app's is (VideoTranscode.kt, `VideoProbe`): the JSON of `messenger_media::video::VideoInfo`. */
  @Command
  fun videoProbe(invoke: Invoke) {
    val src = invoke.parseArgs(VideoProbeArgs::class.java).src
    if (src == null) {
      invoke.reject("no path")
      return
    }
    background(invoke) { VideoProbe.json(VideoProbe.of(File(src))) }
  }

  /**
   * `src` written anew at `dst` as the level asks (VideoTranscode.kt):
   * `{ width, height, durationMs }`, the picture as it is shown. Refused
   * with `cancelled` after `videoCancel`, with a short reason when the
   * phone could not; nothing is left at `dst` then.
   */
  @Command
  fun videoTranscode(invoke: Invoke) {
    val args = invoke.parseArgs(VideoTranscodeArgs::class.java)
    val id = args.id
    val src = args.src
    val dst = args.dst
    if (id.isNullOrEmpty() || src == null || dst == null) {
      invoke.reject("no id or paths")
      return
    }
    if (args.shortSide <= 0 || args.maxFps <= 0 || args.videoBps <= 0 || args.audioBps <= 0) {
      invoke.reject("no level")
      return
    }
    val target = VideoTarget(args.shortSide, args.maxFps, args.videoBps, args.audioBps)
    val channel = args.onProgress
    videos.start(id, File(src), File(dst), target, { permille -> channel?.send(JSObject().put("permille", permille)) }) { end ->
      when (end) {
        is TranscodeEnd.Done -> invoke.resolve(
          JSObject().put("width", end.width).put("height", end.height).put("durationMs", end.durationMs)
        )
        is TranscodeEnd.Cancelled -> invoke.reject("cancelled")
        is TranscodeEnd.Failed -> {
          Log.w(TAG, "video not written anew: ${end.reason}")
          invoke.reject(end.reason)
        }
      }
    }
  }

  /** Stops the transcode of `id`; it is refused with `cancelled`. Answers at once, also when nothing runs under it. */
  @Command
  fun videoCancel(invoke: Invoke) {
    invoke.parseArgs(VideoIdArgs::class.java).id?.let { videos.cancel(it) }
    invoke.resolve()
  }

  /** How far the transcode of `id` is: `{ permille }`, 0 when nothing ran under it. */
  @Command
  fun videoProgress(invoke: Invoke) {
    val id = invoke.parseArgs(VideoIdArgs::class.java).id
    invoke.resolve(JSObject().put("permille", if (id == null) 0 else videos.progress(id)))
  }

  // ─── Sharing a text ──────────────────────────────────────────────────────

  /**
   * A text into another app: the system's list of apps (`send`), the SMS
   * app with the text and no addressee (`sms`), a letter with a subject
   * (`mail`). The user picks the app and the addressee there; nothing comes
   * back. Refused with `no_app` when the phone has none for it.
   */
  @Command
  fun shareText(invoke: Invoke) {
    val args = invoke.parseArgs(ShareArgs::class.java)
    val text = args.text
    if (text.isNullOrEmpty()) {
      invoke.reject("no text")
      return
    }
    val intent = when (args.via) {
      "send" -> Intent.createChooser(
        Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text),
        null,
      )
      "sms" -> Intent(Intent.ACTION_SENDTO, Uri.parse("smsto:")).putExtra("sms_body", text)
      "mail" -> {
        val subject = args.subject.orEmpty()
        // Both in the address and as extras: some mail apps read only one of them.
        Intent(Intent.ACTION_SENDTO, Uri.parse("mailto:?subject=${Uri.encode(subject)}&body=${Uri.encode(text)}"))
          .putExtra(Intent.EXTRA_SUBJECT, subject)
          .putExtra(Intent.EXTRA_TEXT, text)
      }
      else -> {
        invoke.reject("unknown way")
        return
      }
    }
    activity.runOnUiThread {
      try {
        activity.startActivity(intent)
        invoke.resolve(JSObject())
      } catch (e: ActivityNotFoundException) {
        invoke.reject("no_app")
      }
    }
  }

  // ─── Save a picture ──────────────────────────────────────────────────────

  private fun mayWritePictures() =
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q || granted(Manifest.permission.WRITE_EXTERNAL_STORAGE)

  /**
   * A PNG of the app (a QR code, ROO-297) into the gallery, Pictures/Veydan.
   * Android 10+ asks nothing; an older one asks to write the storage, at
   * this tap only, and is refused with `storage_denied` when the user says no.
   */
  @Command
  fun savePicture(invoke: Invoke) = whenMayWritePictures(invoke) { writePicture(invoke) }

  /**
   * A photo or a video of a message («В галерею») into the gallery:
   * Pictures/Veydan or Movies/Veydan. Asks as `savePicture` does.
   */
  @Command
  fun saveMedia(invoke: Invoke) = whenMayWritePictures(invoke) { writeMedia(invoke) }

  private fun whenMayWritePictures(invoke: Invoke, write: () -> Unit) {
    if (mayWritePictures()) {
      write()
      return
    }
    // Android 9 and older only (maxSdkVersion 28 in the products): the public folders of the gallery.
    permissions.ask(arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE)) { granted ->
      if (granted) write() else invoke.reject("storage_denied")
    }
  }

  private fun writeMedia(invoke: Invoke) {
    val args = invoke.parseArgs(SaveMediaArgs::class.java)
    val path = args.path
    val name = args.name
    val mime = args.mime
    if (path.isNullOrEmpty() || name.isNullOrEmpty() || mime.isNullOrEmpty() || !(mime.startsWith("image/") || mime.startsWith("video/"))) {
      invoke.reject("no file")
      return
    }
    background(invoke) {
      Pictures.saveFileToGallery(activity, File(path), name, mime)
      JSObject()
    }
  }

  private fun writePicture(invoke: Invoke) {
    val args = invoke.parseArgs(SavePictureArgs::class.java)
    val data = args.data
    val name = args.name
    if (data.isNullOrEmpty() || name.isNullOrEmpty()) {
      invoke.reject("no picture")
      return
    }
    background(invoke) {
      Pictures.saveToGallery(activity, android.util.Base64.decode(data, android.util.Base64.DEFAULT), name)
      JSObject()
    }
  }
}

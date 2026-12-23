// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.media

import android.content.ContentValues
import android.content.Context
import android.graphics.Bitmap
import android.graphics.ColorSpace
import android.graphics.ImageDecoder
import android.media.MediaScannerConnection
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import java.io.File
import java.io.FileOutputStream
import java.io.OutputStream

/**
 * A photo of a format not every client shows (HEIC/HEIF) written anew as a
 * JPEG by the phone's own decoder (platform-spec, «Общие форматы
 * вложений»): `ImageDecoder` turns it upright as its camera said and gives
 * pixels alone, so nothing of the source (place, phone, time) reaches the
 * JPEG, which `Bitmap.compress` writes without EXIF. A photo larger than
 * `maxPixels` is decoded smaller to it. The app calls this one photo at a
 * time (`PHOTO_SLOTS`): a decoded photo is held whole in memory.
 */
object Pictures {
  fun toJpeg(src: File, dst: File, maxPixels: Long, quality: Int) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) {
      throw UnsupportedOperationException("no ImageDecoder before Android 9")
    }
    val source = ImageDecoder.createSource(src)
    val bitmap = ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
      // In memory the app reads, of 8 bits in sRGB: a JPEG is no more, and a 10-bit HDR photo is not a 64-bit picture.
      decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
      decoder.setTargetColorSpace(ColorSpace.get(ColorSpace.Named.SRGB))
      val (w, h) = targetSize(info.size.width, info.size.height, maxPixels)
      if (w != info.size.width || h != info.size.height) decoder.setTargetSize(w, h)
    }
    try {
      FileOutputStream(dst).use { out ->
        if (!bitmap.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(1, 100), out)) {
          throw IllegalStateException("the JPEG was not written")
        }
        out.fd.sync()
      }
    } catch (e: Exception) {
      dst.delete()
      throw e
    } finally {
      bitmap.recycle()
    }
  }

  /** The album of the gallery the app's own pictures go to: Pictures/Veydan. */
  const val ALBUM = "Veydan"

  /**
   * A PNG the app made (a QR code of «Сохранить», ROO-297) into the
   * gallery, album `ALBUM`, as `name` (`intoGallery`).
   */
  fun saveToGallery(context: Context, png: ByteArray, name: String) =
    intoGallery(context, name, "image/png") { it.write(png) }

  /**
   * A photo or a video of a message («В галерею»: `file`, one of the app's
   * own folders, only read) into the gallery as `name`: a picture into
   * Pictures/Veydan, a video into Movies/Veydan (`intoGallery`). `mime` is
   * what the file is, told by the app from its bytes.
   */
  fun saveFileToGallery(context: Context, file: File, name: String, mime: String) =
    intoGallery(context, name, mime) { out -> file.inputStream().use { it.copyTo(out, 1 shl 16) } }

  /** Whether a file of this type is kept among the videos of the gallery. */
  fun isVideo(mime: String) = mime.startsWith("video/")

  /** The public folder of the gallery a file of this type goes to: Movies for a video, Pictures for the rest. */
  fun galleryFolder(mime: String): String =
    if (isVideo(mime)) Environment.DIRECTORY_MOVIES else Environment.DIRECTORY_PICTURES

  /**
   * What `write` writes into the gallery, folder `ALBUM` of the pictures
   * or of the videos, as `name`. Android 10+ writes it through MediaStore,
   * which names a second one of the same name itself, and is told the file
   * was taken now: the gallery puts it last unless the file says a date of
   * its own (a picture of a message is saved without one). Before that it
   * is a file of the public folder (the caller has the permission to
   * write) that the media scanner is told about.
   */
  private fun intoGallery(context: Context, name: String, mime: String, write: (OutputStream) -> Unit) {
    val folder = galleryFolder(mime)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      val resolver = context.contentResolver
      val values = ContentValues().apply {
        put(MediaStore.MediaColumns.DISPLAY_NAME, name)
        put(MediaStore.MediaColumns.MIME_TYPE, mime)
        put(MediaStore.MediaColumns.RELATIVE_PATH, "$folder/$ALBUM")
        put(MediaStore.MediaColumns.DATE_TAKEN, System.currentTimeMillis())
        put(MediaStore.MediaColumns.IS_PENDING, 1)
      }
      val volume = MediaStore.VOLUME_EXTERNAL_PRIMARY
      val collection = if (isVideo(mime)) MediaStore.Video.Media.getContentUri(volume) else MediaStore.Images.Media.getContentUri(volume)
      val uri = resolver.insert(collection, values) ?: throw IllegalStateException("the gallery took no file")
      try {
        val out = resolver.openOutputStream(uri) ?: throw IllegalStateException("the file was not written")
        out.use(write)
        values.clear()
        values.put(MediaStore.MediaColumns.IS_PENDING, 0)
        resolver.update(uri, values, null, null)
      } catch (e: Exception) {
        resolver.delete(uri, null, null)
        throw e
      }
      return
    }
    @Suppress("DEPRECATION")
    val dir = File(Environment.getExternalStoragePublicDirectory(folder), ALBUM)
    if (!dir.isDirectory && !dir.mkdirs()) throw IllegalStateException("no folder for the file")
    val stem = name.substringBeforeLast('.')
    val ext = name.substringAfterLast('.', "png")
    var file = File(dir, name)
    var n = 1
    while (file.exists()) file = File(dir, "$stem (${n++}).$ext")
    try {
      FileOutputStream(file).use { out ->
        write(out)
        out.fd.sync()
      }
    } catch (e: Exception) {
      file.delete()
      throw e
    }
    MediaScannerConnection.scanFile(context, arrayOf(file.path), arrayOf(mime), null)
  }
}

// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.push

import android.content.Context
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import java.io.File
import java.lang.ref.WeakReference
import java.security.SecureRandom

/**
 * What the push service and the plugin share while the process lives.
 *
 * All of it starts empty in a process the push service started by itself:
 * nobody is looking, nothing is live, so every push is shown.
 */
internal object PushState {
  const val TAG = "VeydanPush"

  /** The app is on the screen. Set by the plugin, which exists only with the app's window. */
  @Volatile
  var visible: Boolean = false
    private set

  /** The app receives messages by itself right now. Told by the app. */
  @Volatile
  var live: Boolean = false

  /**
   * The chat the app shows on this phone now (`dm:…`, `group:…`), as the
   * page last said it; none in the list, with the lock closed or the page
   * hidden. Told by the app.
   */
  @Volatile
  var openChat: String? = null

  /**
   * The app is on the screen with `chat` open: its message is there, or
   * comes there when the app reaches its relays again (ROO-1308). So the
   * phone shows nothing of it, also while the app is not live: a network
   * that comes back brings the pushes held meanwhile sooner than the app
   * reconnects.
   */
  fun openHere(chat: String?): Boolean = visible && chat != null && chat == openChat

  private const val MUTED_FILE = "push/muted"

  /**
   * The app wants no push shown: the part of it the pushes are for is
   * switched off. Kept in a file, because a process the push service starts
   * knows nothing else of the app; it holds whatever the push server still
   * sends until it forgets the phone.
   */
  fun muted(context: Context): Boolean = File(context.noBackupFilesDir, MUTED_FILE).exists()

  fun setMuted(context: Context, muted: Boolean) {
    val file = File(context.noBackupFilesDir, MUTED_FILE)
    if (muted) {
      file.parentFile?.mkdirs()
      if (!file.exists() && !file.createNewFile()) {
        throw IllegalStateException("the mute could not be kept")
      }
    } else if (file.exists() && !file.delete()) {
      throw IllegalStateException("the mute could not be lifted")
    }
  }

  private const val TAP_KEY_FILE = "push/tap-key"

  /**
   * The secret every intent of a notification and of a chat's shortcut
   * carries, so a tap is told from an intent another app sent to the
   * exported launcher activity with the same extras. Kept in a file of the
   * app, because a notification outlives the process that showed it; made
   * once, at the first notification. Null when it cannot be kept: the
   * intent then carries none, and the tap opens the app at its start.
   */
  @Synchronized
  fun tapKey(context: Context): String? {
    val file = File(context.noBackupFilesDir, TAP_KEY_FILE)
    return try {
      file.takeIf { it.exists() }?.readText()?.trim()?.takeIf { it.length == 32 }
        ?: run {
          val bytes = ByteArray(16).also { SecureRandom().nextBytes(it) }
          val key = bytes.joinToString("") { "%02x".format(it.toInt() and 0xff) }
          file.parentFile?.mkdirs()
          file.writeText(key)
          key
        }
    } catch (e: Exception) {
      null
    }
  }

  /** The tap nobody has asked about yet. */
  private var tap: Tap? = null

  private var plugin: WeakReference<VeydanPushPlugin>? = null

  val screen = object : DefaultLifecycleObserver {
    override fun onStart(owner: LifecycleOwner) {
      visible = true
    }

    override fun onStop(owner: LifecycleOwner) {
      visible = false
    }
  }

  @Synchronized
  fun attach(plugin: VeydanPushPlugin) {
    this.plugin = WeakReference(plugin)
  }

  @Synchronized
  fun plugin(): VeydanPushPlugin? = plugin?.get()

  @Synchronized
  fun putTap(tap: Tap) {
    this.tap = tap
  }

  @Synchronized
  fun takeTap(): Tap? = tap.also { tap = null }
}

internal data class Tap(val type: String, val chat: String?)

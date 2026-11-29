// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.push

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.util.Base64
import android.util.Log
import android.webkit.WebView
import androidx.core.app.ActivityCompat
import androidx.lifecycle.ProcessLifecycleOwner
import app.tauri.PermissionState
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import com.google.android.gms.common.ConnectionResult
import com.google.android.gms.common.GoogleApiAvailability
import com.google.firebase.FirebaseApp
import com.google.firebase.messaging.FirebaseMessaging
import net.veydan.shell.Permissions

@InvokeArg
class ContextArgs {
  var live: Boolean = false
  var chat: String? = null
}

@InvokeArg
class MutedArgs {
  var muted: Boolean = false
}

@InvokeArg
class CancelArgs {
  var key: String? = null
}

@InvokeArg
class KeeperArgs {
  var on: Boolean = false
}

@InvokeArg
class KeysArgs {
  /** Base64 of the bundle. */
  var bundle: String? = null
}

private const val PREFS = "veydan-push"
private const val ASKED = "notifications-asked"

/**
 * The app's side of the push bridge. Called from the app's Rust code only.
 * The system's question for the notifications comes from the app's window
 * live now (Permissions.kt of veydan-shell), not Tauri's launcher of the
 * first window (ROO-1223); its state is read here, not from Tauri's cache
 * of the answers ("PluginPermStates"), which that question does not write.
 */
@TauriPlugin
class VeydanPushPlugin(private val activity: Activity) : Plugin(activity) {
  private val permissions = Permissions.of(activity)

  override fun load(webView: WebView) {
    PushState.attach(this)
    Notifier.ensureChannels(activity)
    Log.i(PushState.TAG, "at start: ${Notifier.channels(activity)}")
    activity.runOnUiThread {
      ProcessLifecycleOwner.get().lifecycle.addObserver(PushState.screen)
    }
    // Taps are caught by `Taps`, which exists before any plugin does.
  }

  internal fun tapped() {
    trigger("tap", JSObject())
  }

  internal fun tokenChanged(token: String) {
    trigger("token", JSObject().put("token", token))
  }

  /** The keeper of the channels is to take a turn (`Keeper`). */
  internal fun keeperWake(why: String) {
    trigger(Keeper.EVENT, JSObject().put("why", why))
  }

  /** Why the phone cannot receive pushes, or null when it can. */
  private fun unavailable(): String? {
    if (FirebaseApp.getApps(activity).isEmpty()) return "no_firebase_config"
    val play = GoogleApiAvailability.getInstance().isGooglePlayServicesAvailable(activity)
    if (play != ConnectionResult.SUCCESS) return "no_play_services"
    return null
  }

  /** What is known without a word to the push service. */
  @Command
  fun getState(invoke: Invoke) {
    val reason = unavailable()
    invoke.resolve(
      JSObject()
        .put("available", reason == null)
        .put("reason", reason)
        .put("permission", state())
        .put("appId", activity.packageName)
        .put("quiet", Notifier.quiet(activity))
    )
  }

  /**
   * Opens the system settings where messages are made to ring again: the
   * channel that is quiet, or the app's notifications when they are off.
   */
  @Command
  fun openSettings(invoke: Invoke) {
    try {
      activity.startActivity(Notifier.settings(activity))
      invoke.resolve()
    } catch (e: Exception) {
      invoke.reject("the settings did not open: ${e.javaClass.simpleName}")
    }
  }

  @Command
  fun getToken(invoke: Invoke) {
    val answer = JSObject().put("appId", activity.packageName)
    val reason = unavailable()
    if (reason != null) {
      invoke.resolve(answer.put("available", false).put("reason", reason))
      return
    }
    val messaging = FirebaseMessaging.getInstance()
    // From now on the service may renew the token by itself.
    messaging.isAutoInitEnabled = true
    messaging.token.addOnCompleteListener { task ->
      if (task.isSuccessful && !task.result.isNullOrEmpty()) {
        // For the one who debugs with the phone on a cable:
        //   adb shell setprop log.tag.VeydanPush VERBOSE
        if (Log.isLoggable(PushState.TAG, Log.VERBOSE)) {
          Log.v(PushState.TAG, "token=${task.result}")
        }
        invoke.resolve(answer.put("available", true).put("token", task.result))
      } else {
        invoke.resolve(
          answer.put("available", false)
            .put("reason", "token_failed")
            .put("detail", task.exception?.message ?: "")
        )
      }
    }
  }

  @Command
  fun deleteToken(invoke: Invoke) {
    if (unavailable() != null) {
      invoke.resolve()
      return
    }
    val messaging = FirebaseMessaging.getInstance()
    messaging.isAutoInitEnabled = false
    messaging.deleteToken().addOnCompleteListener { task ->
      if (task.isSuccessful) invoke.resolve()
      else invoke.reject(task.exception?.message ?: "the token could not be given up")
    }
  }

  /** Whether the system's question was answered once: here, or by Tauri's before ROO-1223. */
  private fun asked(): Boolean =
    activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getBoolean(ASKED, false) ||
      activity.getSharedPreferences("PluginPermStates", Context.MODE_PRIVATE)
        .contains(Manifest.permission.POST_NOTIFICATIONS)

  private fun systemGranted(): Boolean =
    activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

  private fun state(): String {
    if (Notifier.allowed(activity)) return PermissionState.GRANTED.toString()
    // Before Android 13 there is nothing to ask: the user turned them off.
    // Granted by the system, turned off in the app's settings: the same.
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || systemGranted()) {
      return PermissionState.DENIED.toString()
    }
    if (!asked()) return PermissionState.PROMPT.toString()
    // Refused once: the system asks again. Refused for good: it does not.
    val rationale = ActivityCompat.shouldShowRequestPermissionRationale(
      activity, Manifest.permission.POST_NOTIFICATIONS
    )
    return if (rationale) PermissionState.PROMPT_WITH_RATIONALE.toString() else PermissionState.DENIED.toString()
  }

  @Command
  fun permissionState(invoke: Invoke) {
    invoke.resolve(JSObject().put("state", state()))
  }

  @Command
  fun requestPermission(invoke: Invoke) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && !systemGranted()) {
      permissions.ask(arrayOf(Manifest.permission.POST_NOTIFICATIONS)) {
        activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putBoolean(ASKED, true).apply()
        permissionState(invoke)
      }
    } else {
      permissionState(invoke)
    }
  }

  @Command
  fun setContext(invoke: Invoke) {
    val args = invoke.parseArgs(ContextArgs::class.java)
    PushState.openChat = args.chat?.takeIf { Push.isChatKey(it) }
    PushState.live = args.live
    invoke.resolve()
  }

  @Command
  fun setMuted(invoke: Invoke) {
    val muted = invoke.parseArgs(MutedArgs::class.java).muted
    try {
      PushState.setMuted(activity, muted)
      invoke.resolve()
    } catch (e: Exception) {
      invoke.reject(e.message ?: "the mute was not changed")
    }
  }

  @Command
  fun takeTap(invoke: Invoke) {
    val answer = JSObject()
    PushState.takeTap()?.let { tap ->
      answer.put("tap", JSObject().put("type", tap.type).put("chat", tap.chat))
    }
    invoke.resolve(answer)
  }

  @Command
  fun cancel(invoke: Invoke) {
    val key = invoke.parseArgs(CancelArgs::class.java).key
    if (key != null && !Notifier.isClearable(key)) {
      invoke.reject("not a chat: $key")
      return
    }
    Notifier.cancel(activity, key)
    invoke.resolve()
  }

  @Command
  fun storeKeys(invoke: Invoke) {
    val b64 = invoke.parseArgs(KeysArgs::class.java).bundle
    if (b64.isNullOrEmpty()) {
      invoke.reject("no bundle")
      return
    }
    try {
      val bytes = Base64.decode(b64, Base64.DEFAULT)
      Keys.store(activity, bytes)
      bytes.fill(0)
      invoke.resolve()
    } catch (e: Exception) {
      invoke.reject("the keys were not kept: ${e.javaClass.simpleName}")
    }
  }

  @Command
  fun clearKeys(invoke: Invoke) {
    Keys.clear(activity)
    invoke.resolve()
  }

  /** Starts or stops the keeper's foreground service; answers whether it runs. */
  @Command
  fun keeperForeground(invoke: Invoke) {
    val on = invoke.parseArgs(KeeperArgs::class.java).on
    val running = if (on) KeeperService.start(activity) else {
      KeeperService.stop()
      false
    }
    invoke.resolve(JSObject().put("running", running))
  }

  /** Registers or cancels the keeper's periodic wake. */
  @Command
  fun keeperPeriodic(invoke: Invoke) {
    val on = invoke.parseArgs(KeeperArgs::class.java).on
    try {
      KeeperJob.schedule(activity, on)
      invoke.resolve()
    } catch (e: Exception) {
      invoke.reject("the periodic wake was not ${if (on) "set" else "cancelled"}: ${e.javaClass.simpleName}")
    }
  }
}

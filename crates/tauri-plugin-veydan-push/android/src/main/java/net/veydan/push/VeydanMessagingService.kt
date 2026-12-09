// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.push

import android.util.Log
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/**
 * Receives pushes. The system starts it on its own, also when the app is
 * not running, so nothing here may count on the app's window or on its
 * runtime. What the push is about is worked out by the messenger's core,
 * loaded on its own, with the keys the app left for it; without the keys,
 * or when the core cannot say, the notification says only that something
 * came. While the app has muted pushes nothing is shown.
 *
 * Every push leaves one line in the log with its trace id, the same id the
 * server logs: what came and what was done with it, never what it said.
 */
class VeydanMessagingService : FirebaseMessagingService() {
  override fun onMessageReceived(message: RemoteMessage) {
    val push = Push.from(message.data)
    if (push == null) {
      Log.w(PushState.TAG, "push dropped: no type")
      return
    }
    val outcome = try {
      if (push.type == Push.TYPE_SEALED) sealed(message.data) else handle(push)
    } catch (e: Exception) {
      // Where it broke, not what the push said.
      "not shown: ${e.javaClass.simpleName} at ${e.stackTrace.firstOrNull() ?: "?"}"
    }
    Log.i(PushState.TAG, "push type=${push.type} trace=${push.trace}: $outcome")
  }

  /**
   * A push of a private server, sealed to this phone's push key and carried
   * by the gateway. The core opens it with the key the app left, and only
   * when it is sealed by a server the phone registered at; what is inside
   * goes the way of every push. The question a server asks when the phone
   * registers there (`check`) shows nothing. Without keys (a PIN guards the
   * app) nothing can be opened, and the notification says only that
   * something came, as a push of the home server does then.
   */
  private fun sealed(data: Map<String, String>): String {
    if (PushState.muted(this)) {
      return "not shown, muted by the app"
    }
    val bundle = Keys.read(this) ?: ByteArray(0)
    val answer = try {
      Core.unseal(this, bundle, data)
    } finally {
      bundle.fill(0)
    } ?: return "dropped: no answer from the core"
    return when (answer.optString("outcome")) {
      "open" -> {
        val json = answer.optJSONObject("data") ?: return "dropped: the core opened nothing"
        val inner = buildMap { json.keys().forEach { key -> put(key, json.optString(key)) } }
        val push = Push.from(inner) ?: return "dropped: what is inside has no type"
        if (push.type == Push.TYPE_SEALED) return "dropped: a seal in a seal"
        // A private server speaks of its relay alone: a word of the network
        // (a broadcast, a manifest update) would be shown as Veydan's own.
        if (push.type !in Push.SEALED_TYPES) return "dropped: a type a private server has no word in (${push.type})"
        "opened, type=${push.type} trace=${push.trace}: ${handle(push)}"
      }
      "check" -> "not shown, the check of a registration"
      "no_keys" -> {
        if (PushState.visible && PushState.live) return "not shown, the app is on the screen"
        val notice = PlainNotice(kind = Push.TYPE_DM, chat = null, title = null, muted = false, count = 1)
        if (Notifier.showPlain(this, notice)) "shown plain (sealed, no keys)${Notifier.quietNote(this, notice.kind)}" else "not shown, notifications are off"
      }
      "dropped" -> "dropped: ${answer.optString("reason")}"
      else -> "dropped: ${answer.optString("error")}"
    }
  }

  private fun handle(push: Push): String {
    // A note to the keeper of a channel (the mark `channel` outside):
    // shown to nobody, the keeper takes a turn (`Keeper`).
    if (Keeper.isWake(push)) {
      return "keeper: ${Keeper.wake("push")}"
    }
    if (push.silent) {
      // Service pushes without a word to the user; their handling comes
      // with the features that need them.
      return "silent"
    }
    // The app switched the receiving part off; the server has not forgotten
    // the phone yet.
    if (PushState.muted(this)) {
      return "not shown, muted by the app"
    }
    if (!push.aboutMessage) {
      return if (Notifier.showService(this, push)) "shown" else "not shown, notifications are off"
    }
    // The user is looking at the app and the app gets messages by itself:
    // the message is already on the screen.
    if (PushState.visible && PushState.live) {
      return "not shown, the app is on the screen"
    }
    if (push.type == Push.TYPE_SYNC) {
      return if (Notifier.showMore(this, push.count)) "shown, ${push.count} more" else "not shown, notifications are off"
    }
    // Without keys the core still names the chat; nothing else (and
    // nothing at all of a call: the core answers `quiet`, `no_keys`).
    val bundle = Keys.read(this) ?: ByteArray(0)
    val answer = try {
      Core.describe(this, bundle, push.asData())
    } finally {
      bundle.fill(0)
    }
    val outcome = answer?.let { Outcome.from(it) }
    // The chat is open on the screen: the message is there, or comes there.
    val chat = when (outcome) {
      is Outcome.Show -> outcome.notice.chat
      is Outcome.Plain -> outcome.plain.chat
      else -> null
    }
    if (PushState.openHere(chat)) {
      return "not shown, the chat is open here"
    }
    return when (outcome) {
      null -> plain(push, PlainNotice.of(push), "no answer from the core")
      is Outcome.Show -> if (Notifier.show(this, outcome.notice)) shown(outcome.notice.kind, outcome.notice.muted) else "not shown, notifications are off"
      is Outcome.Plain -> plain(push, outcome.plain, if (outcome.plain.waits) "waits for the secret" else "the core says only that something came")
      // Another device of mine is reading the chat now: nothing at all.
      is Outcome.Quiet -> if (outcome.reason == READ_ELSEWHERE) "not shown, read elsewhere" else "quiet: ${outcome.reason}"
      is Outcome.Call -> Notifier.ring(this, outcome.call)
      is Outcome.CallEnd -> Notifier.endRinging(this, outcome.callId)
      is Outcome.Error -> plain(push, PlainNotice.of(push), outcome.error)
    }
  }

  /**
   * Something came, and that is all that can be said: `notice` is what
   * the core said of it, or what the push alone says when the core did
   * not answer. Not of a call: the server marked the push as one, and a
   * call rings now or never. A "New message" for it would be the
   * notification of nothing (the phone had no keys, the event could not
   * be had, or the core found no call in it); the app shows a missed
   * call when it runs. The core answers `quiet` for every such case it
   * sees; this is the phone's word on the ones it does not. The one
   * exception is a wrap the core marked `waits`: it waits for the
   * post-quantum secret of the account, whatever is inside, and the
   * person learns at least that something came.
   */
  private fun plain(push: Push, notice: PlainNotice, why: String): String {
    if (push.call && !notice.waits) return "not shown, a call that could not be opened ($why)"
    return if (Notifier.showPlain(this, notice)) "shown plain ($why)${Notifier.quietNote(this, notice.kind)}" else "not shown, notifications are off ($why)"
  }

  /**
   * "shown", and why it may not have been heard: a muted chat comes
   * quiet on purpose; a channel turned below high by the user or the
   * phone shows a message without a sound, or not on top, or not at all.
   */
  private fun shown(kind: String, muted: Boolean): String =
    (if (muted) "shown silent (muted)" else "shown") + Notifier.quietNote(this, kind)

  private companion object {
    /** The core's `Reason::ReadElsewhere`. */
    const val READ_ELSEWHERE = "read_elsewhere"
  }

  override fun onNewToken(token: String) {
    Log.i(PushState.TAG, "the push service gave a new token")
    PushState.plugin()?.tokenChanged(token)
  }
}

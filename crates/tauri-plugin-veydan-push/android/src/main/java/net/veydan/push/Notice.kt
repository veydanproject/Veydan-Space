// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.push

import org.json.JSONObject

/** What the messenger's core made of a push (messenger-notify, `Outcome`). */
internal sealed class Outcome {
  /** A message to show in full: who, what, where. */
  data class Show(val notice: Notice) : Outcome()

  /** Something came; no more can or may be said. */
  data class Plain(val plain: PlainNotice) : Outcome()

  /** Nothing to show, and why. */
  data class Quiet(val reason: String) : Outcome()

  /** Somebody calls: the phone rings with the call plugin's notification. */
  data class Call(val call: CallNotice) : Outcome()

  /**
   * A call the phone may be ringing for is over (taken on another device,
   * declined, given up by the caller): the ringing stops.
   */
  data class CallEnd(val callId: String) : Outcome()

  /** The core could not answer. */
  data class Error(val error: String) : Outcome()

  companion object {
    fun from(json: JSONObject): Outcome = when (json.optString("outcome")) {
      "show" -> Show(Notice.from(json))
      "plain" -> Plain(PlainNotice.from(json))
      "quiet" -> Quiet(json.optString("reason", "?"))
      "call" -> CallNotice.from(json)?.let { Call(it) } ?: Error("a call without an id")
      "call_end" -> json.str("call_id")?.takeIf { CALL_ID.matches(it) }?.let { CallEnd(it) } ?: Error("an end without a call id")
      else -> Error(json.optString("error", "unknown outcome"))
    }
  }
}

/** A call id as the core of calls makes it: 16 random bytes, hex. */
internal val CALL_ID = Regex("^[0-9a-f]{32}$")

/** An invitation to a call that came by push (`messenger-notify`, `CallNotice`). */
internal data class CallNotice(
  val callId: String,
  /** `audio` | `video` */
  val media: String,
  val name: String,
  val peerKey: String,
  val picture: String?,
  /** Unix seconds, the time inside the invitation. */
  val createdAt: Long,
  /** Unix seconds: after this the invitation is a missed call. */
  val expiresAt: Long,
  val hideOnLockscreen: Boolean,
) {
  companion object {
    fun from(json: JSONObject): CallNotice? {
      val callId = json.str("call_id")?.takeIf { CALL_ID.matches(it) } ?: return null
      return CallNotice(
        callId = callId,
        media = json.str("media") ?: "audio",
        name = json.str("name") ?: "",
        peerKey = json.str("peer_key") ?: "",
        picture = json.str("picture")?.takeIf { it.startsWith("https://") },
        createdAt = json.optLong("created_at", 0),
        expiresAt = json.optLong("expires_at", 0),
        hideOnLockscreen = json.optBoolean("hide_on_lockscreen", false),
      )
    }
  }
}

/**
 * The text under `key`, or null when there is none. `optString` gives the
 * word "null" for a JSON null, and a notification would show it.
 */
internal fun JSONObject.str(key: String): String? =
  if (isNull(key)) null else optString(key).takeIf { it.isNotEmpty() }

/** What a message was, without a word of any language (`messenger_core::Body`). */
internal sealed class Body {
  data class Text(val text: String) : Body()
  /** A message that is one link: `link` is `web`, `group` or `contact`; `title` what it names. */
  data class Link(val link: String, val title: String?) : Body()
  data class Media(
    val kind: String,
    val name: String?,
    val caption: String?,
    val durationMs: Long?,
    /** Files sent together carry one. */
    val batch: String?,
  ) : Body()
  data class Invite(val groupName: String) : Body()
  data class JoinRequest(val groupName: String) : Body()
  data class Welcome(val groupName: String) : Body()
  /** A text or a file somebody forwarded: told as `body` is. */
  data class Forwarded(val body: Body) : Body()

  companion object {
    fun from(json: JSONObject?): Body? {
      json ?: return null
      return when (json.str("t")) {
        "text" -> json.str("text")?.let { Text(it) }
        "link" -> Link(json.str("link") ?: "web", json.str("title"))
        "media" -> Media(
          kind = json.str("kind") ?: "file",
          name = json.str("name"),
          caption = json.str("caption"),
          durationMs = json.optLong("duration_ms", 0).takeIf { it > 0 },
          batch = json.str("batch"),
        )
        "invite" -> Invite(json.str("group_name") ?: "")
        "join_request" -> JoinRequest(json.str("group_name") ?: "")
        "welcome" -> Welcome(json.str("group_name") ?: "")
        "forwarded" -> from(json.optJSONObject("body"))?.let { Forwarded(it) }
        else -> null
      }
    }
  }
}

internal data class Notice(
  /** `dm` | `request` | `group` */
  val kind: String,
  val chat: String?,
  val title: String,
  val sender: String,
  val senderKey: String,
  val picture: String?,
  val body: Body?,
  val muted: Boolean,
  val hideOnLockscreen: Boolean,
  val count: Int,
) {
  companion object {
    fun from(json: JSONObject) = Notice(
      kind = json.str("kind") ?: "dm",
      chat = json.str("chat")?.takeIf { Push.isChatKey(it) },
      title = json.str("title") ?: "",
      sender = json.str("sender") ?: "",
      senderKey = json.str("sender_key") ?: "",
      picture = json.str("picture")?.takeIf { it.startsWith("https://") },
      body = Body.from(json.optJSONObject("body")),
      muted = json.optBoolean("muted", false),
      hideOnLockscreen = json.optBoolean("hide_on_lockscreen", false),
      count = json.optInt("count", 1).coerceIn(1, 9999),
    )
  }
}

internal data class PlainNotice(
  /** `dm` | `group` */
  val kind: String,
  val chat: String?,
  /** The group's name, when known. */
  val title: String?,
  val muted: Boolean,
  val count: Int,
  /**
   * A hybrid wrap no key of the bundle opens, on a device without the
   * post-quantum secret or one to be confirmed: a call or a message,
   * nobody here knows. Told even for a push marked as a call.
   */
  val waits: Boolean = false,
) {
  companion object {
    fun from(json: JSONObject) = PlainNotice(
      kind = json.str("kind") ?: "dm",
      chat = json.str("chat")?.takeIf { Push.isChatKey(it) },
      title = json.str("title"),
      muted = json.optBoolean("muted", false),
      count = json.optInt("count", 1).coerceIn(1, 9999),
      waits = json.optBoolean("waits", false),
    )

    /** What is known of a push without the core: its kind and its group. */
    fun of(push: Push) = PlainNotice(
      kind = push.type,
      chat = push.groupId?.let { "group:$it" },
      title = null,
      muted = false,
      count = push.count,
    )
  }
}

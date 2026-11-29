// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Generated from Rust (messenger-runtime/src/bindings.rs). Do not edit:
// run `make msg-types` after changing the Rust types.

/** What a call carries. */
export type CallMedia = "audio" | "video";

/** Who called whom. */
export type CallDirection = "in" | "out";

/** Where a call is: ringing on their side, ringing here, ICE looking for a way, talking, restoring a lost way while talking, over. */
export type CallPhase = "outgoing" | "incoming" | "connecting" | "active" | "reconnecting" | "ended";

/** Why a call is `reconnecting`: the way went, my network changed, or the peer lost the way. */
export type ReconnectReason = "connection_lost" | "network_changed" | "peer_lost";

/** How the media goes: directly between the two, or through a relay. */
export type CallVia = "direct" | "relay";

/** How a call ended; `answered_elsewhere` means another device of mine took it. */
export type CallOutcome = "missed" | "declined" | "busy" | "ended" | "failed" | "answered_elsewhere";

/** Which way a call may take: `auto` (directly when it works), `relay_only` (my address stays behind a relay). */
export type RelayPolicy = "auto" | "relay_only";

/** What the nearest node allows, as it said. */
export type CallLimits = { turn_lifetime_secs: number, turn_kbps_per_allocation: number, credentials_ttl_secs: number, };

/** Which video of a call: mine as the camera sees it, or the peer's. */
export type VideoTrack = "local" | "remote";

/** What I send as video, as `messenger_call_set_video` takes it: nothing, a camera (by id, or the default; `front`/`back` on a phone), a screen or window (by id, or the first screen; a computer only). */
export type VideoInput = { "kind": "off" } | { "kind": "camera", id?: string, } | { "kind": "screen", id?: string, };

/** How big my video is sent, for the next time it goes on: 640×360 or 1280×720 at 30 fps. */
export type VideoQuality = "360p" | "720p";

/** The size of the frames of one video as they show. */
export type VideoSize = { width: number, height: number, };

/** A camera the engine can open, as `messenger_call_list_cameras` lists them; `id` is what `VideoInput` and `messenger_call_switch_camera` take. */
export type CameraInfo = { 
/**
 * What `VideoInput::Camera` and `messenger_call_switch_camera` take:
 * a device path, an index, whatever the platform names a camera by.
 */
id: string, name: string, };

/** A screen or a window that can be shared, as `messenger_call_list_screens` lists them. */
export type ScreenInfo = { 
/**
 * What `VideoInput::Screen` takes.
 */
id: string, title: string, 
/**
 * A window rather than a whole screen.
 */
window: boolean, };

/** The call as the screen shows it: the `call` of every `call.*` event and the answer of the call commands. */
export type CallView = { call_id: string, 
/**
 * The peer, hex.
 */
peer: string, chat_id: string, 
/**
 * The private server of the chat of the call; absent for the home chat.
 */
server_id?: string, direction: CallDirection, media: CallMedia, phase: CallPhase, 
/**
 * How the media goes, once ICE settled.
 */
via?: CallVia, 
/**
 * Why the call is `reconnecting`; absent in every other phase.
 */
reconnect_reason?: ReconnectReason, muted: boolean, 
/**
 * When the invitation was made, unix seconds.
 */
started_at: number, 
/**
 * When it was taken.
 */
answered_at?: number, 
/**
 * The ids of the nodes this side uses, nearest first; empty when the
 * call goes with host candidates alone.
 */
nodes: Array<string>, limits?: CallLimits, 
/**
 * My video goes: the camera, or the screen (`video_screen`).
 */
video_local: boolean, 
/**
 * What I send is my screen, not my camera.
 */
video_screen: boolean, 
/**
 * The camera in use (or the one for the next time), by the id the
 * engine lists; absent for its default. On a phone `front` or `back`.
 */
camera?: string, 
/**
 * The peer's video goes, by its word (`call.video`) or by its
 * invitation; the screen shows a placeholder until frames come.
 */
video_remote: boolean, 
/**
 * What the peer sends is its screen, by its word; never while its
 * video is off. The screen shows it whole and says so.
 */
video_remote_screen: boolean, 
/**
 * The size of the frames each way, once some came; absent while that
 * video is off.
 */
video_local_size?: VideoSize, video_remote_size?: VideoSize, };

/** The payload of the runtime event `call.incoming`; `busy_with_group` says I sit in the room of a group call as it rings: its `accept` is refused, the screen shows "busy" instead of "answer". */
export type CallIncoming = { call: CallView, busy_with_group: boolean, };

/** The payload of the runtime event `call.ended`. */
export type CallEnded = { call: CallView, outcome: CallOutcome, 
/**
 * How long the call was answered, seconds; `null` for one that never was.
 */
duration_secs: number | null, };

/** The `stats` of the runtime event `call.stats`, as the engine tells them. */
export type CallStats = { rtt_ms?: number, bytes_sent?: number, bytes_received?: number, packets_lost?: number, jitter_ms?: number, };

/** A call node the client may use, as the settings list it. */
export type CallNodeView = { 
/**
 * `address:port#id`.
 */
reference: string, 
/**
 * The node's id, hex: what the TLS of its control channel is pinned to.
 */
id: string, 
/**
 * Whose it is: `own` (invited, or the setting), `project` (the
 * manifest), `volunteer` (the registry, or so named by the manifest).
 */
class: string, 
/**
 * A key of a private node is kept for it.
 */
has_key: boolean, };

/** One own node, as `messenger_call_set_nodes` takes it. */
export type CallNodeInput = { 
/**
 * `address:port#id`.
 */
reference: string, 
/**
 * The access key of a private node.
 */
key?: string, };

/** The call under way, the policy and the nodes, as `messenger_call_get_state` answers. */
export type CallState = { 
/**
 * The call under way, if any.
 */
call: CallView | null, policy: RelayPolicy, 
/**
 * Every node a call may use, the most preferred first.
 */
nodes: Array<CallNodeView>, 
/**
 * This build can make a call (it has a media engine).
 */
available: boolean, 
/**
 * How big my video is sent, for the next time it goes on.
 */
video_quality: VideoQuality, 
/**
 * This device takes calls (on by default). Off: every invitation is
 * ignored here without a word, so that my other devices ring for it;
 * nothing goes on record on this device.
 */
incoming_enabled: boolean, };

/** Which nodes calls may use: any (mine, the project's, volunteers'), the project's and mine, mine only. */
export type CallTrust = "any" | "project_and_own" | "own_only";

/** Whose a call node is: mine, a group's, the cloud of a subscription, the project's, a volunteer's. */
export type CallNodeClass = "own" | "group" | "cloud" | "project" | "volunteer";

/** Where a call node of the list came from: an invitation of this device, my own list, the cloud, the manifest, the registry. */
export type CallNodeSource = "device" | "setting" | "cloud" | "manifest" | "registry";

/** How a call node is, as far as this device knows: working, at its limits, not letting me in, not reached by the last probe, never asked. */
export type CallNodeHealth = "active" | "degraded" | "refused" | "unreachable" | "unknown";

/** One call node of the settings: whose, from where, how near and how full, whether a call may use it now. */
export type CallNodeInfo = { 
/**
 * `address:port#id`.
 */
reference: string, 
/**
 * 64 hex: what TLS to its control channel is pinned to.
 */
id: string, 
/**
 * `address:port` of its control channel.
 */
addr: string, class: CallNodeClass, source: CallNodeSource, 
/**
 * Mine (invited, or in my own list): only mine can be removed.
 */
mine: boolean, 
/**
 * A key or the credentials of this device are kept for it.
 */
has_key: boolean, 
/**
 * The label of its invitation, else what this device called itself
 * when invited.
 */
label?: string, 
/**
 * The region the node names for itself in the registry (`eu`); the
 * registry knows no country.
 */
region?: string, 
/**
 * What it can do: the node's word when it was spoken to, the
 * registry's otherwise (`sfu`, `cascade`, `turn-tls`…).
 */
caps: Array<string>, 
/**
 * The round trip of the last answer.
 */
rtt_ms?: number, 
/**
 * How full, percent: the node's own word when it was spoken to
 * lately, the registry's otherwise.
 */
load?: number, health: CallNodeHealth, 
/**
 * Private (only for those with a key or an invitation), by its word.
 */
private?: boolean, version?: string, 
/**
 * A call may use it now: the trust level lets it, and it is in the
 * sets (the credentials of an invited node are readable, a degraded
 * node of the registry only while it lists no active one).
 */
used: boolean, 
/**
 * When this device was invited, unix seconds.
 */
added_at?: number, };

/** The call nodes and the trust level, as the `messenger_call_nodes_*` commands answer. */
export type CallNodesView = { trust: CallTrust, 
/**
 * Mine first, then the cloud's, the manifest's, the registry's: the
 * order in which a call tries them.
 */
nodes: Array<CallNodeInfo>, 
/**
 * This build asks a registry for volunteers' nodes.
 */
registry: boolean, 
/**
 * When the registry last answered, unix seconds.
 */
registry_checked_at: number | null, 
/**
 * The registry is not asked now, whatever the trust level: the
 * project's servers are not in use (own ones, or none chosen yet),
 * or the silent mode is on. The list kept from before is still
 * shown and used under `any`.
 */
registry_paused: boolean, };

/** Where I am with the room of a group call: making it, joining it, in it, restoring the way to the node, out of it. */
export type GroupCallPhase = "starting" | "joining" | "in_room" | "reconnecting" | "left";

/** One seat of the room of a group call; only a verified seat is a person and is heard. `video_mid` is what `messenger_group_call_video_subscribe` takes; `camera`, `mic`, `screen` are the seat's own word of state, absent when not known (a client of 5.1.11 and before). */
export type GroupParticipant = { 
/**
 * The seat: the node's participant id.
 */
id: number, 
/**
 * Who sits there, hex, once its word of identity was checked.
 */
npub?: string, 
/**
 * The word of identity checked: a member, signed by its key, on
 * this seat. Only a verified seat is shown as a person and heard.
 */
verified: boolean, speaking: boolean, 
/**
 * The seat sends sound.
 */
audio: boolean, 
/**
 * The m-line of the seat's sound when it sends one.
 */
audio_mid?: string, 
/**
 * The m-line of the seat's video when it sends one: what
 * `messenger_group_call_video_subscribe` takes.
 */
video_mid?: string, me: boolean, 
/**
 * The seat's camera is on, by its own word of state (mine: my own
 * state). Absent: not known — the seat is not verified, its word has
 * not come yet, or its client is of before the word (5.1.11 and
 * older); the screen judges such a seat by its frames, as before.
 */
camera?: boolean, 
/**
 * The seat's microphone is on (not muted), the same way.
 */
mic?: boolean, 
/**
 * The seat shares its screen (its video is the screen, not the
 * camera), the same way. The seat's video is on when `camera` or
 * `screen` is.
 */
screen?: boolean, };

/** The room of a group call I am in: the `call` of `group_call.state` and the answer of the group call commands. */
export type GroupCallView = { call_id: string, group_id: string, chat_id: string, phase: GroupCallPhase, media: CallMedia, muted: boolean, video_local: boolean, 
/**
 * The camera in use (or the one for the next time), by the id the
 * engine lists; absent for its default. On a phone `front` or `back`.
 */
camera?: string, 
/**
 * Who made the room, hex.
 */
started_by: string, 
/**
 * When the room was made, unix seconds.
 */
started_at: number, 
/**
 * When I got into the room.
 */
joined_at?: number, 
/**
 * The node I am connected to, `address:port#id`: the node of the
 * room, or my own nearest node when I sit in the room through it
 * (the cascade, services/call/spec/cascade.md).
 */
node: string, 
/**
 * The node the room is on (its home), `address:port#id`; equal to
 * `node` when I sit there directly. When the home dies the room
 * moves (`call.move`): both change, and the phase goes
 * `reconnecting` → `in_room` again under the same `call_id`.
 */
home: string, 
/**
 * My seat, once the node gave it.
 */
participant?: number, 
/**
 * The epoch of the keys I send with.
 */
epoch: number, 
/**
 * Every seat of the room, mine included, by seat.
 */
participants: Array<GroupParticipant>, limits?: CallLimits, 
/**
 * The most the room takes from one participant, kbit/s (0: no limit).
 */
kbps_per_participant: number, 
/**
 * Seats the room has at most (0: the node did not say).
 */
max_participants: number, };

/** A call announced in a group, for the banner of its chat: the `call` of `group_call.started` and `group_call.ended`. */
export type GroupCallAnnounced = { call_id: string, group_id: string, chat_id: string, media: CallMedia, 
/**
 * Who made the room, hex.
 */
started_by: string, started_at: number, 
/**
 * The members in the room by their own word, hex.
 */
participants: Array<string>, 
/**
 * I am in this room.
 */
joined: boolean, };

/** The payload of the runtime event `group_call.ended`. */
export type GroupCallEnded = { call: GroupCallAnnounced, outcome: CallOutcome, 
/**
 * From the start of the room to the end, seconds; `null` when unknown.
 */
duration_secs: number | null, };

/** The payload of the runtime event `group_call.level`: how loud one seat is. */
export type GroupCallLevel = { call_id: string, participant: number, level: number, };

/** The room I am in and the call announced in a group, as `messenger_group_call_get_state` answers. */
export type GroupCallState = { call: GroupCallView | null, announced: GroupCallAnnounced | null, };

/** Whose call a line of the journal is: between two, or of a group. */
export type CallLogKind = "dm" | "group";

/** A call of the journal (the section «Звонки»), over, as `messenger_call_history` lists them, newest first. */
export type CallLogEntry = { call_id: string, 
/**
 * `dm:<hex>` or `group:<id>`; the chat may be gone since.
 */
chat_id: string, 
/**
 * The peer (hex) of a call between two, the group id of a group call.
 */
peer: string, kind: CallLogKind, 
/**
 * `out` when I called (or started the room).
 */
direction: CallDirection, media: CallMedia, 
/**
 * Unix seconds.
 */
started_at: number, answered_at: number | null, ended_at: number | null, outcome: CallOutcome, 
/**
 * How long it was talked; `null` for a call nobody took.
 */
duration_secs: number | null, via_relay: boolean, 
/**
 * Who made the room of a group call (hex).
 */
started_by: string | null, 
/**
 * How many people a group call saw, me included; 0 between two.
 */
participants: number, };

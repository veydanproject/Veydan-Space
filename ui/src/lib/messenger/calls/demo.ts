// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Calls of the browser preview (`pnpm dev` without Tauri), played so that
// every screen of a call can be looked at without a backend. Never used
// inside the app.
//
// A call made in the demo is answered in a few seconds (Boris declines); one
// comes in when asked:
//   localStorage['messenger.demo.call'] = 'incoming' | 'active' | 'relay' | 'outgoing'
//     | 'video' (a video call rings) | 'video-active' | 'video-outgoing'
// plays it a moment after the page loads, and `window.veydanDemoCall(kind)`
// plays it at once (also `'end'`, `'peer-video'` that turns Alice's camera
// off or on, `'peer-screen'` that shares her screen or stops it, `'peer-pause'` that holds her frames back for 15 seconds while
// her camera stays on, `'peer-blink'` for 2 seconds, as a change of the
// way's bandwidth does, and `'reconnect'` that loses the line for a few
// seconds). With
// "Accept calls on this device" off, a call from Alice does not ring.
//
// Video is a test picture (calls/video.ts `testPattern`) sent to the page's
// channel as the runtime sends frames: the peer's 640×360, mine 640×360 as
// well on a computer and as a phone's front camera gives it (turned, to be
// stood upright by the page) on a narrow screen, my screen 960×540. As the
// runtime does, the next frame goes only once the page acknowledged the
// last one (`messenger_call_video_ack`).
//
// The calls of groups are calls/groupDemo.ts's (`messenger.demo.gcall`), on the
// same channels of frames; one call of either kind at a time, as in the app.

import type { CallStateView, MessengerChat, MessengerMessage } from '../api';
import type {
  CallLogEntry, CallMedia, CallNodeInput, CallNodeView, CallOutcome, CallView, RelayPolicy, VideoInput, VideoQuality, VideoTrack,
} from '../generated/calls';
import { demoGroupCallMocks } from './groupDemo';
import { HEADER_BYTES, testPattern } from './video';

export interface DemoCallHost {
  /** The demo's data is on (`messenger.demo=1`). */
  demo: boolean;
  emit: (name: string, payload: unknown) => void;
  chat: (peer: string) => MessengerChat;
  /** The messages of a chat, to add a call's line to. */
  lines: (chatId: string) => MessengerMessage[];
  /** The chat list shows the call. */
  touch: (chatId: string, at: number) => void;
  /** My key, hex. */
  me: () => string;
  /** A group I am in (its id), for the journal's call of a group; `null` when none. */
  group?: () => string | null;
  /** The members of a group I am in, hex; empty for any other. */
  members: (groupId: string) => string[];
}

/** The page's channel of video frames, as the preview hands it. */
export interface DemoChannel {
  onmessage?: (data: ArrayBuffer) => void;
}

const ALICE = '1a'.repeat(32);
const BORIS = '2b'.repeat(32);
const NODE = '108.61.171.68:8443#fda09da75199c4e04601a9df309710fab15cd7b2b806ca3b2bbab202582a6dca';
const REF = /^[^\s#]+:\d{1,5}#[0-9a-fA-F]{64}$/;

const CAMERAS = [{ id: '/dev/video0', name: 'Integrated Camera' }, { id: '/dev/video2', name: 'USB Camera' }];
const SCREENS = [
  { id: 'screen:0', title: 'Screen 1', window: false },
  { id: 'window:4194307', title: 'Veydan — notes on calls', window: true },
  { id: 'window:6291462', title: 'Terminal', window: true },
];
const FPS = 24;

const nowSecs = () => Math.floor(Date.now() / 1000);
/** A phone of the demo: a narrow page. Its own camera gives its frames turned. */
const narrow = () => typeof window !== 'undefined' && window.innerWidth < 600;
const hexId = () => Array.from({ length: 32 }, () => Math.floor(Math.random() * 16).toString(16)).join('');

export function demoCallMocks(host: DemoCallHost): Record<string, (args?: Record<string, unknown>) => unknown> {
  let call: CallView | null = null;
  let policy: RelayPolicy = 'auto';
  let own: { reference: string; key: boolean }[] = [];
  const timers: ReturnType<typeof setTimeout>[] = [];
  let pulse: ReturnType<typeof setInterval> | null = null;
  let asked = false;
  /** The phone of the demo: its earpiece and loudspeaker. */
  let route: 'earpiece' | 'speaker' = 'earpiece';
  let quality: VideoQuality = '360p';
  /** Calls ring on this device. */
  let incoming = true;
  /** The peer's frames are held back until then (`Date.now()`), the camera on. */
  let peerPausedUntil = 0;
  /**
   * The page's channels, by subscription: each gets the test picture of its
   * track. `sent`: the `seq` of the frame the page has not acknowledged yet;
   * no other goes until it has.
   */
  const subs = new Map<number, {
    owner: 'call' | 'group'; channel: DemoChannel; seq: number; sent: number | null; timer: ReturnType<typeof setInterval>;
  }>();
  let nextSub = 1;

  const nodes = (): CallNodeView[] => [
    ...own.map((n) => ({ reference: n.reference, id: n.reference.split('#')[1].toLowerCase(), class: 'own', has_key: n.key })),
    ...(own.some((n) => n.reference === NODE) ? [] : [{ reference: NODE, id: NODE.split('#')[1], class: 'project', has_key: false }]),
  ];
  const state = (): CallStateView => ({ call, policy, nodes: nodes(), available: true, video_quality: quality, incoming_enabled: incoming });
  const later = (ms: number, fn: () => void) => timers.push(setTimeout(fn, ms));
  const stopAll = () => {
    while (timers.length) clearTimeout(timers.pop());
    if (pulse) clearInterval(pulse);
    pulse = null;
  };

  function line(view: CallView, outcome: CallOutcome | null, duration: number | null) {
    const id = `sys:call:${view.call_id}`;
    const list = host.lines(view.chat_id);
    const media = {
      call_id: view.call_id, direction: view.direction, media: view.media, outcome,
      duration_secs: duration, via: outcome ? (view.via ?? 'direct') : null, started_at: view.started_at,
    };
    const old = list.find((m) => m.id === id);
    if (old) {
      old.media = media;
      host.emit('dm.updated', { chat_id: view.chat_id, message_id: id });
      return;
    }
    const m: MessengerMessage = {
      id, chat_id: view.chat_id, direction: view.direction, status: 'sent', content_type: 'system', text: 'call', sender_pubkey: '',
      reply_to: null, created_at: view.started_at, edited_at: null, deleted: false, failure_reason: null, media,
      delivered_at: null, read_at: null, seen_by: [], reactions: [],
    };
    list.push(m);
    host.touch(view.chat_id, view.started_at);
    host.emit('dm.message', { chat_id: view.chat_id, message: m, historical: true });
  }

  function put(view: CallView, event = 'call.state') {
    call = sized(view);
    host.emit(event, { call });
  }

  /** The sizes of the videos as the runtime tells them: there while a video goes. */
  function sized(view: CallView): CallView {
    const mine = view.video_screen ? { width: 960, height: 540 } : narrow() ? { width: 360, height: 640 } : { width: 640, height: 360 };
    return {
      ...view,
      video_local_size: view.video_local ? mine : undefined,
      video_remote_size: view.video_remote && view.phase === 'active' ? (view.video_remote_screen ? { width: 1280, height: 800 } : { width: 640, height: 360 }) : undefined,
    };
  }

  /** One frame of a track, or nothing while that video does not go. */
  function frame(track: VideoTrack, seq: number): ArrayBuffer | null {
    const c = call;
    if (!c || c.phase === 'incoming') return null;
    if (track === 'remote') {
      if (!c.video_remote || c.phase !== 'active' || Date.now() < peerPausedUntil) return null;
      return c.video_remote_screen ? testPattern(1280, 800, seq, 0.6) : testPattern(640, 360, seq, 2.2);
    }
    if (!c.video_local) return null;
    if (c.video_screen) return testPattern(960, 540, seq, 0.6);
    const back = c.camera === 'back' || c.camera === CAMERAS[1].id;
    return narrow() ? testPattern(360, 640, seq, back ? 4.4 : 5.4, 270) : testPattern(640, 360, seq, back ? 4.4 : 5.4);
  }

  function unsubscribe(id: number, last: boolean) {
    const s = subs.get(id);
    if (!s) return;
    clearInterval(s.timer);
    subs.delete(id);
    if (last) s.channel.onmessage?.(new ArrayBuffer(HEADER_BYTES));
  }

  /**
   * A subscription of the page's channel: `make` gives the frame `seq`, or
   * nothing while that video does not go; `fps` frames a second at most,
   * the next one only once the page acknowledged the last.
   */
  function subscribe(owner: 'call' | 'group', channel: DemoChannel, make: (seq: number) => ArrayBuffer | null, fps = FPS): number {
    const id = nextSub++;
    const sub = {
      owner, channel, seq: 0, sent: null as number | null,
      timer: setInterval(() => {
        if (sub.sent != null) return;
        const f = make(sub.seq);
        if (!f) return;
        sub.sent = sub.seq;
        sub.seq += 1;
        sub.channel.onmessage?.(f);
      }, 1000 / fps),
    };
    subs.set(id, sub);
    return id;
  }

  /** The last message to every subscription of `owner`: its call is over. */
  function endAll(owner: 'call' | 'group') {
    for (const [id, s] of [...subs]) if (s.owner === owner) unsubscribe(id, true);
  }

  /** A subscription made without a call: its last message at once. */
  function endNow(channel: DemoChannel): number {
    const id = nextSub++;
    setTimeout(() => channel.onmessage?.(new ArrayBuffer(HEADER_BYTES)), 0);
    return id;
  }

  /** Talking: the clock runs, the engine tells its numbers, the peer speaks in bursts. */
  function talk(via: 'direct' | 'relay') {
    if (!call) return;
    put({ ...call, phase: 'active', via, answered_at: call.answered_at ?? nowSecs() });
    let t = 0;
    pulse = setInterval(() => {
      if (!call) return;
      t += 1;
      const speaking = Math.sin(t / 9) > -0.2;
      host.emit('call.level', { call_id: call.call_id, level: speaking ? 0.25 + 0.6 * Math.abs(Math.sin(t * 1.7)) * Math.random() : 0.02 });
      if (t % 10 === 1) {
        const relay = call.via === 'relay';
        host.emit('call.stats', {
          call_id: call.call_id,
          stats: { rtt_ms: (relay ? 92 : 38) + Math.round(Math.random() * 14), packets_lost: Math.floor(t / 40), jitter_ms: 3 + Math.round(Math.random() * 4), bytes_sent: t * 4200, bytes_received: t * 4100 },
        });
      }
    }, 200);
  }

  function finish(outcome: CallOutcome) {
    const c = call;
    if (!c) return;
    stopAll();
    route = 'earpiece';
    const duration = c.answered_at ? nowSecs() - c.answered_at : null;
    call = null;
    endAll('call');
    line(c, outcome, duration);
    record(c, outcome, duration);
    host.emit('call.ended', { call: { ...c, phase: 'ended' }, outcome, duration_secs: duration });
  }

  // The journal (the section «Звонки»): a few calls of the past with the
  // demo's data, then every call that ends here.
  let log: CallLogEntry[] = [];
  let seeded = false;
  let seenAt = 0;
  function record(c: CallView, outcome: CallOutcome, duration: number | null) {
    log.unshift({
      call_id: c.call_id, chat_id: c.chat_id, peer: c.peer, kind: 'dm', direction: c.direction, media: c.media,
      started_at: c.started_at, answered_at: c.answered_at ?? null, ended_at: nowSecs(), outcome, duration_secs: duration,
      via_relay: c.via === 'relay', started_by: null, participants: 0,
    });
  }
  function seed() {
    if (seeded || !host.demo) return;
    seeded = true;
    const now = nowSecs();
    const past = (peer: string, ago: number, o: Partial<CallLogEntry>): CallLogEntry => {
      const chat = host.chat(peer);
      return {
        call_id: hexId(), chat_id: chat.id, peer: chat.peer_pubkey ?? peer, kind: 'dm', direction: 'in', media: 'audio',
        started_at: now - ago, answered_at: null, ended_at: now - ago + 40, outcome: 'missed', duration_secs: null,
        via_relay: false, started_by: null, participants: 0, ...o,
      };
    };
    const talked = (secs: number) => ({ outcome: 'ended' as const, answered_at: now, duration_secs: secs });
    const gid = host.group?.() ?? null;
    log = [
      past(ALICE, 1200, {}),
      past(ALICE, 1500, {}),
      past(BORIS, 5400, { direction: 'out', ...talked(252) }),
      ...(gid ? [{ ...past(ALICE, 26 * 3600, { ...talked(1310), participants: 4, started_by: ALICE }), chat_id: `group:${gid}`, peer: gid, kind: 'group' as const }] : []),
      past(ALICE, 30 * 3600, { media: 'video', ...talked(735), via_relay: true }),
      past(BORIS, 75 * 3600, { direction: 'out', outcome: 'declined' }),
      past(ALICE, 120 * 3600, { direction: 'out', outcome: 'missed' }),
    ];
    seenAt = now - 1800;
  }
  const missedNow = () => log.filter((e) => e.kind === 'dm' && e.direction === 'in' && (e.outcome === 'missed' || e.outcome === 'busy') && e.started_at > seenAt).length;

  function newCall(peer: string, direction: 'in' | 'out', media: CallMedia): CallView {
    const chat = host.chat(peer);
    return {
      call_id: hexId(), peer: chat.peer_pubkey ?? peer, chat_id: chat.id, direction, media, phase: direction === 'in' ? 'incoming' : 'outgoing',
      muted: false, started_at: nowSecs(), nodes: [NODE.split('#')[1]],
      // A video call: the caller's camera is on from the start, the peer's once it answers.
      video_local: media === 'video' && direction === 'out', video_screen: false, video_remote: media === 'video' && direction === 'in', video_remote_screen: false,
      limits: { turn_lifetime_secs: 600, turn_kbps_per_allocation: 2000, credentials_ttl_secs: 600 },
    };
  }

  /** A call from Alice: ringing, or already answered (on "another screen", as the phone's Answer does). */
  function play(kind: string) {
    if (kind === 'end') { finish(call?.answered_at ? 'ended' : 'missed'); return; }
    if (kind === 'peer-video') { if (call) put({ ...call, video_remote: !call.video_remote, video_remote_screen: false }); return; }
    if (kind === 'peer-screen') { if (call) put({ ...call, video_remote: !call.video_remote_screen, video_remote_screen: !call.video_remote_screen }); return; }
    if (kind === 'peer-pause' || kind === 'peer-blink') { peerPausedUntil = Date.now() + (kind === 'peer-pause' ? 15_000 : 2000); return; }
    if (kind === 'reconnect') {
      const c = call;
      if (!c || c.phase !== 'active') return;
      put({ ...c, phase: 'reconnecting', reconnect_reason: 'connection_lost', via: undefined });
      later(2500, () => { if (call?.call_id === c.call_id) put({ ...call, phase: 'active', reconnect_reason: undefined, via: c.via }); });
      return;
    }
    if (call) return;
    if (kind === 'outgoing' || kind === 'video-outgoing') { start({ peer: ALICE, media: kind === 'outgoing' ? 'audio' : 'video' }, true); return; }
    const media: CallMedia = kind.startsWith('video') ? 'video' : 'audio';
    // Calls do not ring here: Alice's goes to my other devices.
    if (!incoming) return;
    const view = newCall(ALICE, 'in', media);
    line(view, null, null);
    put(view, 'call.incoming');
    if (kind === 'incoming' || kind === 'video') {
      later(45_000, () => { if (call?.call_id === view.call_id && call.phase === 'incoming') finish('missed'); });
      return;
    }
    put({ ...view, phase: 'connecting', answered_at: nowSecs() - 83, video_local: media === 'video' });
    talk(kind === 'relay' ? 'relay' : 'direct');
  }

  /** `hold`: the peer never answers (the screen of a call that rings). */
  function start(a: Record<string, unknown> | undefined, hold = false): CallView {
    if (call) throw { code: 'other', message: 'a call is under way' };
    if (group.active()) throw { code: 'invalid', message: 'a group call is under way' };
    const chat = host.chat(String(a?.peer ?? ''));
    if (chat.mode !== 'full_chat') throw { code: 'other', message: 'calls go to contacts only' };
    // The address, not the bare peer: a private chat's call is that chat's.
    const view = newCall(String(a?.peer ?? ''), 'out', (a?.media as CallMedia) ?? 'audio');
    line(view, null, null);
    put(view);
    if (hold) return view;
    if (view.peer === BORIS) {
      later(4000, () => { if (call?.call_id === view.call_id) finish('declined'); });
      return view;
    }
    later(3500, () => {
      if (call?.call_id !== view.call_id) return;
      put({ ...call, phase: 'connecting', answered_at: nowSecs(), video_remote: call.video_remote || view.media === 'video' });
      later(1200, () => { if (call?.call_id === view.call_id) talk(policy === 'relay_only' ? 'relay' : 'direct'); });
    });
    return view;
  }

  // The calls of groups: their own state, the same channels of frames.
  const group = demoGroupCallMocks(host, { subscribe: (channel, make, fps) => subscribe('group', channel, make, fps), endAll: () => endAll('group'), endNow, dmBusy: () => call !== null });

  if (host.demo && typeof window !== 'undefined') {
    (window as unknown as { veydanDemoCall?: (kind: string) => void }).veydanDemoCall = play;
  }

  return {
    messenger_call_history: (a) => {
      seed();
      const before = typeof a?.before === 'number' ? a.before : null;
      const limit = typeof a?.limit === 'number' ? a.limit : 50;
      return log.filter((e) => before === null || e.started_at < before).slice(0, limit);
    },
    messenger_call_history_hide: (a) => {
      const gone = new Set((a?.callIds as string[] | undefined) ?? []);
      log = log.filter((e) => !gone.has(e.call_id));
    },
    messenger_call_history_clear: () => { log = []; },
    messenger_calls_missed: () => { seed(); return missedNow(); },
    messenger_calls_mark_seen: () => { seenAt = nowSecs(); },
    messenger_call_get_state: () => {
      // The call the demo was asked for comes once the screen has looked.
      if (!asked && host.demo) {
        asked = true;
        let kind: string | null = null;
        try { kind = localStorage.getItem('messenger.demo.call'); } catch { /* no storage */ }
        if (kind) setTimeout(() => play(kind), 1500);
      }
      return state();
    },
    messenger_call_start: (a) => start(a),
    messenger_call_accept: (a) => {
      if (!call || call.call_id !== a?.callId || call.phase !== 'incoming') throw { code: 'other', message: 'no such call is ringing' };
      // Taking a video call turns my camera on, as the runtime does.
      put({ ...call, phase: 'connecting', answered_at: nowSecs(), video_local: call.media === 'video' });
      const id = call.call_id;
      later(900, () => { if (call?.call_id === id) talk(policy === 'relay_only' ? 'relay' : 'direct'); });
      return call;
    },
    messenger_call_decline: (a) => { if (call?.call_id === a?.callId) finish('declined'); },
    messenger_call_end: (a) => {
      if (!call || call.call_id !== a?.callId) throw { code: 'other', message: 'no such call' };
      finish(call.answered_at ? 'ended' : 'missed');
    },
    messenger_call_mute: (a) => {
      if (!call) throw { code: 'other', message: 'no call' };
      put({ ...call, muted: Boolean(a?.muted) });
      return call;
    },
    messenger_call_audio_route: (a) => {
      if (!call) throw { code: 'other', message: 'no call holds the sound' };
      const input = (a?.input ?? {}) as { op?: string; route?: string };
      if (input.op === 'set') route = input.route === 'speaker' ? 'speaker' : 'earpiece';
      return { current: route, available: ['earpiece', 'speaker'] };
    },
    messenger_call_set_video: (a) => {
      if (!call) throw { code: 'other', message: 'no call' };
      const input = (a?.input ?? { kind: 'off' }) as VideoInput;
      const on = input.kind !== 'off';
      const camera = input.kind === 'camera' ? (input.id ?? call.camera) : call.camera;
      put({ ...call, video_local: on, video_screen: input.kind === 'screen', camera });
      // Alice answers my camera with hers, a moment later.
      if (on && !call.video_remote) {
        const id = call.call_id;
        later(1500, () => { if (call?.call_id === id && call.video_local && !call.video_remote) put({ ...call, video_remote: true }); });
      }
      return call;
    },
    messenger_call_switch_camera: (a) => {
      if (!call) throw { code: 'other', message: 'no call' };
      const ids = narrow() ? ['front', 'back'] : CAMERAS.map((c) => c.id);
      const next = (a?.camera as string | null) ?? ids[(ids.indexOf(call.camera ?? ids[0]) + 1) % ids.length];
      put({ ...call, camera: next });
      return call;
    },
    messenger_call_list_cameras: () => (narrow() ? [] : CAMERAS),
    messenger_call_list_screens: () => SCREENS,
    messenger_call_share_screen: () => {
      if (!call) throw { code: 'other', message: 'no call' };
      put({ ...call, video_local: true, video_screen: true });
      return call;
    },
    messenger_call_set_incoming: (a) => { incoming = a?.enabled !== false; return state(); },
    messenger_call_set_video_quality: (a) => { quality = a?.quality === '720p' ? '720p' : '360p'; return state(); },
    messenger_call_video_subscribe: (a) => {
      const channel = (a?.channel ?? {}) as DemoChannel;
      const track: VideoTrack = a?.track === 'local' ? 'local' : 'remote';
      if (!call) return endNow(channel);
      return subscribe('call', channel, (seq) => frame(track, seq));
    },
    // The page took the frame `seq` (or a later one): the next may go.
    messenger_call_video_ack: (a) => {
      const s = subs.get(Number(a?.id));
      if (s && s.sent != null && Number(a?.seq) >= s.sent) s.sent = null;
    },
    messenger_call_video_unsubscribe: (a) => { unsubscribe(Number(a?.id), false); },
    messenger_call_set_policy: (a) => { policy = a?.policy === 'relay_only' ? 'relay_only' : 'auto'; return state(); },
    messenger_call_set_nodes: (a) => {
      const list = (a?.nodes ?? []) as CallNodeInput[];
      const bad = list.find((n) => !REF.test(n.reference.trim()));
      if (bad) throw { code: 'other', message: `invalid input: not a node reference (address:port#id): ${bad.reference}` };
      own = list.map((n) => ({ reference: n.reference.trim(), key: !!n.key || own.find((o) => o.reference === n.reference.trim())?.key === true }));
      return state();
    },
    ...group.mocks,
  };
}

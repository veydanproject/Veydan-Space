// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { GroupCallView, GroupParticipant } from '../generated/calls';
import {
  FOCUS_HOLD_MS, MY_VIDEO_MID, bannerKey, focusOf, holdFocus, gridShape, groupElapsed, groupStatusText, layerFor, mirrorsMine, nodeHost, overKey, roomPath, roomPathText, seatMuted,
  seatSendsVideo, seatVideoWord, seatsInOrder, tileWait,
} from './group';
import { callErrorText } from './words';

const tr = (key: string) => key;

function seat(id: number, over: Partial<GroupParticipant> = {}): GroupParticipant {
  return { id, npub: `${id}`.repeat(64).slice(0, 64), verified: true, speaking: false, audio: true, me: false, ...over };
}

function room(over: Partial<GroupCallView> = {}): GroupCallView {
  return {
    call_id: 'g1', group_id: 'g', chat_id: 'group:g', phase: 'in_room', media: 'audio', muted: false, video_local: false,
    started_by: 'ab', started_at: 1000, joined_at: 1010, node: '108.61.171.68:8443#' + 'ab'.repeat(32),
    home: '108.61.171.68:8443#' + 'ab'.repeat(32), participant: 1, epoch: 1,
    participants: [], kbps_per_participant: 0, max_participants: 0, ...over,
  };
}

describe('the seats of a room', () => {
  it('go the others first by seat, the unconfirmed after them, mine last', () => {
    const order = seatsInOrder([seat(1, { me: true }), seat(4), seat(2, { verified: false, npub: undefined }), seat(3)]);
    expect(order.map((p) => p.id)).toEqual([3, 4, 2, 1]);
  });

  it('show large the picked seat, else the video of who speaks or spoke last, never mine', () => {
    const list = [seat(1, { me: true, speaking: true, video_mid: 'v1' }), seat(2, { video_mid: 'v2' }), seat(3, { speaking: true }), seat(4, { video_mid: 'v4' })];
    expect(focusOf(list, null, null)).toBeNull();
    // A voice without a picture gains nothing from the large place.
    expect(focusOf(list, null, 3)).toBeNull();
    expect(focusOf(list, null, 2)).toBe(2);
    const talking = list.map((p) => (p.id === 4 ? { ...p, speaking: true } : p));
    expect(focusOf(talking, null, 2)).toBe(4);
    expect(focusOf(talking, 3, 2)).toBe(3);
    // A picked seat that left lets go.
    expect(focusOf(talking, 9, null)).toBe(4);
    // An unconfirmed seat is not shown large by itself.
    expect(focusOf([seat(5, { verified: false, speaking: true, video_mid: 'v5' })], null, 5)).toBeNull();
    // A track that sends no pictures is no video to show large.
    expect(focusOf(talking, null, 2, (id) => id !== 4)).toBe(2);
    expect(focusOf(talking, null, null, () => false)).toBeNull();
    // A seat that says its camera is on is large while it speaks, its frames
    // or none; one that says it is off is not, its pictures or not.
    const told = [seat(2, { video_mid: 'v2', camera: true, speaking: true }), seat(4, { video_mid: 'v4', camera: false })];
    expect(focusOf(told, null, null, () => false)).toBe(2);
    expect(focusOf(told, null, 4, () => true)).toBe(2);
    expect(focusOf([told[1]], null, 4, () => true)).toBeNull();
  });

  it('keep the large place by the voices a while, so two who talk in turns do not throw the screen to and fro', () => {
    const fits = (seat: number) => seat === 2 || seat === 4;
    let held = holdFocus({ seat: null, since: 0 }, 2, fits, 1000);
    // The first video that speaks takes the place at once.
    expect(held).toEqual({ seat: 2, since: 1000 });
    // Another speaks a moment later: the place stays.
    expect(holdFocus(held, 4, fits, 1000 + FOCUS_HOLD_MS - 1)).toBe(held);
    // The hold over: it goes.
    held = holdFocus(held, 4, fits, 1000 + FOCUS_HOLD_MS);
    expect(held).toEqual({ seat: 4, since: 1000 + FOCUS_HOLD_MS });
    // Nobody with a picture named (a voice alone speaks): the last picture stays large.
    expect(holdFocus(held, null, fits, 60_000)).toBe(held);
    // The held seat left, or its camera went off: let go at once.
    expect(holdFocus(held, 2, (seat) => seat === 2, held.since + 10)).toEqual({ seat: 2, since: held.since + 10 });
    expect(holdFocus(held, null, () => false, held.since + 10)).toEqual({ seat: null, since: held.since + 10 });
  });

  it('are cut into the grid that makes the tiles largest', () => {
    expect(gridShape(1, 800, 500)).toEqual({ cols: 1, rows: 1 });
    expect(gridShape(2, 800, 500)).toEqual({ cols: 2, rows: 1 });
    expect(gridShape(2, 400, 800, 3 / 4)).toEqual({ cols: 1, rows: 2 });
    expect(gridShape(4, 800, 500)).toEqual({ cols: 2, rows: 2 });
    expect(gridShape(5, 1200, 500)).toEqual({ cols: 3, rows: 2 });
    expect(gridShape(3, 0, 0)).toEqual({ cols: 1, rows: 3 });
  });
});

describe('the layer a tile asks for', () => {
  it('is the smallest that is not smaller than the tile', () => {
    expect(layerFor(160, 90)).toBe('q');
    expect(layerFor(320, 180, 1)).toBe('q');
    expect(layerFor(320, 180, 2)).toBe('h');
    expect(layerFor(600, 340)).toBe('h');
    expect(layerFor(1000, 560)).toBe('f');
    // A tall tile is filled by the picture's height.
    expect(layerFor(200, 400)).toBe('h');
  });
});

describe('the words of a room', () => {
  it('say the phase, or the clock from my entry', () => {
    expect(groupStatusText(room({ phase: 'starting' }), null, 2000, tr)).toBe('msg_gcall_phase_starting');
    expect(groupStatusText(room({ phase: 'joining' }), null, 2000, tr)).toBe('msg_gcall_phase_joining');
    expect(groupStatusText(room({ phase: 'reconnecting' }), null, 2000, tr)).toBe('msg_call_phase_reconnecting');
    expect(groupStatusText(room(), null, 1075, tr)).toBe('1:05');
    expect(groupElapsed({ started_at: 1000, joined_at: undefined }, 1030)).toBe(30);
    expect(groupStatusText(null, 'left', 0, tr)).toBe('msg_gcall_over_left');
    expect(overKey('failed')).toBe('msg_call_ended_failed');
    expect(overKey('ended')).toBe('msg_gcall_over_ended');
    expect(groupStatusText(null, null, 0, tr)).toBe('');
  });

  it('say the move while the room is on its way to another node, the clock once it is there', () => {
    expect(groupStatusText(room({ phase: 'reconnecting' }), null, 2000, tr, true)).toBe('msg_gcall_phase_moving');
    expect(groupStatusText(room({ phase: 'joining' }), null, 2000, tr, true)).toBe('msg_gcall_phase_moving');
    expect(groupStatusText(room(), null, 1075, tr, true)).toBe('1:05');
  });

  it('name the way to the room: one node, or mine and the room\'s', () => {
    const B = '149.28.37.154:8443#' + 'cd'.repeat(32);
    const words = (key: string, p?: Record<string, string>) => `${key}(${Object.values(p ?? {}).join(',')})`;
    expect(roomPath(room())).toEqual({ via: null, home: '108.61.171.68' });
    expect(roomPathText(room(), words)).toBe('msg_gcall_via_node(108.61.171.68)');
    expect(roomPath(room({ node: B }))).toEqual({ via: '149.28.37.154', home: '108.61.171.68' });
    expect(roomPathText(room({ node: B }), words)).toBe('msg_gcall_via_cascade(149.28.37.154,108.61.171.68)');
    // A runtime without the cascade says no home: the node is the room's.
    expect(roomPathText(room({ node: B, home: '' }), words)).toBe('msg_gcall_via_node(149.28.37.154)');
    expect(roomPath(room({ node: '', home: '' }))).toBeNull();
  });

  it('name the node by its address alone', () => {
    expect(nodeHost('108.61.171.68:8443#' + 'ab'.repeat(32))).toBe('108.61.171.68');
    expect(nodeHost('[2001:db8::1]:8443#' + 'ab'.repeat(32))).toBe('2001:db8::1');
    expect(nodeHost('call.example.org:443#ff')).toBe('call.example.org');
  });
});

describe('what a seat shows', () => {
  const pictures = (ids: number[]) => (seat: number) => ids.includes(seat);

  it('a camera only while its pictures come: every seat of a room has a video m-line from the start', () => {
    const b = seat(2, { video_mid: '2' });
    // An audio call, or the camera off: the m-line is there, no frames come.
    expect(seatSendsVideo(b, room(), pictures([]))).toBe(false);
    expect(seatSendsVideo(b, room(), pictures([2]))).toBe(true);
    expect(seatSendsVideo(seat(3), room(), pictures([3])), 'no track yet').toBe(false);
    expect(seatSendsVideo(seat(4, { verified: false, video_mid: '4' }), room(), pictures([4])), 'unconfirmed').toBe(false);
    // Mine: my own state.
    expect(seatSendsVideo(seat(1, { me: true }), room({ video_local: true }), pictures([]))).toBe(true);
    expect(seatSendsVideo(seat(1, { me: true, video_mid: '9' }), room(), pictures([1]))).toBe(false);
  });

  it('a camera as the seat itself says, whether its pictures come or not; by its pictures when it says nothing', () => {
    expect(seatVideoWord(seat(2))).toBeNull();
    expect(seatVideoWord(seat(2, { camera: true, mic: true, screen: false }))).toBe(true);
    expect(seatVideoWord(seat(2, { camera: false, mic: true, screen: true })), 'its screen').toBe(true);
    expect(seatVideoWord(seat(2, { camera: false, mic: true, screen: false }))).toBe(false);
    expect(seatVideoWord({ camera: null, screen: null } as unknown as GroupParticipant), 'null is not known either').toBeNull();
    const on = seat(2, { video_mid: '2', camera: true, screen: false });
    const off = seat(2, { video_mid: '2', camera: false, screen: false });
    // On: no picture for long changes nothing; off: at once, pictures or not.
    expect(seatSendsVideo(on, room(), pictures([]))).toBe(true);
    expect(seatSendsVideo(off, room(), pictures([2]))).toBe(false);
    expect(seatSendsVideo(seat(2, { video_mid: '2', camera: false, screen: true }), room(), pictures([]))).toBe(true);
    // A client of 5.1.11 says nothing: its pictures, as before.
    expect(seatSendsVideo(seat(2, { video_mid: '2' }), room(), pictures([2]))).toBe(true);
    expect(seatSendsVideo(seat(2, { video_mid: '2' }), room(), pictures([]))).toBe(false);
    // Still nothing without a confirmed seat or the m-line of its video.
    expect(seatSendsVideo({ ...on, verified: false }, room(), pictures([2]))).toBe(false);
    expect(seatSendsVideo({ ...on, video_mid: undefined }, room(), pictures([2]))).toBe(false);
  });

  it('a tile without a picture of a camera on: dark only while its pictures come, its face otherwise, "No signal" by the seat\'s clock', () => {
    const other = { me: false, told: true, live: false, lost: false, flowing: false, stale: false };
    // Made anew while the frames come: dark for the moment, the next picture is on its way.
    expect(tileWait({ ...other, flowing: true })).toBe('dark');
    // Made anew in a pause (another's voice moved it), or the camera on again: its face, waiting.
    expect(tileWait(other)).toBe('waiting');
    // Missing for VIDEO_LOST_MS by the seat's clock, however young the tile.
    expect(tileWait({ ...other, stale: true })).toBe('lost');
    expect(tileWait({ ...other, lost: true }), 'by the tile\'s own clock too').toBe('lost');
    // A picture on the tile, or no word that the video is on: not this.
    expect(tileWait({ ...other, live: true, stale: true })).toBeNull();
    expect(tileWait({ ...other, told: false, stale: true })).toBeNull();
    // Mine: my face until my camera's first picture.
    expect(tileWait({ ...other, me: true, flowing: true })).toBe('waiting');
  });

  it('a crossed microphone for mine when off, for another\'s by its word; never from its m-line of sound', () => {
    expect(seatMuted(seat(1, { me: true }), room({ muted: true }))).toBe(true);
    expect(seatMuted(seat(1, { me: true }), room())).toBe(false);
    // `audio` false is a track not come yet, not a microphone off.
    expect(seatMuted(seat(2, { audio: false }), room())).toBe(false);
    expect(seatMuted(seat(2), room({ muted: true })), 'my mute is not theirs').toBe(false);
    // Another's by its word of state; nothing said (an older client) is no microphone off.
    expect(seatMuted(seat(2, { mic: false }), room())).toBe(true);
    expect(seatMuted(seat(2, { mic: true }), room({ muted: true }))).toBe(false);
    expect(seatMuted(seat(2, { verified: false, mic: false }), room())).toBe(false);
  });
});

describe('the strip of a group', () => {
  it('says which call is on, the same whatever the clock', () => {
    expect(bannerKey(true, 'video')).toBe('msg_gcall_banner_mine');
    expect(bannerKey(false, 'video')).toBe('msg_gcall_banner_video');
    expect(bannerKey(false, 'audio')).toBe('msg_gcall_banner');
    expect(bannerKey(false, undefined)).toBe('msg_gcall_banner');
  });
});

describe('my own tile', () => {
  it('asks the runtime for my frames by a mid no seat of the node can have', () => {
    // An SDP mid is a token: `@` is not among its characters.
    expect(MY_VIDEO_MID).toMatch(/[^A-Za-z0-9!#$%&'*+\-.^_`|~]/);
  });

  it('is mirrored as a face is, not as a screen or the world of a back camera', () => {
    expect(mirrorsMine(room(), false)).toBe(true);
    expect(mirrorsMine(room({ camera: 'front' }), false)).toBe(true);
    expect(mirrorsMine(room({ camera: '/dev/video0' }), false)).toBe(true);
    expect(mirrorsMine(room({ camera: 'back' }), false)).toBe(false);
    expect(mirrorsMine(room(), true)).toBe(false);
  });
});

describe('the words of a camera that failed', () => {
  it('tell a camera that would not open from one that is not there', () => {
    expect(callErrorText({ code: 'other', message: 'camera busy' }, tr)).toBe('msg_call_err_camera');
    expect(callErrorText('the camera is not allowed', tr)).toBe('msg_call_err_camera_denied');
    expect(callErrorText('call bridge: the microphone is not allowed', tr)).toBe('msg_call_err_mic_denied');
    expect(callErrorText('no camera', tr)).toBe('msg_call_err_no_camera');
  });
});

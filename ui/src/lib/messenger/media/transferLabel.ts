// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What a transfer shows under its file, in words: the first line says what
// it is doing, the second how far it is. And what can be done with it now.

import { countKey, localeTag, type Locale } from '$lib/core/i18n';
import type { MessengerTransferProgress } from '../api';
import type { messengerTranslations } from '../i18n';
import { bytes, duration, eta, percent, rate } from '../shared/format';
import { mediaErrorText, type MediaErrorKey } from './errors';

export type TransferKey = Extract<keyof typeof messengerTranslations.en, `msg_xfer_${string}`> | MediaErrorKey | 'msg_media_gone';
export type Translate = (key: TransferKey, vars?: Record<string, string>) => string;

export interface Words {
  t: Translate;
  locale: Locale;
  /** Now, unix ms: the countdown to the next attempt. */
  now: number;
}

export interface TransferLines {
  line1: string;
  line2: string;
}

/**
 * The fields of a transfer its words are made of. `prepared`: parts of a
 * thousand of the preparing stage, while a video is compressed (`null` for
 * a photo and before its first word).
 */
export type TransferState = Pick<
  MessengerTransferProgress,
  | 'direction' | 'status' | 'stage' | 'done_bytes' | 'total_bytes' | 'chunks_done' | 'chunks_total'
  | 'rate_bps' | 'eta_secs' | 'retry_at_ms' | 'failure_reason'
> & { prepared?: number | null };

/** How far a video's compression went, whole percent rounded down; `null` when nothing tells it (a photo, not yet). */
export function compressed(p: Pick<TransferState, 'stage' | 'prepared'> | null): number | null {
  if (!p || p.stage !== 'preparing' || typeof p.prepared !== 'number' || !Number.isFinite(p.prepared)) return null;
  return Math.max(0, Math.min(100, Math.floor(p.prepared / 10)));
}

/** How far the transfer went, in percent: its compression while a video is compressed, else its bytes. */
export function progressPercent(p: TransferState | null): number {
  if (!p) return 0;
  return compressed(p) ?? percent(p.done_bytes, p.total_bytes);
}

/** Whole seconds until the next attempt; 0 when it is due or unknown. */
export function secondsLeft(retryAtMs: number | null, now: number): number {
  return retryAtMs ? Math.max(0, Math.ceil((retryAtMs - now) / 1000)) : 0;
}

/** The reasons of a wait that mean the connection is lost. */
const OFFLINE = new Set(['err.network', 'err.timeout']);

/**
 * The two lines of a transfer. "Part i of n" while a part moves names the
 * one in progress; elsewhere the count is of the parts done.
 */
export function transferLines(p: TransferState, w: Words): TransferLines {
  const { t } = w;
  const lang = localeTag(w.locale);
  const i = String(p.chunks_done);
  const n = String(p.chunks_total);
  /** The part in progress, counted from 1. */
  const at = String(Math.min(p.chunks_done + 1, p.chunks_total));
  const parts = p.chunks_total > 0;
  const size = bytes(p.total_bytes, lang);
  const amount = t('msg_xfer_bytes', { done: bytes(p.done_bytes, lang), total: size });
  const moving = [amount, rate(p.rate_bps, lang), eta(p.eta_secs, lang)].filter(Boolean).join(' · ');
  const counted = (key: 'msg_xfer_paused' | 'msg_xfer_uploaded' | 'msg_xfer_downloaded') =>
    t(countKey(key, p.chunks_total, w.locale) as TransferKey, { i, n });
  /** How far it got: in parts when they are known. */
  const sofar = parts ? counted(p.direction === 'up' ? 'msg_xfer_uploaded' : 'msg_xfer_downloaded') : amount;

  switch (p.status) {
    // A photo being made smaller is still queued: its stage tells it.
    case 'queued':
      if (p.stage !== 'preparing') return { line1: t('msg_xfer_queued'), line2: size };
      break;
    case 'paused':
      // Nothing of it went yet: «0 Б из 57 МБ» would say the size of the source, which a video or a photo made
      // smaller never sends (seen on a video paused while it was compressed).
      return { line1: parts ? counted('msg_xfer_paused') : t('msg_xfer_paused_short'), line2: p.direction === 'up' && p.done_bytes === 0 ? '' : amount };
    case 'waiting_retry': {
      const left = secondsLeft(p.retry_at_ms, w.now);
      const time = duration(left, 'second', lang);
      // Only a lost connection is told as one; a busy or failing server is not.
      const offline = !p.failure_reason || OFFLINE.has(p.failure_reason);
      const line1 = offline
        ? (left > 0 ? t('msg_xfer_waiting', { time }) : t('msg_xfer_waiting_now'))
        : (left > 0 ? t('msg_xfer_retry_in', { time }) : t('msg_xfer_retrying'));
      return { line1, line2: sofar };
    }
    case 'failed':
      return { line1: mediaErrorText(p.failure_reason || 'err.unknown', t), line2: sofar };
    case 'cancelled':
      return { line1: t('msg_xfer_cancelled'), line2: size };
    case 'done':
      return { line1: '', line2: size };
    // An end like done: nothing moves, nothing to retry.
    case 'gone':
      return { line1: t('msg_media_gone'), line2: size };
  }

  switch (p.stage) {
    case 'queued':
      return { line1: t('msg_xfer_queued'), line2: size };
    case 'preparing': {
      const n = compressed(p);
      // A video being compressed: the size of its source is not the size that goes.
      return n === null ? { line1: t('msg_xfer_preparing'), line2: size } : { line1: t('msg_xfer_compressing', { n: String(n) }), line2: '' };
    }
    case 'checking':
      return {
        line1: t(p.direction === 'up' ? 'msg_xfer_checking' : 'msg_xfer_checking_down'),
        line2: parts ? t('msg_xfer_of', { i, n }) : '',
      };
    case 'uploading':
      return { line1: parts ? t('msg_xfer_uploading', { i: at, n }) : t('msg_xfer_uploading_short'), line2: moving };
    case 'downloading':
      return { line1: parts ? t('msg_xfer_downloading', { i: at, n }) : t('msg_xfer_downloading_short'), line2: moving };
    case 'publishing':
      return { line1: t('msg_xfer_publishing'), line2: size };
    case 'assembling':
      return { line1: t('msg_xfer_assembling', { i, n }), line2: size };
    case 'verifying':
      return { line1: t('msg_xfer_verifying'), line2: size };
  }
  return { line1: '', line2: size };
}

/**
 * The one line a file in a message has: how much and how fast while it moves,
 * else what stops it. The parts and the stage stay in the list of transfers.
 */
export function oneLine(p: TransferState | null, l: TransferLines, w: Words): string {
  if (!p) return l.line1;
  if (p.status === 'paused') return [w.t('msg_xfer_paused_short'), l.line2].filter(Boolean).join(' · ');
  if (p.status === 'running' && (p.stage === 'uploading' || p.stage === 'downloading')) return l.line2 || l.line1;
  return l.line1 || l.line2;
}

/** A file of a message that is not on this device: its size, and its parts when the message lists them. */
export function remoteLines(size: number, chunks: number | undefined, w: Words): TransferLines {
  const s = bytes(size, localeTag(w.locale));
  if (!chunks) return { line1: s, line2: '' };
  return { line1: w.t(countKey('msg_xfer_parts', chunks, w.locale) as TransferKey, { size: s, n: String(chunks) }), line2: '' };
}

/** The few characters under the ring of a picture: how far, that it is made smaller, or how long until the next attempt. */
export function shortLine(p: TransferState | null, size: number, w: Words): string {
  const lang = localeTag(w.locale);
  if (!p) return bytes(size, lang);
  if (p.status === 'failed' || p.status === 'done' || p.status === 'cancelled' || p.status === 'gone') return '';
  if (p.status === 'waiting_retry') {
    const left = secondsLeft(p.retry_at_ms, w.now);
    return left > 0 ? duration(left, 'second', lang) : '…';
  }
  if (p.status === 'running' || p.status === 'queued') {
    const n = compressed(p);
    if (n !== null) return w.t('msg_xfer_compressing', { n: String(n) });
    // A photo being made smaller: the size of its source is not what is sent (seen as «16 МБ» over a photo that left as 227 КБ).
    if (p.stage === 'preparing') return w.t('msg_xfer_compress');
  }
  if (p.status === 'queued' || p.stage === 'queued' || p.stage === 'preparing') return bytes(p.total_bytes || size, lang);
  return `${percent(p.done_bytes, p.total_bytes)}%`;
}

export type TransferAction = 'pause' | 'resume' | 'retry_now' | 'retry' | 'retry_download' | 'download' | 'cancel';

/**
 * What can be done with a transfer, the main action first. `null`: the file
 * is elsewhere and nothing fetches it. Publishing is a moment: nothing then.
 */
export function transferActions(p: Pick<TransferState, 'status' | 'stage' | 'direction'> | null): TransferAction[] {
  if (!p) return ['download'];
  switch (p.status) {
    case 'queued':
    case 'running':
      return p.stage === 'publishing' ? [] : ['pause', 'cancel'];
    case 'paused':
      return ['resume', 'cancel'];
    case 'waiting_retry':
      return ['retry_now', 'cancel'];
    case 'failed':
      // A download that keeps failing can be let go: cancelled, it waits for a Download.
      return p.direction === 'up' ? ['retry', 'cancel'] : ['retry_download', 'cancel'];
    default:
      return [];
  }
}

/** A transfer that is over: its entry is dropped soon after, and nothing lists or counts it. `gone`: the file is no longer on the server. */
export function finished(p: Pick<TransferState, 'status'>): boolean {
  return p.status === 'done' || p.status === 'cancelled' || p.status === 'gone';
}

export interface TransferCounts {
  up: number;
  down: number;
  failed: number;
  /** What "retry all" takes up: failed, waiting for its next attempt, or paused by the closing of the app. */
  retriable: number;
}

/** How many of the transfers go up, come down, failed; the finished ones are not counted. */
export function countTransfers(list: Pick<TransferState, 'status' | 'direction' | 'failure_reason'>[]): TransferCounts {
  const c: TransferCounts = { up: 0, down: 0, failed: 0, retriable: 0 };
  for (const p of list) {
    if (finished(p)) continue;
    if (p.status === 'failed') c.failed++;
    else c[p.direction]++;
    if (retriable(p)) c.retriable++;
  }
  return c;
}

/** Whether "retry all" takes the transfer up: failed, waiting for its next attempt, or paused by the closing of the app; never a pause the user made. */
export function retriable(p: Pick<TransferState, 'status' | 'failure_reason'>): boolean {
  return p.status === 'failed' || p.status === 'waiting_retry' || (p.status === 'paused' && p.failure_reason === 'err.interrupted');
}

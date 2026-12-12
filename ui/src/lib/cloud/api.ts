// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Commands of the Cloud module (internal/vcloud-plan.md 2.2, 4.3-4.6): the
// account of Veydan Cloud on this device, its activation, a key, the
// deletion of the account.

import { call, mockCommand } from '$lib/core/api';
import { formatError } from '$lib/core/utils';

/** The state of an account (services/cloud/spec/cloud-api.md 2.4). */
export type CloudAccountState = 'free' | 'paid' | 'grace' | 'suspended';

/** Usage as the account reports it (cloud-api.md 4.3). */
export interface CloudAccountUsage {
  as_of: number | null;
  vault: { files_bytes: number; text_bytes: number } | null;
  media: { upload_today_bytes: number; storage_bytes: number } | null;
}

/** The numbers of the recovery config (cloud-api.md 4.3). */
export interface CloudRecoveryInfo {
  configured: boolean;
  k: number | null;
  n: number | null;
  generation: number | null;
  /** The deal recorded with the config (vcloud 0.4.2); absent from an older vcloud. */
  deal?: string;
}

/** The plan that starts when the current one ends (cloud-api.md 4.3 `next`). */
export interface CloudNextPlan {
  plan: string;
  since: number;
  until: number | null;
}

/**
 * How long the account keeps the files of its chats on the servers, counted
 * from the last download: `days` applies now, `chosen` is the account's own
 * choice (null: the plan's applies), `steps` what it may choose (sorted,
 * holding `plan_days`), `max` the cap of the plan.
 */
export interface CloudRetention {
  days: number;
  chosen: number | null;
  plan_days: number;
  min: number;
  max: number;
  steps: number[];
}

/** `GET /cloud/v1/account` (cloud-api.md 4.3); `subscription` only after a key (4.2). */
export interface CloudAccount {
  npub: string;
  state: CloudAccountState;
  plan: string;
  until: number | null;
  grace_until?: number | null;
  /** A plan bought while another runs, from the day that one ends (cloud-api.md 4.3). */
  next?: CloudNextPlan | null;
  /** The effective limits by the keys of the contract (`vault.files_bytes`, …). */
  limits?: Record<string, number>;
  usage?: CloudAccountUsage | null;
  recovery?: CloudRecoveryInfo | null;
  /** None from an older server: the page shows no choice. */
  retention?: CloudRetention | null;
  last_seen_at?: number | null;
  server_time?: number | null;
  subscription?: { plan: string; since: number; until: number | null; source: string } | null;
}

/** What this device keeps of the account (the box `cloud` of the lock). */
export interface CloudKeptAccount {
  npub: string;
  state: CloudAccountState;
  plan: string;
  until: number | null;
  grace_until: number | null;
  limits: Record<string, number>;
  usage: CloudAccountUsage | null;
  last_seen_at: number | null;
  /** When this device last heard the account from the server. */
  refreshed_at: number;
  /** Whether trusted people are configured (`recovery.configured`); absent in a kept account of before. */
  trusted?: boolean | null;
}

/** A price of a plan (cloud-api.md 4.5): the amount in the minor units of the currency, for `period_days`. */
export interface CloudPlanPrice {
  currency: string;
  amount_minor: number;
  period_days: number;
}

/** A plan a person can choose (cloud-api.md 4.5): its effective limits and what it costs. */
export interface CloudPlanOffer {
  id: string;
  name: string;
  /** The plan every account starts with. */
  free: boolean;
  period_days: number;
  sort: number;
  /** The same keys and numbers an account of the plan carries (`vault.files_bytes`, …). */
  limits: Record<string, number>;
  prices: CloudPlanPrice[];
}

/** `GET /cloud/v1/plans` (cloud-api.md 4.5): the plans on offer, in the order of the owner. */
export interface CloudPlans {
  plans: CloudPlanOffer[];
  server_time?: number | null;
}

/** Whose servers the messenger uses; Veydan Cloud is only with `veydan`. */
export type CloudServers = 'none' | 'unchosen' | 'own' | 'veydan';

export type CloudPhase = 'idle' | 'asking' | 'solving' | 'activating' | 'done' | 'failed';

/** Where an activation of the free plan is (event `cloud://activation`). */
export interface CloudActivation {
  phase: CloudPhase;
  attempts: number;
  /** About how many attempts the work takes: 2^d. */
  expected: number;
  error: CloudError | null;
}

/** The answer of `cloud_status`. */
export interface CloudStatus {
  /** A host of Veydan Cloud answered for the identity (with an account or without). */
  configured: boolean;
  account: CloudAccount | null;
  plan: string | null;
  servers?: CloudServers;
  /** What this device keeps, shown when the server did not answer. */
  kept?: CloudKeptAccount | null;
  /** Why the server did not answer. */
  error?: CloudError | null;
  activation?: CloudActivation;
}

/** The answer of `cloud_delete_account`, and the payload of `cloud://account-deleted`. */
export interface CloudDeleteReceipt {
  deleted_at: number;
  /** The number for the stores: 12 Crockford characters in three groups of four, 14 with the dashes (`7K2M-ABCD-EFGH`). */
  receipt: string;
  shares_revoked: number;
  /** Learnt from the card of the bot: another device deleted it. */
  from_card: boolean;
}

/** The answer of `cloud_limits`: the plan and limits kept on this device. */
export interface CloudLimits {
  plan: string | null;
  state: CloudAccountState | null;
  until: number | null;
  limits: Record<string, number>;
  refreshed_at: number | null;
}

/**
 * What a command of the module fails with (cloud-api.md §12): `code` is a
 * word of section 9 (`not_activated`, `auth_expired`, `suspended`, …), of
 * the client (`transport`, `no_host`, …) or of the module (`lock_wrong`);
 * a screen branches on it alone, `message` is for a person.
 */
export interface CloudError {
  code: string;
  message: string;
  request_id: string | null;
}

/** Whether a rejection of a command is a `CloudError`. */
export function isCloudError(e: unknown): e is CloudError {
  return (
    typeof e === 'object' &&
    e !== null &&
    typeof (e as CloudError).code === 'string' &&
    typeof (e as CloudError).message === 'string'
  );
}

/** The storage of the vault an escrow or a link names is not within reach of this device (cloud-recovery.md §7). */
export const VAULT_UNREACHABLE = 'vault_unreachable';

/**
 * Veydan Cloud was not reached on the way (`no_host`, `transport`): nothing is
 * gone and nothing was refused, the same step goes again once the device is
 * online. Never the words of a storage out of reach (QA 2026-12-10, F5).
 */
export const OFFLINE_CODES: readonly string[] = ['no_host', 'transport'];

/**
 * Any rejection as a `CloudError`. An error of the app that carries its
 * code alone (`AppError`: `secrets_unread`, `vault_locked`, …) keeps the
 * code, with the words the core has for it or the code itself as its
 * message — never «[object Object]»; anything else keeps its text under
 * `code` `unknown`.
 */
export function asCloudError(e: unknown): CloudError {
  if (isCloudError(e)) return { code: e.code, message: e.message, request_id: e.request_id ?? null };
  if (typeof e === 'object' && e !== null && typeof (e as { code?: unknown }).code === 'string') {
    return { code: (e as { code: string }).code, message: formatError(e), request_id: null };
  }
  return { code: 'unknown', message: e instanceof Error ? e.message : String(e), request_id: null };
}

/** The event of the progress of an activation, with a `CloudActivation`. */
export const ACTIVATION_EVENT = 'cloud://activation';
/** The event of an account gone, with a `CloudDeleteReceipt`. */
export const DELETED_EVENT = 'cloud://account-deleted';

/** What the deletion of the account sends (vcloud-plan.md 4.6). */
export interface CloudDeleteRequest {
  /** The word DELETE as typed. */
  confirm: string;
  /** The secret of the lock, when one is set. */
  lockSecret: string | null;
  /** Ask the trusted people to drop their shares first. */
  revokeShares: boolean;
}

/**
 * The Recovery Key as `cloud_recovery_key_show_once` and `…_reissue` show it. The words are
 * prepared, not in force yet: the old ones stand until `cloud_recovery_key_confirm`, and asked
 * again before it the same words come.
 */
export interface CloudRecoveryKeyIssued {
  /** The 12 words, one space between. */
  words: string;
  generation: number;
  /** The trusted people of this device went stale in this reissue, and why (round 11); absent otherwise. */
  trustees_stale?: CloudStaleReason;
  /** Names these very words: `cloud_recovery_key_confirm` and `…_cancel` act on the words of this token alone. */
  token: string;
}

/** `lock_words` of `cloud_recovery_status`. */
export type CloudLockWords = 'no_lock' | 'under' | 'none' | 'other' | 'unknown';
/**
 * `lock_words_wait` of `cloud_recovery_status`. `not_confirmed`: the account does not confirm yet that the words of this
 * device are its words in force (the app looks again by itself). `other_escrow`: another set of words of the account
 * is kept beside them, and only new words make one set again (row 168).
 */
export type CloudLockWordsWait = 'no_key_here' | 'words_wait' | 'not_confirmed' | 'other_escrow' | 'offline';

/** The answer of `cloud_recovery_status`: what this device knows of the Recovery Key. */
export interface CloudRecoveryKeyStatus {
  /** A key of the cloud is issued on this device and the escrow is written. */
  issued: boolean;
  generation: number;
  /** Unix seconds of the last write of the escrow by this device: not when the words were issued. */
  escrow_written_at: number | null;
  /**
   * Unix seconds of the issue of the words in force, when this device issued them: the date «issued» names. Null
   * where it did not (a restore, a link, words of another device or of a build before it): no date is said then.
   * Absent from an older backend.
   */
  words_issued_at?: number | null;
  /** The recovery wrap of the lock: 1 a code, 2 the words, null without. */
  lock_recovery_version: 1 | 2 | null;
  /**
   * Whether the words of the account open the lock of this device: `no_lock`; `under` they do; `none` the lock has
   * no second wrap yet (`lock_words_wait` says what the app waits for); `other` the lock is under other words than
   * those in force (the way on is new words, `cloud_recovery_key_reissue`); `unknown` this device cannot tell.
   * Absent from an older backend.
   */
  lock_words?: CloudLockWords;
  /** With `lock_words: none`, why the wrap is not written, when known. */
  lock_words_wait?: CloudLockWordsWait | null;
  /**
   * The escrow of the words in force carried the secret of the account while shares of the words are, or may be,
   * with trusted people: new words «for the trusted people» are needed before people are set up (D25). Not an alarm:
   * shown on entering the settings of the trusted people only.
   */
  shares_need_reissue?: boolean;
  /** An escrow with the secret stood under the words in force while shares of them are, or were, out. */
  escrow_exposed_to_shares?: boolean;
  /** What stands at the address of the words does not open with them and this device may not write over it. */
  escrow_unreadable?: boolean;
  /** Why this device writes the escrow without the secret it holds: `shares`, `answers`, `shares_unknown`, `set_before_protection`. */
  escrow_pq_withheld?: string | null;
  /**
   * Why new words issued now would carry no secret either, by the rule of the reissue (`shares`: trusted people in place
   * of whom someone has no key record here, so their parts would leave without it again). Absent from an older backend.
   */
  new_words_withheld?: string | null;
  /** This device is to be confirmed: it writes no escrow until it is. */
  escrow_blocked?: boolean;
  /** New words were shown here and are not in force yet: the old ones (or none) still are. */
  words_prepared: boolean;
  /** While `words_prepared`: the token of those words, sent as `again` with the call that shows them once more. Absent from an older backend. */
  words_token?: string | null;
  /** The person confirmed them (`cloud_recovery_key_confirm`) and the app is still putting them in force; false while they wait for that word. */
  words_confirmed: boolean;
  /**
   * While `words_confirmed`: the code the last try to put them in force ended with. `shares_not_acked` or a word
   * of the network finishes by itself; `reissue_secret_needed`, `recovery_reissue_first`, `pq_needs_confirm` and
   * `escrow_full` need the person, and so does `reissue_confirm_again` (the words are shown and confirmed once
   * more). Absent after a try that has not failed.
   */
  words_confirmed_stuck?: string | null;
  /** Unix seconds since when the tries of this confirmation end with `words_confirmed_stuck`: what «finishes by itself» for longer than a day needs the person. */
  words_confirmed_stuck_since?: number | null;
  /**
   * Unix seconds of the first try that ended because the trusted people did not answer (`shares_not_acked`), and of
   * the latest one. Kept through tries that ended on the network; absent once the people answered or were turned
   * off. A day or more apart: the row says that the people do not answer (`peopleSilent`).
   */
  words_confirmed_people_since?: number | null;
  words_confirmed_people_last?: number | null;
  /**
   * While `words_confirmed`: the copy for recovery of these words took the place of every other one of the account
   * (or the request that does so left): the old words may open nothing any more, `cloud_recovery_key_cancel` is
   * refused with `reissue_pending`, and only the lock is left to follow. Absent from an older backend.
   */
  words_final?: boolean;
  /**
   * This device learnt that its words were replaced on another device: it keeps no copy for recovery of them any
   * more, and a reissue is refused with `issued_elsewhere` unless sent `anyway`. Absent from an older backend.
   */
  replaced_elsewhere?: boolean;
  /**
   * No key of the words on this device, and another device of the account says in its card in the sync vault that it
   * wrote the escrow of the twelve words: the account has words, issued on another device (F2 of the QA of
   * 2026-12-10). Absent from an older backend.
   */
  words_elsewhere?: boolean;
}

/** The answer of `cloud_recovery_key_confirm`: the words shown are in force. */
export interface CloudRecoveryKeyConfirmed {
  generation: number;
  /** As in `CloudRecoveryKeyIssued`, found at the confirmation. */
  trustees_stale?: CloudStaleReason;
}

/** Where a restore from the 12 words stands (event `cloud://restore`). */
export type CloudRestorePhase = 'reading' | 'opening' | 'vault' | 'key_row' | 'lock' | 'identity' | 'done';

/** The event of the progress of a restore, with `{ phase: CloudRestorePhase }`. */
export const RESTORE_EVENT = 'cloud://restore';

/** The status of the vault, told when a look of the module ends and while a re-creation goes on (`vault::EVENT_VAULT`). */
export const VAULT_EVENT = 'cloud://vault';

/** The answer of `cloud_restore_with_words` (cloud-recovery.md §7). */
export interface CloudRestored {
  /** The owner, 64 hex. */
  npub: string;
  /** `kept`: the lock of the account took the new password; `opened`: it opened with the one the person remembered, which stays; `reinstalled`: set up anew; `no_lock`. */
  lock: 'kept' | 'opened' | 'reinstalled' | 'no_lock';
  /** Whether the vault of sync was joined; false when the person went on without a storage out of reach. */
  vault_joined: boolean;
  /**
   * The storage of the account holds another vault than the 12 words name, or none (`vault_absent`): the restore went
   * on without it, and the device joins what the storage holds as a fresh sign-in does. Absent from an older backend.
   */
  vault_absent?: boolean;
  k: number;
  n: number;
  generation: number;
  /** After `reinstalled`: whether the copy was written again with the key in use; `false` asks the user to repeat it. */
  escrow_refreshed: boolean | null;
}

/** The secret of the lock a restore takes: a new one, the one the lock has (`old`), or none (empty) for an account without a lock. */
export interface CloudRestoreSecret {
  password: string;
  kind: 'pin' | 'password';
  hint: string | null;
  old: boolean;
}

/** No secret: an account without a lock. */
export const NO_SECRET: CloudRestoreSecret = { password: '', kind: 'pin', hint: null, old: false };

/** What the escrow says before anything is written (`cloud_restore_peek`, `cloud_recover_peek`). */
export interface CloudPeeked {
  /** The account has an app lock: its secret, or a new one, is asked. */
  lock: boolean;
}

/** Why the vault is not closed against whoever computes the nsec later (cloud-recovery.md 14.6). */
export type CloudVaultExposed = 'passphrase_v1' | 'rewrapped_only' | 'escrow_shares' | 'pq_reset' | 'origin_unverified';

/** Where a re-creation of the vault stands (14.5); `none` when this device runs none and another one does (`elsewhere`). */
export type CloudVaultMoveStage = 'made' | 'carrying' | 'switched' | 'deleting' | 'deleted' | 'ended' | 'none';

/**
 * What a pass of a re-creation does on this device now (14.6, `move.step`): `checking` while a start reads the vault (no
 * course yet, `stage = none`), then `preparing`, `copying` (`done` grows with each object), `verifying` (the copy is read
 * and compared), `switching`. None between the passes.
 */
export type CloudVaultMoveStep = 'checking' | 'preparing' | 'copying' | 'verifying' | 'switching';

/** Why a re-creation waits; it goes on by itself, or by a new start, once the reason is gone. */
export type CloudVaultMovePause =
  | 'quota'
  | 'read_only'
  | 'offline'
  | 'locked'
  | 'no_identity'
  | 'key_unreadable'
  | 'log_broken'
  | 'not_holder'
  | 'elsewhere'
  | 'not_verified'
  | 'escrow_behind'
  | 'escrow_refused'
  | 'not_converging'
  | 'old_in_use'
  | 'successor_closed'
  | 'keys_lost';

/** What lifts a pause that does not go by itself (14.6): `cancel` with `not_converging`, with `not_holder` before the switch and with `keys_lost` at any stage; `confirm_device` with `successor_closed` on a device that does not hold the secret the relays name now (none on the holder: only leaving the sync ends it). */
export type CloudVaultMoveWayOut = 'recovery_key_reissue' | 'cancel' | 'confirm_device';

/** Why a course ended on this device (`stage = ended`); dismissed by `vaultMoveCancel()`. */
export type CloudVaultMoveEnded = 'left' | 'not_cloud' | 'superseded';

/** The warning of the sync settings: the vault of a protected account is not closed. */
export type CloudVaultWarning = 'vault_v1' | 'vault_rewrapped' | 'vault_exposed';

/**
 * What lifts the warning: make the vault anew; issue the twelve words anew first (shares of those in force are, or may
 * be, out); the same, on the device that keeps the words (`reissue_words_elsewhere`: this one keeps none, or knows
 * nothing of their shares, and issues nothing here); confirm this device first (it holds no secret of the account).
 * None: nothing this device can do now (a re-creation runs, it is not the holder now, or its own storage).
 */
export type CloudVaultRemedy = 'recreate' | 'reissue_words' | 'reissue_words_elsewhere' | 'confirm_device';

/** Why the vault does not open on this device (14.6); other words may come from a newer backend. */
export type CloudVaultWhyNot =
  | 'needs_confirm'
  | 'other_secret'
  | 'newer'
  | 'unreachable'
  | 'downgraded'
  | 'moved'
  | 'rolled_back'
  | 'started_anew'
  | (string & {});

/** `move` of the vault status: the re-creation this device runs, or that another one does (`elsewhere`). */
export interface CloudVaultMove {
  stage: CloudVaultMoveStage;
  /** What the pass does here now; absent between the passes. */
  step?: CloudVaultMoveStep | null;
  /**
   * Objects and log files carried, counted as each is written; `total`: about how many the old vault holds, listed
   * before the first round copies anything, never below `done`, 0 while none is known — no promise (the old vault still
   * grows).
   */
  done: number;
  total: number;
  paused: CloudVaultMovePause | null;
  /** A catalogue of a re-creation of another device is on the server. */
  elsewhere: boolean;
  /** When the old vault is deleted, unix seconds; after the switch. */
  delete_at: number | null;
  way_out?: CloudVaultMoveWayOut | null;
  ended?: CloudVaultMoveEnded | null;
  /** The reasons of the check, with `not_verified` and `not_converging`; what refused the write of the escrow, with `escrow_refused` (no `way_out`: new words do not mend it). */
  why?: string | null;
}

/** The answer of `cloud_vault_status`, `cloud_vault_move_start` and `cloud_vault_move_cancel` (14.6). */
export interface CloudVaultStatus {
  storage: 'none' | 'cloud' | 'own';
  vault: 'none' | 'own' | 'v1' | 'rewrapped' | 'v2' | 'unknown';
  opens: boolean;
  why_not: CloudVaultWhyNot | null;
  /** The vault is closed against whoever computes the nsec later. */
  closed: boolean;
  exposed: CloudVaultExposed[];
  generation: number;
  since: number;
  move: CloudVaultMove | null;
  /** The vault before a re-creation is still on the server. */
  old_left: boolean;
  /** The server counts a vault in a catalogue: a re-creation may start. */
  server_ready: boolean;
  /** The warning of the sync settings: the vault of a protected account is not closed (offer to make it anew). */
  warning?: CloudVaultWarning | null;
  remedy?: CloudVaultRemedy | null;
  /** Joined under the passphrase of before while the relays were silent (14.2). */
  pq_unverified?: boolean;
  /** With `why_not = downgraded`: the sha256 of the manifest refused, for `accept_v1`. */
  refused_manifest?: string | null;
  /** An escrow of the twelve words was read as written over by an app of an older build, which names the vault before a re-creation (14.3): that vault is not deleted (`move.paused = escrow_behind`) until the words are issued anew or `cloud_vault_old_build_gone` is called. */
  escrow_old_build?: boolean;
  /** A vault of the first kind (v1) waits for a copy of the key outside this device before it is locked under that key. */
  rewrap_waits_copy?: boolean;
  /** A vault started anew (14.13): this device's start, another device's (`elsewhere`), or whether a start is offered. */
  anew?: CloudAnew | null;
  /**
   * Kinds of records this device knows the vault keeps and this app does not (14.3, «Кто начинает»): a re-encryption
   * started here is refused, so none is offered (`remedy`). Absent when none is known.
   */
  types_unknown?: string[];
  /**
   * The first of four steps not done yet, for trusted people set up on this device whose set stands in the way of the
   * vault (№12 of the review of 2026-12-12): 1 — turn them off (words issued anew here would go to them again), 2 —
   * issue a new seed phrase, 3 — re-encrypt the vault, 4 — add the trusted people again. Absent: no steps.
   */
  trusted_step?: number;
  /**
   * With `reissue_words_elsewhere`: a new seed phrase issued here, where the device that keeps it is gone, lets this
   * device re-encrypt the vault next — nothing else stops the start (№13 of the review of 2026-12-12). Absent: false.
   */
  reissue_here?: boolean;
}

/** Where a start anew stands (`anew.stage`). */
export type CloudAnewStage = 'none' | 'made' | 'switched' | 'deleting' | 'elsewhere';

/** What «delete the old vault anyway» may lose (`way_out.may_lose`). */
export type CloudMayLose = 'rows_not_pulled' | 'files_not_downloaded';

/** A device that left its mark in the old vault. `name` is empty today; `at` 0 means the mark did not read. */
export interface CloudAnewMark {
  device: string;
  at: number;
  name?: string | null;
}

/** What the screen of «delete the old vault anyway» shows (14.13); `read_at` is sent back as `readAt`. */
export interface CloudAnewWayOut {
  word: string;
  marks: CloudAnewMark[];
  written_after: boolean;
  may_lose: CloudMayLose[];
  read_at: number;
}

/** `anew` of the vault status (cloud-recovery.md 14.6, 14.13). */
export interface CloudAnew {
  stage: CloudAnewStage;
  /** A start is offered: every fact was read now and none stands against it. */
  offered?: boolean;
  /** Why it is not offered: an `anew_*` or `vault_*` word. */
  why_not?: string | null;
  /** The sha256 of the manifest that would be replaced: the `manifest` of the command. */
  manifest?: string | null;
  /** `stands`: an escrow of the 12 words is on the server and the start needs `wordsLost`. */
  escrow?: 'none' | 'stands' | null;
  watch_until?: number | null;
  last_write_at?: number | null;
  /** When the start was made, unix seconds. */
  at?: number;
  /** When the old vault is deleted; with `elsewhere`, until when the start is taken back. */
  delete_at?: number;
  old_left?: boolean;
  /** Why the course waits: a word of the move's pauses (`old_in_use` among them). */
  paused?: CloudVaultMovePause | null;
  can_undo?: boolean;
  way_out?: CloudAnewWayOut | null;
}

export const cloudApi = {
  status: () => call<CloudStatus>('cloud_status'),
  /** Where the sync vault stands: closed or why not, and its re-creation. */
  vaultStatus: () => call<CloudVaultStatus>('cloud_vault_status'),
  /** Makes the vault anew under the secret of the account (14.5); refusals are `vault_*` codes. */
  vaultMoveStart: () => call<CloudVaultStatus>('cloud_vault_move_start'),
  /** The person's word that the device of an older build (`escrow_old_build`) is updated or gone; answers the status (14.3). */
  vaultOldBuildGone: () => call<CloudVaultStatus>('cloud_vault_old_build_gone'),
  /** Cancels the re-creation of this device before its switch, or with `elsewhere` takes away the one another device left. */
  vaultMoveCancel: (elsewhere = false) => call<CloudVaultStatus>('cloud_vault_move_cancel', { elsewhere }),
  /**
   * Starts the vault anew where nothing opens it (14.13). `manifest`: `anew.manifest` of the status shown;
   * `noOtherDevice`: the person's word that no device of theirs that syncs is left; `wordsLost`: their word that the
   * 12 words are lost, asked for when `anew.escrow` is `stands`.
   */
  vaultStartAnew: (manifest: string, noOtherDevice: boolean, wordsLost = false) =>
    call<CloudVaultStatus>('cloud_vault_start_anew', { manifest, noOtherDevice, wordsLost }),
  /** Takes a start anew back on the device that made it, while the old vault lies there. `dropNew`: drop what another device wrote into the new one. */
  vaultStartAnewUndo: (dropNew = false) => call<CloudVaultStatus>('cloud_vault_start_anew_undo', { dropNew }),
  /** Deletes the old vault though a device holds it or something was written there; `readAt` is `way_out.read_at` of the status shown. */
  vaultStartAnewDeleteOld: (readAt: number) => call<CloudVaultStatus>('cloud_vault_start_anew_delete_old', { confirm: true, readAt }),
  recoveryStatus: () => call<CloudRecoveryKeyStatus>('cloud_recovery_status'),
  /**
   * The first setup of recovery: the words are shown and wait for `recoveryKeyConfirm`. `current` is the secret of
   * the lock. `anyway` is the person's word to issue anew, after a refusal `issued_elsewhere` (the key was issued on
   * another device: vcloud says so, or the storage holds a copy this device knows nothing of).
   */
  recoveryKeyShowOnce: (current: string | null, anyway = false, again: string | null = null) =>
    call<CloudRecoveryKeyIssued>('cloud_recovery_key_show_once', { current, anyway, again }),
  /**
   * New words in place of the ones in force: shown, and in force only after `recoveryKeyConfirm`. Refused with
   * `escrow_full` (the storage holds two copies of the account already: another device has words of its own) or
   * `issued_elsewhere` (the words of this device were replaced on another one) until sent `anyway`.
   *
   * `again` (here and in `recoveryKeyShowOnce`): the `words_token` of the status, when the call is «show the words
   * that wait once more». Those very words come back; when they wait no more (they were put in force meanwhile, or
   * given up) the answer is `reissue_not_prepared`, no other words are made, and the screen reads the status again.
   */
  recoveryKeyReissue: (current: string | null, anyway = false, again: string | null = null, forShares = false) =>
    call<CloudRecoveryKeyIssued>('cloud_recovery_key_reissue', { current, anyway, again, forShares }),
  /**
   * The words of `token` are written down: only now they replace the old ones. A confirmation that
   * cannot end at once stays the person's word and is carried on by the app; asked again, it goes on.
   * `reissue_not_prepared`: these are not the words that wait. `reissue_secret_needed`: the lock
   * changed since they were shown — they are shown again with its secret (`current` may carry it).
   */
  recoveryKeyConfirm: (token: string, current: string | null = null) =>
    call<CloudRecoveryKeyConfirmed>('cloud_recovery_key_confirm', { token, current }),
  /** The words not in force yet are given up — those of `token`, or whichever wait; the old ones stay in force. */
  recoveryKeyCancel: (token: string | null = null) => call<void>('cloud_recovery_key_cancel', { token }),
  /**
   * A clean install and the 12 words: the account restored in the order of §7.
   * `withoutVault` is the answer to `vault_unreachable`: the identity and the lock alone.
   */
  /** Before anything is written: the words checked, the device clean, the copy read — whether the account has a lock. */
  restorePeek: (words: string) => call<CloudPeeked>('cloud_restore_peek', { words }),
  restoreWithWords: (words: string, secret: CloudRestoreSecret, withoutVault = false) =>
    call<CloudRestored>('cloud_restore_with_words', { words, ...secret, withoutVault }),
  /** Starts the activation of the free plan; answers at once with where it is. */
  activateFree: () => call<CloudActivation>('cloud_activate_free'),
  redeem: (key: string) => call<CloudAccount>('cloud_redeem', { key }),
  refresh: () => call<CloudAccount | null>('cloud_account_refresh'),
  /** The period the files of the chats are kept: one of `retention.steps`; answers the account as `refresh` does. */
  retentionSet: (days: number) => call<CloudAccount | null>('cloud_retention_set', { days }),
  /** Gives back the period of the plan. */
  retentionReset: () => call<CloudAccount | null>('cloud_retention_reset'),
  limits: () => call<CloudLimits>('cloud_limits'),
  /** The plans on offer; a host that does not know the route fails, and the page shows no choice. */
  plans: () => call<CloudPlans>('cloud_plans'),
  deleteAccount: (r: CloudDeleteRequest) =>
    call<CloudDeleteReceipt>('cloud_delete_account', {
      confirm: r.confirm,
      lockSecret: r.lockSecret,
      revokeShares: r.revokeShares,
    }),
};

export const IDLE_ACTIVATION: CloudActivation = { phase: 'idle', attempts: 0, expected: 0, error: null };

// In a plain browser no host is known: the page shows what it shows on a
// product without the messenger's way to the project.
const noHost: CloudError = { code: 'no_host', message: 'no host of Veydan Cloud is known on this device', request_id: null };
const noStatus = {
  configured: false,
  account: null,
  plan: null,
  servers: 'none',
  kept: null,
  error: noHost,
  activation: IDLE_ACTIVATION,
} satisfies CloudStatus;
mockCommand('cloud_status', () => {
  const mode = mockMode();
  if (!mode) return noStatus;
  mocked ??= mockAccount(mode);
  return { configured: true, account: mocked, plan: mocked.plan, servers: 'veydan', kept: null, error: null, activation: IDLE_ACTIVATION } satisfies CloudStatus;
});
const refuse = () => {
  throw noHost;
};

// `?mock_cloud=1` (or `=suspended`, `=grace`) in a plain browser: an account of the plan "plus" with the
// choice of the retention, so the page can be seen and worked in `make dev`.
const MOCK_STEPS = [3, 7, 14, 30, 90, 180, 365];
function mockAccount(mode: string): CloudAccount {
  const suspended = mode === 'suspended';
  const grace = mode === 'grace';
  return {
    npub: 'ab'.repeat(32),
    state: suspended ? 'suspended' : grace ? 'grace' : 'paid',
    plan: 'plus',
    until: Math.floor(Date.now() / 1000) + 86400 * 120,
    grace_until: grace ? Math.floor(Date.now() / 1000) + 86400 * 7 : null,
    limits: {
      'vault.files_bytes': 5 * 1024 ** 3,
      'vault.text_bytes': 512 * 1024 ** 2,
      'media.retention_days': 90,
      'media.max_file_bytes': 100 * 1024 ** 2,
    },
    usage: { as_of: 1, vault: { files_bytes: 1.4 * 1024 ** 3, text_bytes: 12 * 1024 ** 2 }, media: { upload_today_bytes: 0, storage_bytes: 310 * 1024 ** 2 } },
    recovery: { configured: true, k: 3, n: 5, generation: 1 },
    retention: { days: 90, chosen: null, plan_days: 90, min: 3, max: 365, steps: MOCK_STEPS },
  };
}
let mocked: CloudAccount | null = null;
function mockMode(): string | null {
  return typeof window === 'undefined' ? null : new URLSearchParams(window.location.search).get('mock_cloud');
}
function mockSetRetention(days: number | null): CloudAccount {
  const account = mocked!;
  const r = account.retention!;
  if (days !== null && !MOCK_STEPS.includes(days)) throw { code: 'bad_request', message: 'not a step', request_id: null };
  if (days !== null && days > r.max) throw { code: 'plan_limit', message: 'media.retention_max_days', request_id: null };
  const now = days ?? r.plan_days;
  mocked = {
    ...account,
    limits: { ...account.limits, 'media.retention_days': now },
    retention: { ...r, days: now, chosen: days === null || days === r.plan_days ? null : days },
  };
  return mocked;
}
mockCommand('cloud_activate_free', refuse);
mockCommand('cloud_redeem', refuse);
mockCommand('cloud_account_refresh', () => {
  if (!mockMode()) throw noHost;
  return (mocked ??= mockAccount(mockMode() ?? ''));
});
mockCommand('cloud_retention_set', (args: { days: number } | undefined) => {
  if (!mockMode() || !mocked) throw noHost;
  if (mocked.state === 'suspended') throw { code: 'suspended', message: 'suspended', request_id: null };
  return mockSetRetention(args?.days ?? 0);
});
mockCommand('cloud_retention_reset', () => {
  if (!mockMode() || !mocked) throw noHost;
  if (mocked.state === 'suspended') throw { code: 'suspended', message: 'suspended', request_id: null };
  return mockSetRetention(null);
});
mockCommand('cloud_delete_account', refuse);
mockCommand('cloud_plans', refuse);
mockCommand('cloud_limits', { plan: null, state: null, until: null, limits: {}, refreshed_at: null } satisfies CloudLimits);
mockCommand('cloud_recovery_status', {
  issued: false,
  generation: 0,
  escrow_written_at: null,
  lock_recovery_version: null,
  words_prepared: false,
  words_confirmed: false,
} satisfies CloudRecoveryKeyStatus);
mockCommand('cloud_recovery_key_show_once', refuse);
mockCommand('cloud_recovery_key_reissue', refuse);
mockCommand('cloud_recovery_key_confirm', refuse);
mockCommand('cloud_recovery_key_cancel', refuse);
mockCommand('cloud_restore_peek', refuse);
mockCommand('cloud_restore_with_words', refuse);
mockCommand('cloud_vault_status', {
  storage: 'none',
  vault: 'none',
  opens: false,
  why_not: null,
  closed: false,
  exposed: [],
  generation: 0,
  since: 0,
  move: null,
  old_left: false,
  server_ready: false,
} satisfies CloudVaultStatus);
mockCommand('cloud_vault_start_anew', refuse);
mockCommand('cloud_vault_start_anew_undo', refuse);
mockCommand('cloud_vault_start_anew_delete_old', refuse);
mockCommand('cloud_vault_move_start', refuse);
mockCommand('cloud_vault_move_cancel', refuse);
mockCommand('cloud_vault_old_build_gone', refuse);

// ── Social Recovery (cloud-recovery.md §8, stage C5) ─────────────────────

/** An approved contact, as the picker of the trusted people shows it (`cloud_contacts_approved`). */
export interface CloudContact {
  pubkey: string;
  name: string;
}

/** The state of a share at one person (cloud-recovery.md §8.3). */
export type CloudTrusteeHealth = 'waiting' | 'not_delivered' | 'delivered' | 'alive' | 'unconfirmed';

/** One trusted person as the screen shows them. */
export interface CloudTrustee {
  pubkey: string;
  name: string;
  index: number;
  health: CloudTrusteeHealth;
  acked_at: number | null;
  /** The last pong with «have»: «проверено N дней назад». */
  checked_at: number | null;
  /** Their share has not left yet: the pass sends it. */
  owed: boolean;
}

/** The answer of `cloud_trustees_status`, and the payload of `cloud://trustees`. */
export interface CloudTrustees {
  configured: boolean;
  k: number;
  n: number;
  generation: number;
  people: CloudTrustee[];
  acked: number;
  alive: number;
  checked_at: number | null;
  /** Another device of the owner set people up above this set: nothing of it is sent from here. */
  stale: boolean;
  /** Why it is stale (round 11): another device dealt above it, or the recovery was turned off elsewhere; round 12: or «Выключить» on this device got no answer and is not finished. */
  stale_reason?: CloudStaleReason | null;
}

/** Why a set of trusted people is stale; the words are the task 2е. */
export type CloudStaleReason = 'superseded' | 'turned_off' | 'turned_off_here';

/** What «Подтвердить восстановление» shows (`cloud_help_lookup`). */
export interface CloudHelpView {
  npub: string;
  name: string | null;
  request_id: string;
  /** The code computed here from the request: `AB7K-2QZD-9MXP`. */
  code: string;
  state: 'open' | 'cancelled' | 'expired' | 'closed' | string;
  created_at: number;
  expires_at: number;
  closed_at: number | null;
  generation: number;
  /** Whether the code of the link is the code of the request; null without a link. */
  code_matches: boolean | null;
  can_confirm: boolean;
}

/** The share went to the one who asked (`cloud_help_confirm`). */
export interface CloudHelpSent {
  request_id: string;
  expires_at: number;
}

export type CloudRequestPhase = 'idle' | 'preparing' | 'waiting' | 'collected' | 'restored' | 'expired' | 'failed';

/** One person who confirmed the request. */
export interface CloudConfirmation {
  npub: string;
  index: number;
  /** Their share did not match the key: «доля повреждена». */
  forged: boolean;
}

/** What «Запрос отправлен» shows (`cloud_recover_start`, `cloud_recover_poll`). */
export interface CloudRequestView {
  phase: CloudRequestPhase;
  npub: string | null;
  request_id: string | null;
  code: string | null;
  link: string | null;
  k: number;
  n: number;
  created_at: number | null;
  expires_at: number | null;
  confirmed: CloudConfirmation[];
  attempts: number;
  error: CloudError | null;
  /** Made from the locked screen of this device: it ends by opening the lock (`cloud_recover_unlock`). */
  for_lock: boolean;
  /** How many keys put together were found not to be the key: the copy is read again when it changes. */
  tried: number;
  /** Answers that came of another set than the one whose hash vcloud keeps (0 when it keeps none). */
  other_sets: number;
}

/** The answer of `cloud_recover_unlock`: the lock of this device is open, the words once more. */
export interface CloudUnlocked {
  words: string;
  /** Whether the server took the close of the request. */
  closed: boolean;
}

/** The new secret of the lock a request from the locked screen opens it with. */
export interface CloudLockSecret {
  password: string;
  kind: 'pin' | 'password';
  hint: string | null;
}

/** The answer of `cloud_recover_finish`: the account restored, the words once more. */
export interface CloudRecovered {
  restored: CloudRestored;
  words: string;
  closed: boolean;
}

/** An alert from a card of the vcloud bot (`cloud_recovery_alerts`, `cloud://recovery-alerts`). */
export interface CloudAlert {
  id: string;
  t: 'recovery.requested' | 'recovery.escrow_read' | 'recovery.restored' | string;
  request_id: string | null;
  created_at: number | null;
  expires_at: number | null;
  at: number;
  /** A read of the escrow this device made itself (a restore by the 12 words here): no banner, a calm card in the chat. */
  own?: boolean;
}

/** The answer of `cloud_recovery_cancel` (cloud-api.md 5.4). */
export interface CloudCancelled {
  state: string;
  frozen_until: number | null;
}

/** The event with the trusted people, a `CloudTrustees`. */
export const TRUSTEES_EVENT = 'cloud://trustees';
/** The event with the alerts of recovery, a `CloudAlert[]`. */
export const ALERTS_EVENT = 'cloud://recovery-alerts';

export const socialApi = {
  trustees: () => call<CloudTrustees>('cloud_trustees_status'),
  approved: () => call<CloudContact[]>('cloud_contacts_approved'),
  setup: (k: number, people: CloudContact[]) => call<CloudTrustees>('cloud_trustees_setup', { k, people }),
  /**
   * Of the keys `people`, those not to be added yet (`trustee_needs_update`): the account has the protection and
   * the relays answered that they have no key record. Nothing is sent; a key whose record is not known yet is not named.
   */
  needUpdate: (people: string[]) => call<string[]>('cloud_trustees_need_update', { people }),
  disable: () => call<number>('cloud_trustees_disable'),
  check: () => call<CloudTrustees>('cloud_trustees_check'),
  helpLookup: (input: string) => call<CloudHelpView>('cloud_help_lookup', { input }),
  helpConfirm: (spoke: boolean) => call<CloudHelpSent>('cloud_help_confirm', { spoke }),
  helpClose: () => call<void>('cloud_help_close'),
  /** `lock`: from the locked screen of this device, for its lock. */
  recoverStart: (npub: string, lock = false) => call<CloudRequestView>('cloud_recover_start', { npub, lock }),
  recoverPoll: () => call<CloudRequestView>('cloud_recover_poll'),
  /** The key is together: whether the account has a lock, before anything is written. */
  recoverPeek: () => call<CloudPeeked>('cloud_recover_peek'),
  recoverFinish: (secret: CloudRestoreSecret, withoutVault = false) =>
    call<CloudRecovered>('cloud_recover_finish', { ...secret, withoutVault }),
  /** The key is together on a request for the lock: the lock opens under the new secret, the words once more. */
  recoverUnlock: (secret: CloudLockSecret) => call<CloudUnlocked>('cloud_recover_unlock', { ...secret }),
  recoverCancel: () => call<void>('cloud_recover_cancel'),
  alerts: () => call<CloudAlert[]>('cloud_recovery_alerts'),
  cancelRequest: (requestId: string) => call<CloudCancelled>('cloud_recovery_cancel', { requestId }),
  dismissAlert: (id: string) => call<void>('cloud_recovery_alert_dismiss', { id }),
};

export const NO_TRUSTEES: CloudTrustees = { configured: false, k: 3, n: 5, generation: 0, people: [], acked: 0, alive: 0, checked_at: null, stale: false };
export const IDLE_REQUEST: CloudRequestView = {
  phase: 'idle', npub: null, request_id: null, code: null, link: null, k: 0, n: 0,
  created_at: null, expires_at: null, confirmed: [], attempts: 0, error: null, for_lock: false, tried: 0, other_sets: 0,
};
mockCommand('cloud_trustees_status', NO_TRUSTEES);
mockCommand('cloud_contacts_approved', []);
mockCommand('cloud_trustees_setup', refuse);
mockCommand('cloud_trustees_need_update', []);
mockCommand('cloud_trustees_disable', refuse);
mockCommand('cloud_trustees_check', NO_TRUSTEES);
mockCommand('cloud_help_lookup', refuse);
mockCommand('cloud_help_confirm', refuse);
mockCommand('cloud_help_close', undefined);
mockCommand('cloud_recover_start', refuse);
mockCommand('cloud_recover_poll', IDLE_REQUEST);
mockCommand('cloud_recover_peek', refuse);
mockCommand('cloud_recover_finish', refuse);
mockCommand('cloud_recover_unlock', refuse);
mockCommand('cloud_recover_cancel', undefined);
mockCommand('cloud_recovery_alerts', []);
mockCommand('cloud_recovery_cancel', refuse);
mockCommand('cloud_recovery_alert_dismiss', undefined);

// ── The web cabinet (cloud-api.md §16.4) ─────────────────────────────────

/** A sign-in to the web cabinet as the screen of approval shows it (`cloud_web_login_inspect`). */
export interface CloudWebLogin {
  id: string;
  /** `qr`: approved here; `code`: approved by its code on the site. */
  method: 'qr' | 'code' | string;
  state: 'pending' | 'approved' | 'denied' | 'expired' | 'used' | string;
  /** Two capital letters (ISO 3166-1), or null when the site did not know. */
  country: string | null;
  /** `chrome`, `firefox`, `safari`, `edge`, `opera`, `other`. */
  ua_family: string;
  created_at: number;
  expires_at: number;
}

/** The answer of approve, deny and confirm. */
export interface CloudWebState {
  state: string;
  /** «Это не я» of a code: the code sign-in is frozen until then. */
  frozen_until: number | null;
}

/** A live session of the web cabinet. */
export interface CloudWebSession {
  id: string;
  method: 'qr' | 'code' | string;
  created_at: number;
  last_seen_at: number;
  country: string | null;
  ua_family: string;
}

/** The answer of `cloud_web_sessions`; `frozen_until` only when the server reports a freeze. */
export interface CloudWebSessions {
  sessions: CloudWebSession[];
  frozen_until: number | null;
}

export const webApi = {
  inspect: (id: string) => call<CloudWebLogin>('cloud_web_login_inspect', { id }),
  approve: (id: string) => call<CloudWebState>('cloud_web_login_approve', { id }),
  deny: (id: string) => call<CloudWebState>('cloud_web_login_deny', { id }),
  /** The deletion the site asked for: the word DELETE and the secret of the lock, checked by the module as for a deletion here. */
  confirm: (id: string, confirm: string, lockSecret: string | null) =>
    call<CloudWebState>('cloud_web_confirm', { id, confirm, lockSecret }),
  unfreeze: () => call<void>('cloud_web_unfreeze'),
  sessions: () => call<CloudWebSessions>('cloud_web_sessions'),
  /** One session by its id, or every one. */
  revoke: (which: { id: string } | { all: true }) =>
    call<{ revoked: number }>('cloud_web_sessions_revoke', 'id' in which ? { id: which.id } : { all: true }),
};

mockCommand('cloud_web_login_inspect', refuse);
mockCommand('cloud_web_login_approve', refuse);
mockCommand('cloud_web_login_deny', refuse);
mockCommand('cloud_web_confirm', refuse);
mockCommand('cloud_web_unfreeze', refuse);
mockCommand('cloud_web_sessions', refuse);
mockCommand('cloud_web_sessions_revoke', refuse);

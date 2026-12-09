// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Types of the shell's own commands and errors; a module's types live in its `types.ts` (platform-spec 11.5).

export type AppError = {
  /**
   * `secrets_unread`: what was asked would have deleted secrets this device cannot read now (a reset of the vault,
   * the removal of the messenger's identity); nothing was deleted. `lock_wait`: too many wrong secrets of the lock
   * in a row; `message` is the whole seconds before the next one is looked at. `vault_unsupported`: the vault was
   * written by a newer app than this one (giving up what waits and a reset of the vault refuse it untouched,
   * `LockStatus.unsupported` says so beforehand); the way on is to update the app. `recovery_unused`: giving up what
   * waits (`vault_replaced_keys_give_up`) would remove what the recovery key of the vault still reads, the messenger's
   * key among it, and `recoveryUnused: true` was not passed; nothing was removed: offer the recovery key first.
   * `vault_opened`: a reset of the vault was asked while the lock did not open it (`vault: 'mismatch'`), and the
   * secret given opened it after all; the vault is open now and nothing was removed: read the status again.
   */
  code: 'db' | 'io' | 'browser' | 'proxy' | 'not_found' | 'conflict_changed' | 'vault_locked' | 'vault_mismatch' | 'decrypt_failed' | 'recovery_invalid' | 'key_changed' | 'secrets_unread' | 'lock_wait' | 'vault_unsupported' | 'recovery_unused' | 'vault_opened' | 'recovery_held' | 'other';
  message: string;
};

export interface LockStatus {
  enabled: boolean;
  locked: boolean;
  /** Inactivity minutes before auto-lock; 0 disables auto-lock */
  timeout_min: number;
  /** `none` until the first password, `ok` when the vault exists, `mismatch` when the lock cannot unwrap it */
  vault: 'none' | 'ok' | 'mismatch';
  kind: LockKind;
  hint: string | null;
  /** A recovery key wraps the vault; a lost PIN/password can be replaced with it. */
  has_recovery: boolean;
  /** What the recovery wrap is made from: 1 a 24-character code, 2 the Recovery Key of 12 words; null without one. */
  recovery_version: 1 | 2 | null;
  /**
   * The recovery of this lock is held by the 12 words of Veydan Cloud (one set of words per account, platform-spec
   * 8.1): the lock issues no key of its own, `lock_set` and `lock_recover` answer `recovery_key: null`, and
   * `lock_recovery_regenerate` is refused with `recovery_held`. With `has_recovery` false the wrap of those words is
   * not written yet: no words open the lock until the module of the Cloud writes it.
   */
  recovery_held: boolean;
  /**
   * The secret boxes hold a value that nothing open now reads and a key of this device may still open (the key of
   * the row while the lock does not open it, a replaced key that waits for the earlier PIN). A reset of the vault
   * would delete it unread: the backend refuses one (`secrets_unread`), and the form does not offer it.
   */
  secrets_unread: boolean;
  /**
   * The vault holds something a newer app wrote that this one does not read (its key row, a replaced key, the list
   * of them, a value of the secret boxes): giving up what waits and a reset of the vault are refused
   * (`vault_unsupported`) and must not be offered; the way on is to update the app.
   */
  unsupported: boolean;
  /**
   * Only with `vault: 'mismatch'`: a reset of the vault would go and carry to its new key what a key this session
   * holds reads (the secret boxes, the messenger's key among them, and the entries of the modules), so it may be
   * offered though `secrets_unread` is true. Told without the secret of the lock: false is no refusal.
   */
  reset_carries: boolean;
  /**
   * The boxes of the lock (`messenger`, `communities`, `cloud`, `recovery_shares`) that hold a value giving up
   * what is closed would delete: no key this session holds reads it. The give-up names what the modules of
   * these boxes lose (`ModuleDef.vaultBoxes`), whether or not they are switched on. Empty behind a closed lock
   * and while the vault is open and no replaced key waits.
   */
  give_up_boxes: string[];
  /**
   * A reset or a give-up here would ask the person's word that the recovery key of the vault is not to be had
   * (`recovery_unused`): `vault: 'mismatch'`, the key row has a recovery key, and this session does not hold the
   * key of the row — the rule the backend asks it by. A reset that carries that key asks nothing, so the form
   * shows the question only while this is true.
   */
  asks_recovery: boolean;
}

export type LockKind = 'pin' | 'password';

export interface LockSecret {
  password: string;
  kind: LockKind;
  hint: string | null;
}

/** Lock status plus the recovery key when one was just created; it is shown once. */
export interface LockSetResult extends LockStatus {
  recovery_key: string | null;
}

/** A store the app can come from (crates/shell/src/distribution.rs): Google
 *  Play, or Apple's, which installs every copy on an iPhone (TestFlight, the
 *  App Store). */
export type Store = 'play' | 'appstore';

export interface HostInfo {
  os: string;
  arch: string;
  version: string;
  /** The build loads the demo data: a debug build, or a release with the feature `demo`. */
  demo: boolean;
  /** The store that installed the app, null for any other source. */
  store: Store | null;
}

/** What the network asks of this build (`update_required`, crates/shell/src/required.rs):
 *  `block` — nothing but the screen of the update; `warn` — a banner that may be closed. */
export interface UpdateRequired {
  level: 'none' | 'warn' | 'block';
  /** The version of this build. */
  current: string;
  /** The version asked for at least; null with `none`. */
  below: string | null;
  /** `update_required_open` has a place to open (not on an iPhone without one in the manifest). */
  can_open: boolean;
  /** The serial of the manifest that asks; null with `none`. */
  serial: number | null;
  /** A `block` this run does not obey at once: learned while the app ran
   *  (never cut a call or an editor) or a debug build. The banner shows it
   *  and the page puts the screen of the update in place of the app at a
   *  safe moment (store/update-required). */
  held: boolean;
  /** Since when the shell holds it (seconds since 1970); null when not held. A
   *  held block takes the screen at a safe moment, at the latest a day later. */
  held_since: number | null;
}

/** The answer of `update_check` (crates/shell/src/update.rs): the product's
 *  latest.json against this build. */
export interface UpdateCheck {
  current: string;
  /** The version latest.json offers, as of `checked_at`; null before a first check. */
  latest: string | null;
  available: boolean;
  /** Seconds since the Unix epoch. */
  checked_at: number | null;
  /** The release page of `latest`. */
  page: string | null;
  /** Set when the call did not ask the network: the last check is recent, or the network is metered. */
  skipped: 'recent' | 'metered' | null;
}

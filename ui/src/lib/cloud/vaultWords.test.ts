// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { beforeEach, describe, expect, it } from 'vitest';
import { get } from 'svelte/store';
import { mockCommand, type StorageDevice } from '$lib/core/api';
import { locale, t } from '$lib/core/i18n';
import { product } from '$lib/core/product';
import type { CloudAnew, CloudVaultMove, CloudVaultMoveStep, CloudVaultStatus } from '$lib/cloud/api';
import { deleteOldAnyway } from '$lib/cloud/anewActions';
import {
  acceptableOf, vaultWordOf, EVERY_KIND, holdsEveryKind, typesUnknownKey, typesUnknownShown,
  anewPhase, asksDropNew, canRecreate, deleteOldView, exposedKeys, isStale, KNOWN_CODES, elsewhereKey, markLabel, oldBuild, pauseKey, pauseOffersWords, readOnShow, recreateConfirmKeys, refusalText, runningKey, sentenceKey, shouldPoll, startArgs, vaultKind, waitsCopy, warningKey, wordKey,
  moveCount, moveLineKey, moveRuns, notMovedHere, remedyOf, startChecks, stateKey, whyKey,
  TRUSTED_STEP_KEYS, TRUSTEES_HREF, elsewhereLines, stepWay, trustedStep,
} from '$lib/cloud/vaultWords';
import { translations } from '$lib/cloud/i18n';

const status = (over: Partial<CloudVaultStatus> = {}): CloudVaultStatus => ({
  storage: 'cloud', vault: 'v2', opens: true, why_not: null, closed: true, exposed: [], generation: 1, since: 1, move: null, old_left: false, server_ready: true, ...over,
});
const anew = (over: Partial<CloudAnew> = {}): CloudAnew => ({ stage: 'none', ...over });
const refusal = (code: string) => ({ code, message: '', request_id: null });

describe('the words of the vault', () => {
  it('give every word of the module a sentence in both built-in languages, never a code', () => {
    for (const lang of ['en', 'ru'] as const) {
      locale.set(lang);
      for (const code of KNOWN_CODES) {
        const key = wordKey(code)!;
        const text = get(t)(key);
        expect(text, `${lang} ${code}`).not.toBe(key);
        expect(text).not.toContain(code);
      }
    }
    locale.set('en');
  });

  it('cover the codes the owner named for the vault, the lock and the start anew', () => {
    const named = [
      'vault_needs_confirm', 'vault_other_secret', 'vault_newer', 'vault_unreachable', 'vault_read_only', 'vault_started_anew',
      'anew_none', 'anew_deleting', 'anew_superseded', 'anew_root_lost', 'anew_joined', 'anew_vault_opens_leaked',
      'anew_delete_unconfirmed', 'anew_delete_not_waiting', 'anew_delete_stale', 'anew_delete_root', 'anew_delete_early',
      'vault_move_anew_pending', 'vault_move_running',
    ];
    for (const code of named) expect(wordKey(code), code).not.toBeNull();
  });

  it('read every anew_ and vault_ word the module can answer with', () => {
    const read = (p: string) => readFileSync(new URL(`../../../../crates/${p}`, import.meta.url), 'utf8');
    // Every source that returns these codes: a re-creation, the sync of the cloud, the sync host, a start anew, the vault.
    const sources = ['cloud/src/recreate.rs', 'cloud/src/sync.rs', 'sync-host/src/config.rs', 'cloud/src/anew.rs', 'cloud/src/vault.rs', 'cloud/src/escrow.rs'];
    const codes = new Set<string>();
    for (const p of sources) {
      for (const m of read(p).matchAll(/pub(?:\(crate\))? const (?!KEY_)[A-Z_]+: &str = "((?:vault|anew)_[a-z_]+)";/g)) codes.add(m[1]);
    }
    // `vault_<pause>` of a look that stopped (anew.rs `told`): the pauses of a course; offline and an unreadable key
    // are `vault_unreachable`, a closed lock and a missing identity keep their own words.
    const recreate = read('cloud/src/recreate.rs');
    const paused = recreate.slice(recreate.indexOf('pub mod paused'));
    const pauses = [...paused.slice(0, paused.indexOf('\n}\n')).matchAll(/pub const [A-Z_]+: &str = "([a-z_]+)";/g)].map((m) => m[1]);
    expect(pauses).toContain('escrow_behind');
    const joined: Record<string, string> = { offline: 'vault_unreachable', key_unreadable: 'vault_unreachable', locked: 'locked', no_identity: 'no_identity' };
    for (const p of pauses) codes.add(joined[p] ?? `vault_${p}`);
    // The words of the seams a look passes through (anew.rs `to_cloud`).
    for (const w of ['locked', 'no_identity', 'messenger_stopped', 'transport', 'no_host', 'not_supported']) codes.add(w);
    expect(codes.size).toBeGreaterThan(40);
    const missing = [...codes].filter((w) => wordKey(w) === null && warningKey(w) === null);
    expect(missing).toEqual([]);
  });

  it('never shows the text of the developer for a code nobody wrote a sentence for', () => {
    const tr = (k: string) => `[${k}]`;
    expect(refusalText({ code: 'vault_never_heard_of', message: 'the relays do not answer', request_id: null }, tr)).toBe('[cloud_w_unknown]');
    expect(refusalText({ code: 'vault_not_holder', message: 'raw', request_id: null }, tr)).toBe('[cloud_w_vault_not_holder]');
    expect(refusalText({ code: 'locked', message: 'raw', request_id: null }, tr)).not.toContain('raw');
  });

  it('read the unprefixed why_not words of the status', () => {
    for (const w of ['needs_confirm', 'other_secret', 'newer', 'unreachable', 'downgraded', 'moved', 'rolled_back', 'started_anew']) {
      expect(wordKey(w), w).not.toBeNull();
    }
    expect(wordKey('something_new')).toBeNull();
  });

  it('say the warning, the reasons and every pause in words', () => {
    expect(warningKey('vault_v1')).toBe('cloud_vault_warn_vault_v1');
    expect(warningKey(null)).toBeNull();
    expect(exposedKeys(['passphrase_v1', 'a_newer_reason', 'escrow_shares'])).toEqual(['cloud_vault_exp_passphrase_v1', 'cloud_vault_exp_escrow_shares']);
    const pauses = ['quota', 'read_only', 'offline', 'locked', 'log_broken', 'not_holder', 'elsewhere', 'not_verified', 'escrow_behind', 'escrow_refused', 'not_converging', 'old_in_use', 'successor_closed', 'keys_lost', 'no_identity', 'key_unreadable'];
    for (const p of pauses) expect(pauseKey(p), p).not.toBeNull();
    expect(pauseKey(null)).toBeNull();
  });
});

describe('the card of the vault', () => {
  it('says that a vault of the first kind waits for a copy of the key, and shows the card for it', () => {
    const waiting = status({ vault: 'v1', closed: false, opens: true, rewrap_waits_copy: true });
    expect(waitsCopy(waiting)).toBe(true);
    expect(vaultKind(waiting)).toBe('waits');
    // Without the word the card stays hidden, as it was; sync bound nowhere has nothing to wait for.
    expect(vaultKind(status({ vault: 'v1', closed: false, opens: true }))).toBe('hidden');
    expect(waitsCopy(status({ storage: 'none', rewrap_waits_copy: true }))).toBe(false);
    expect(waitsCopy(null)).toBe(false);
  });

  it('is hidden where sync is bound nowhere, and tells the user’s own storage', () => {
    expect(vaultKind(null)).toBe('hidden');
    expect(vaultKind(status({ storage: 'none', vault: 'none', closed: false }))).toBe('hidden');
    expect(vaultKind(status({ storage: 'own', vault: 'own', closed: false }))).toBe('own');
  });

  it('keeps the warning of an old passphrase apart from the closed state (row 107)', () => {
    expect(vaultKind(status())).toBe('closed');
    expect(vaultKind(status({ vault: 'v1', closed: false, warning: 'vault_v1', remedy: 'recreate' }))).toBe('warning');
    expect(vaultKind(status({ vault: 'unknown', closed: false, opens: false }))).toBe('unknown');
  });

  it('is blocked while the vault does not open, or a start anew is told', () => {
    expect(vaultKind(status({ opens: false, closed: false, why_not: 'needs_confirm' }))).toBe('blocked');
    expect(vaultKind(status({ storage: 'cloud', opens: false, closed: false, anew: anew({ stage: 'elsewhere' }) }))).toBe('blocked');
    // A vault that opens, with a start anew made on this device: the row speaks of the vault in use, not of a block.
    expect(vaultKind(status({ anew: anew({ stage: 'switched' }) }))).toBe('closed');
  });

  it('offers to make it anew only where the remedy says so and none runs', () => {
    expect(canRecreate(status({ warning: 'vault_v1', remedy: 'recreate' }))).toBe(true);
    expect(canRecreate(status({ warning: 'vault_v1', remedy: 'reissue_words' }))).toBe(false);
    expect(canRecreate(status({ warning: 'vault_v1', remedy: 'recreate', move: { stage: 'carrying', done: 1, total: 4, paused: null, elsewhere: false, delete_at: null } }))).toBe(false);
  });

  it('says where new words are issued on a device that keeps none, where it said nothing (row 230)', () => {
    const exposed = status({ closed: false, exposed: ['escrow_shares'], warning: 'vault_exposed', remedy: 'reissue_words_elsewhere' });
    expect(remedyOf(exposed)).toBe('reissue_words_elsewhere');
    expect(canRecreate(exposed)).toBe(false);
    expect(typesUnknownShown({ ...exposed, types_unknown: ['password'] })).toBe(false);
    expect(remedyOf(status({ warning: 'vault_exposed', remedy: 'a_newer_word' as never }))).toBeNull();
    const card = readFileSync(new URL('./VaultCard.svelte', import.meta.url), 'utf8');
    expect(card).toContain("remedy === 'reissue_words_elsewhere'");
    expect(card).toContain('elsewhereLines(status, EVERY_KIND)');
    expect(elsewhereLines(exposed, true)).toEqual({ keys: ['cloud_vault_remedy_reissue_elsewhere'], words: false });
    for (const lang of ['en', 'ru'] as const) {
      locale.set(lang);
      expect(get(t)('cloud_vault_remedy_reissue_elsewhere')).not.toBe('cloud_vault_remedy_reissue_elsewhere');
    }
    locale.set('en');
    // Words of an older build are taken as shared: the reason says so, not only «trusted people».
    expect(get(t)('cloud_vault_exp_escrow_shares')).toContain('earlier version');
  });
});

describe('a seed phrase on no living device (№13 of the review of 2026-12-12)', () => {
  const exposed = (over: Partial<CloudVaultStatus> = {}) =>
    status({ closed: false, exposed: ['escrow_shares'], warning: 'vault_exposed', remedy: 'reissue_words_elsewhere', ...over });

  it('offers a new seed phrase here only where the re-encryption here can follow it', () => {
    expect(elsewhereLines(exposed({ reissue_here: true }), false)).toEqual({ keys: ['cloud_vault_remedy_reissue_here'], words: true });
    expect(elsewhereLines(exposed({ reissue_here: true }), true)).toEqual({ keys: ['cloud_vault_remedy_reissue_here'], words: true });
    // Kinds of records this app does not hold: Veydan Space on a computer does it, the seed phrase is issued there too.
    expect(elsewhereLines(exposed({ types_unknown: ['password'] }), false)).toEqual({ keys: ['cloud_vault_remedy_reissue_in_space'], words: false });
    // Space on a computer holds every kind: the kinds come from a newer version, the app is updated.
    expect(elsewhereLines(exposed({ types_unknown: ['newer'] }), true)).toEqual({
      keys: ['cloud_vault_remedy_reissue_elsewhere', 'cloud_w_vault_types_unknown'],
      words: false,
    });
    // Anything else in the way (a course, the holder, the line): the device that keeps the seed phrase, as before.
    expect(elsewhereLines(exposed(), false)).toEqual({ keys: ['cloud_vault_remedy_reissue_elsewhere'], words: false });
    expect(elsewhereLines(exposed({ reissue_here: false }), true).words).toBe(false);
  });

  it("says the owner's sentence, and where the vault is re-encrypted, in both built-in languages", () => {
    expect(translations.ru.cloud_vault_remedy_reissue_here).toBe(
      'Перешифровать сейф можно на устройстве, где хранится ваша сид-фраза. Если его больше нет, выпустите новую сид-фразу здесь. Прежняя перестанет действовать.',
    );
    expect(translations.ru.cloud_vault_remedy_reissue_go).toBe('Новая сид-фраза');
    for (const key of ['cloud_vault_remedy_reissue_here', 'cloud_vault_remedy_reissue_in_space'] as const) {
      expect(translations.ru[key]).toContain('сейф');
      expect(translations.ru[key]).toContain('сид-фраз');
      expect(translations.ru[key]).not.toContain('хранилищ');
      expect(translations.en[key]).toContain('seed phrase');
    }
    expect(translations.ru.cloud_vault_remedy_reissue_in_space).toContain('Veydan Space на компьютере');
    expect(translations.en.cloud_vault_remedy_reissue_in_space).toContain('Veydan Space on a computer');
    const card = readFileSync(new URL('./VaultCard.svelte', import.meta.url), 'utf8');
    expect(card).toContain('elsewhere?.words && onwords');
    const reminder = readFileSync(new URL('./VaultReminder.svelte', import.meta.url), 'utf8');
    expect(reminder).toContain("way === 'words_elsewhere' && !elsewhere?.words ? undefined : button");
  });
});

describe('the four steps of the trusted people (№12 of the review of 2026-12-12)', () => {
  it('take the first step not done from the status, and nothing else', () => {
    for (const n of [1, 2, 3, 4] as const) expect(trustedStep(status({ trusted_step: n }))).toBe(n);
    for (const n of [0, 5, undefined]) expect(trustedStep(status({ trusted_step: n }))).toBeNull();
    expect(trustedStep(null)).toBeNull();
  });

  it('lead to the trusted people, the seed phrase, the re-encryption, the trusted people', () => {
    expect([1, 2, 3, 4].map((n) => stepWay(n as 1 | 2 | 3 | 4))).toEqual(['trustees', 'words', 'recreate', 'trustees']);
    expect(TRUSTEES_HREF).toBe('/cloud/trustees');
    const route = readFileSync(new URL('../../routes/cloud/trustees/+page.svelte', import.meta.url), 'utf8');
    expect(route).toContain('<Trustees />');
  });

  it("are the owner's words, in order", () => {
    expect(translations.ru.cloud_vault_steps_title).toBe('Чтобы перешифровать сейф');
    expect(TRUSTED_STEP_KEYS.map((key) => translations.ru[key])).toEqual([
      'Выключите доверенных людей.',
      'Выпустите новую сид-фразу.',
      'Перешифруйте сейф.',
      'Добавьте доверенных снова, если хотите.',
    ]);
    // Why they are turned off at all: said under the title (the owner, 2026-12-12).
    expect(translations.ru.cloud_vault_steps_why).toBe('Доверенные люди хранят части вашей сид-фразы. Пока они включены, новая сид-фраза уйдёт им же.');
    expect(translations.ru.cloud_vault_steps_go).toBe('Начать');
    for (const key of [...TRUSTED_STEP_KEYS, 'cloud_vault_steps_title', 'cloud_vault_steps_why', 'cloud_vault_steps_go'] as const) {
      expect(translations.en[key], key).toBeTruthy();
      expect(translations.en[key], key).not.toBe(translations.ru[key]);
    }
  });

  it('stand in the card in place of «issue a new seed phrase first», and the last one once the vault is closed', () => {
    const card = readFileSync(new URL('./VaultCard.svelte', import.meta.url), 'utf8');
    expect(card).toMatch(/\{#if step && step !== 4\}[\s\S]*<TrustedSteps \{step\} ongo=\{stepGo\(step\)\} \/>[\s\S]*\{:else if remedy === 'reissue_words'\}/);
    expect(card).toContain("{:else if status && canRecreate(status) && step !== 3}");
    expect(card).toContain('{#if step === 4}');
    expect(card).toContain("|| step === 4);");
  });
});

describe('a vault that keeps kinds of records this app does not hold (QA 2026-12-10, E1 and E2)', () => {
  const warned = (over: Partial<CloudVaultStatus> = {}) =>
    status({ vault: 'rewrapped', closed: false, exposed: ['rewrapped_only'], warning: 'vault_rewrapped', ...over });
  const move = { done: 0, total: 0, paused: null, delete_at: null };
  const tr = (k: string) => `[${k}]`;

  it('holds every kind only in Space on a computer: Space on a phone, Chat do not', () => {
    expect(holdsEveryKind('space', false)).toBe(true);
    expect(holdsEveryKind('space', true)).toBe(false);
    expect(holdsEveryKind('chat', false)).toBe(false);
    expect(holdsEveryKind('chat', true)).toBe(false);
    // The tests run on a computer, as the product the launcher names.
    expect(EVERY_KIND).toBe(product.id === 'space');
  });

  it('sends the person to Space on a computer, and says «update» only to Space on a computer', () => {
    expect(typesUnknownKey(false)).toBe('cloud_vault_types_in_space');
    expect(typesUnknownKey(true)).toBe('cloud_w_vault_types_unknown');
    const refused = refusal('vault_types_unknown');
    expect(refusalText(refused, tr, false)).toBe('[cloud_vault_types_in_space]');
    expect(refusalText(refused, tr, true)).toBe('[cloud_w_vault_types_unknown]');
    expect(refusalText(refused, tr)).toBe(`[${typesUnknownKey(EVERY_KIND)}]`);
    // The word inside the text of another error too.
    const inside = { code: 'other', message: 'vault_types_unknown: records of the kinds password are not known here', request_id: null };
    expect(refusalText(inside, tr, false)).toBe('[cloud_vault_types_in_space]');
    // Other refusals keep their sentences.
    expect(refusalText(refusal('vault_not_holder'), tr, false)).toBe('[cloud_w_vault_not_holder]');
    const say = get(t) as (key: string) => string;
    for (const lang of ['en', 'ru'] as const) {
      locale.set(lang);
      expect(say('cloud_vault_types_in_space'), lang).toContain('Veydan Space');
      expect(say('cloud_vault_recreate_checking'), lang).toContain('…');
    }
    locale.set('en');
    expect(say('cloud_vault_types_in_space')).not.toMatch(/update/i);
  });

  it('stands where the button was once the status knows the kinds, and nowhere else', () => {
    const known = warned({ types_unknown: ['password', 'workspace'], remedy: null });
    expect(canRecreate(known)).toBe(false);
    expect(typesUnknownShown(known)).toBe(true);
    // Not known yet: the button, and no sentence; the start says it once it read the vault.
    const offered = warned({ remedy: 'recreate' });
    expect(canRecreate(offered)).toBe(true);
    expect(typesUnknownShown(offered)).toBe(false);
    expect(typesUnknownShown(warned({ types_unknown: [], remedy: null }))).toBe(false);
    // Another remedy comes first: new words, or a device to confirm.
    expect(typesUnknownShown(warned({ types_unknown: ['password'], remedy: 'reissue_words' }))).toBe(false);
    expect(typesUnknownShown(warned({ types_unknown: ['password'], remedy: 'confirm_device' }))).toBe(false);
    // Another device re-encrypts the vault: its own words; one that ended says nothing.
    expect(typesUnknownShown(warned({ types_unknown: ['password'], move: { ...move, stage: 'none', elsewhere: true } }))).toBe(false);
    expect(typesUnknownShown(warned({ types_unknown: ['password'], move: { ...move, stage: 'ended', elsewhere: false } }))).toBe(true);
    expect(typesUnknownShown(null)).toBe(false);
  });
});

// Row 229 (the owner, 2026-12-11): the texts of a re-encryption never said why.
describe('why to re-encrypt a vault made before 5.3.0', () => {
  it('is said under the old warnings and first in the confirmation, and nowhere else', () => {
    for (const warning of ['vault_v1', 'vault_rewrapped'] as const) {
      const old = status({ vault: warning === 'vault_v1' ? 'v1' : 'rewrapped', closed: false, warning, remedy: 'recreate' });
      expect(whyKey(old), warning).toBe('cloud_vault_recreate_why');
      expect(recreateConfirmKeys(old)[0]).toBe('cloud_vault_recreate_why');
      expect(recreateConfirmKeys({ ...old, escrow_old_build: true })).toEqual(['cloud_vault_recreate_why', 'cloud_vault_recreate_confirm', 'cloud_vault_recreate_update', 'cloud_vault_old_build']);
    }
    // A vault made since (`born`), closed or exposed another way, has its own reasons and no such line.
    const exposed = status({ closed: false, exposed: ['pq_reset'], warning: 'vault_exposed', remedy: 'recreate' });
    expect(whyKey(exposed)).toBeNull();
    expect(recreateConfirmKeys(exposed)).not.toContain('cloud_vault_recreate_why');
    expect(whyKey(status())).toBeNull();
    expect(whyKey(null)).toBeNull();
    const card = readFileSync(new URL('./VaultCard.svelte', import.meta.url), 'utf8');
    expect(card).toContain('{#if why}<span class="line">{$t(why)}</span>{/if}');
    // Plain words: the post-quantum protection and the public key, the vault «сейф» in Russian.
    locale.set('ru');
    const ru = get(t)('cloud_vault_recreate_why');
    expect(ru).toContain('постквантов');
    expect(ru).toContain('сейф');
    expect(ru).not.toContain('хранилищ');
    locale.set('en');
    expect(get(t)('cloud_vault_recreate_why')).toContain('post-quantum');
  });
});

describe('an older build that still writes the copy under the words', () => {
  it('is said on the card only when the status names it', () => {
    expect(oldBuild(status({ escrow_old_build: true }))).toBe(true);
    expect(oldBuild(status({ escrow_old_build: false }))).toBe(false);
    expect(oldBuild(status())).toBe(false);
    expect(oldBuild(null)).toBe(false);
  });

  it('is named in the confirmation of a re-creation, which asks to update the other devices only where it is due', () => {
    // The list of the devices not known: the general line to update them first.
    expect(recreateConfirmKeys(status())).toEqual(['cloud_vault_recreate_confirm', 'cloud_vault_recreate_update']);
    expect(recreateConfirmKeys(null)).toEqual(['cloud_vault_recreate_confirm', 'cloud_vault_recreate_update']);
    expect(recreateConfirmKeys(status({ escrow_old_build: true }))).toEqual(['cloud_vault_recreate_confirm', 'cloud_vault_recreate_update', 'cloud_vault_old_build']);
    // Every other device runs 5.3.0 or later: no line to update them (QA of rc.3, D2: it stood there all the same).
    expect(recreateConfirmKeys(status(), { all: true })).toEqual(['cloud_vault_recreate_confirm']);
    // Some do not: those, by name (the caller gives `{names}`).
    const behind = [{ id: 'b9abd1d9', name: 'Pixel', own: false, build: '5.2.4' }] as unknown as StorageDevice[];
    expect(recreateConfirmKeys(status({ escrow_old_build: true }), { all: false, behind })).toEqual(['cloud_vault_recreate_confirm', 'cloud_move_update_first', 'cloud_vault_old_build']);
    // The card asks the list of the devices before it asks the person, as the reminder does.
    const card = readFileSync(new URL('./VaultCard.svelte', import.meta.url), 'utf8');
    expect(card).toContain('recreateConfirmKeys(status, others)');
  });

  it('a paused move offers new words only where its way out is new words', () => {
    const move = { stage: 'carrying' as const, done: 1, total: 4, elsewhere: false, delete_at: null };
    expect(pauseOffersWords({ ...move, paused: 'escrow_behind', way_out: 'recovery_key_reissue' })).toBe(true);
    expect(pauseOffersWords({ ...move, paused: 'escrow_behind' })).toBe(false);
    expect(pauseOffersWords({ ...move, paused: null, way_out: 'recovery_key_reissue' })).toBe(false);
    expect(pauseOffersWords({ ...move, paused: 'quota' })).toBe(false);
    expect(pauseOffersWords(null)).toBe(false);
  });
});

describe('start anew', () => {
  const offered = anew({ offered: true, manifest: 'ab12', escrow: 'none' });

  it('sends the manifest shown, once the person said no other device is left', () => {
    expect(startArgs(offered, { noOtherDevice: false, wordsLost: false })).toBeNull();
    expect(startArgs(offered, { noOtherDevice: true, wordsLost: false })).toEqual({ manifest: 'ab12', noOtherDevice: true, wordsLost: false });
  });

  it('asks the word «words lost» only when an escrow stands', () => {
    const stands = anew({ offered: true, manifest: 'ab12', escrow: 'stands' });
    expect(startArgs(stands, { noOtherDevice: true, wordsLost: false })).toBeNull();
    expect(startArgs(stands, { noOtherDevice: true, wordsLost: true })?.wordsLost).toBe(true);
    // A word given for nothing is not sent.
    expect(startArgs(offered, { noOtherDevice: true, wordsLost: true })?.wordsLost).toBe(false);
  });

  it('is not sent when nothing is offered, or on a vault of another stage', () => {
    expect(startArgs(anew({ offered: false, manifest: 'ab12' }), { noOtherDevice: true, wordsLost: true })).toBeNull();
    expect(startArgs(anew({ stage: 'switched', offered: true, manifest: 'ab12' }), { noOtherDevice: true, wordsLost: true })).toBeNull();
    expect(startArgs(null, { noOtherDevice: true, wordsLost: true })).toBeNull();
  });

  it('draws the part of the screen the stage asks for', () => {
    expect(anewPhase(offered)).toBe('offer');
    expect(anewPhase(anew({ why_not: 'anew_vault_in_use' }))).toBe('refused');
    expect(anewPhase(anew())).toBeNull();
    expect(anewPhase(anew({ stage: 'switched' }))).toBe('running');
    expect(anewPhase(anew({ stage: 'deleting' }))).toBe('running');
    expect(anewPhase(anew({ stage: 'elsewhere' }))).toBe('elsewhere');
    expect(anewPhase(null)).toBeNull();
  });

  it('asks the second word when another device wrote into the new vault', () => {
    expect(asksDropNew(refusal('anew_joined'))).toBe(true);
    expect(asksDropNew(refusal('anew_none'))).toBe(false);
  });
});

describe('delete the old vault anyway', () => {
  const way = (readAt: number) => ({
    word: 'delete_old',
    marks: [{ device: 'dev-1', at: 1_700_000_000, name: null }, { device: 'dev-2', at: 0 }],
    written_after: true,
    may_lose: ['rows_not_pulled', 'files_not_downloaded'] as ('rows_not_pulled' | 'files_not_downloaded')[],
    read_at: readAt,
  });
  const waiting = (readAt: number) => status({ anew: anew({ stage: 'switched', paused: 'old_in_use', way_out: way(readAt) }) });
  beforeEach(() => {
    mockCommand('cloud_vault_start_anew_delete_old', undefined);
    mockCommand('cloud_vault_status', undefined);
  });

  it('shows the devices with their dates and what may be lost', () => {
    const view = deleteOldView(waiting(100))!;
    expect(view.readAt).toBe(100);
    expect(view.marks).toEqual([{ device: 'dev-1', name: null, at: 1_700_000_000 }, { device: 'dev-2', name: null, at: null }]);
    expect(view.writtenAfter).toBe(true);
    expect(view.mayLose).toEqual(['rows_not_pulled', 'files_not_downloaded']);
  });

  it('offers nothing unless the course waits on the old vault', () => {
    expect(deleteOldView(status())).toBeNull();
    expect(deleteOldView(status({ anew: anew({ stage: 'switched', paused: 'offline', way_out: way(1) }) }))).toBeNull();
  });

  it('sends readAt of the reading it showed, and the word confirm', async () => {
    const sent: unknown[] = [];
    mockCommand('cloud_vault_start_anew_delete_old', (args: unknown) => {
      sent.push(args);
      return status({ anew: anew({ stage: 'deleting' }) });
    });
    const result = await deleteOldAnyway(deleteOldView(waiting(777))!);
    expect(sent).toEqual([{ confirm: true, readAt: 777 }]);
    expect(result.kind).toBe('done');
  });

  it('reads the status again on anew_delete_stale and shows the new list, deleting nothing', async () => {
    let calls = 0;
    mockCommand('cloud_vault_start_anew_delete_old', () => {
      calls++;
      throw refusal('anew_delete_stale');
    });
    mockCommand('cloud_vault_status', () => waiting(900));
    const result = await deleteOldAnyway(deleteOldView(waiting(100))!);
    expect(calls).toBe(1);
    expect(result.kind).toBe('stale');
    if (result.kind === 'stale') {
      // The word is asked again with the new reading, not the old one.
      expect(result.view?.readAt).toBe(900);
    }
    expect(isStale(refusal('anew_delete_stale'))).toBe(true);
  });

  it('says there is nothing left to confirm when the old vault goes by itself', async () => {
    mockCommand('cloud_vault_start_anew_delete_old', () => {
      throw refusal('anew_delete_not_waiting');
    });
    const result = await deleteOldAnyway(deleteOldView(waiting(1))!);
    expect(result).toMatchObject({ kind: 'refused', gone: true });
    mockCommand('cloud_vault_start_anew_delete_old', () => {
      throw refusal('anew_delete_early');
    });
    expect(await deleteOldAnyway(deleteOldView(waiting(1))!)).toMatchObject({ kind: 'refused', gone: false });
  });
});

describe('a re-encryption as the card says it (QA 2026-12-10, R4-2, R4-4)', () => {
  const move = (over: Partial<CloudVaultMove> = {}): CloudVaultMove => ({ stage: 'carrying', done: 0, total: 0, paused: null, elsewhere: false, delete_at: null, ...over });
  const say = (key: string, params?: Record<string, string>) => (get(t) as (k: string, p?: Record<string, string>) => string)(key, params);

  it('names every step the backend tells, and no other', () => {
    const recreate = readFileSync(new URL('../../../../crates/cloud/src/recreate.rs', import.meta.url), 'utf8');
    const block = recreate.slice(recreate.indexOf('pub mod step {'));
    const steps = [...block.slice(0, block.indexOf('\n}\n')).matchAll(/pub const [A-Z_]+: &str = "([a-z_]+)";/g)].map((m) => m[1]);
    const known: CloudVaultMoveStep[] = ['checking', 'preparing', 'copying', 'verifying', 'switching'];
    expect(steps.sort()).toEqual([...known].sort());
  });

  it('says each step in words, and a count of what is copied without a total while none is known', () => {
    expect(moveLineKey(move({ stage: 'made' }))).toBe('cloud_vault_move_preparing');
    expect(moveLineKey(move({ stage: 'made', step: 'preparing' }))).toBe('cloud_vault_move_preparing');
    expect(moveLineKey(move({ step: 'copying', done: 12 }))).toBe('cloud_vault_move_carrying');
    expect(moveLineKey(move({ step: 'verifying' }))).toBe('cloud_vault_move_verifying');
    expect(moveLineKey(move({ step: 'switching' }))).toBe('cloud_vault_move_switching');
    // Between two passes: what is copied stands, and it goes on by itself; a pause says its own line under it.
    expect(moveLineKey(move({ done: 40 }))).toBe('cloud_vault_move_waiting');
    expect(moveLineKey(move({ done: 40, paused: 'offline' }))).toBe('cloud_vault_move_carrying');
    expect(moveLineKey(move({ stage: 'switched', delete_at: 5 }))).toBe('cloud_vault_move_switched');
    expect(moveLineKey(move({ stage: 'deleting' }))).toBe('cloud_vault_move_deleting');
    expect(moveLineKey(move({ stage: 'deleted', delete_at: 5 }))).toBe('cloud_vault_move_deleted');
    for (const lang of ['en', 'ru'] as const) {
      locale.set(lang);
      const line = say('cloud_vault_move_carrying', { done: '252' });
      expect(line, lang).toContain('252');
      expect(line, lang).not.toContain('{total}');
      expect(say('cloud_vault_move_waiting', { done: '7' }), lang).toContain('7');
      for (const key of ['cloud_vault_move_preparing', 'cloud_vault_move_verifying', 'cloud_vault_move_switching']) {
        expect(say(key), `${lang} ${key}`).not.toBe(key);
      }
    }
    locale.set('en');
  });

  // Row 228 (the owner's rc.2, 2026-12-11): «Copied: 1200» for over an hour said nothing of how long to wait.
  it('says of about how many once the total is known, never below what is copied', () => {
    expect(moveCount(move({ step: 'copying', done: 252 }))).toEqual({ done: 252, total: null });
    expect(moveCount(move({ step: 'copying', done: 252, total: 1900 }))).toEqual({ done: 252, total: 1900 });
    // Devices kept writing into the old vault: the total shown is never below what is copied.
    expect(moveCount(move({ step: 'copying', done: 1950, total: 1900 }))).toEqual({ done: 1950, total: 1950 });
    expect(moveLineKey(move({ step: 'copying', done: 252, total: 1900 }))).toBe('cloud_vault_move_carrying_of');
    expect(moveLineKey(move({ done: 252, total: 1900, paused: 'offline' }))).toBe('cloud_vault_move_carrying_of');
    expect(moveLineKey(move({ done: 252, total: 1900 }))).toBe('cloud_vault_move_waiting_of');
    // The other steps keep their own words.
    expect(moveLineKey(move({ step: 'verifying', done: 1900, total: 1900 }))).toBe('cloud_vault_move_verifying');
    expect(moveLineKey(move({ step: 'switching', done: 1900, total: 1900 }))).toBe('cloud_vault_move_switching');
    for (const lang of ['en', 'ru'] as const) {
      locale.set(lang);
      for (const key of ['cloud_vault_move_carrying_of', 'cloud_vault_move_waiting_of']) {
        const line = say(key, { done: '252', total: '1900' });
        expect(line, `${lang} ${key}`).toContain('252');
        expect(line, `${lang} ${key}`).toContain('1900');
        expect(line, `${lang} ${key}`).not.toContain('{');
      }
    }
    locale.set('en');
    expect(say('cloud_vault_move_carrying_of', { done: '252', total: '1900' })).toContain('252 of about 1900');
    const card = readFileSync(new URL('./VaultCard.svelte', import.meta.url), 'utf8');
    expect(card).toContain('total: String(count?.total');
  });

  // RE-1 of the third QA of 2026-12-10: «The vault is re-encrypted.» twice, the line of this device and the line of
  // the course one under the other.
  it('says once that the vault is re-encrypted, in the sentence of where this device stands', () => {
    const switched = move({ stage: 'switched', delete_at: 5 });
    expect(notMovedHere(status({ why_not: 'moved', move: switched }))).toBe(true);
    expect(moveLineKey(switched, true)).toBe('cloud_w_vault_moved');
    // Moved here already: the course says when the old copy goes.
    expect(notMovedHere(status({ why_not: null, move: switched }))).toBe(false);
    expect(moveLineKey(switched, false)).toBe('cloud_vault_move_switched');
    // Another word of this device, or a course not switched yet, keeps its own two lines.
    expect(notMovedHere(status({ why_not: 'unreachable', move: switched }))).toBe(false);
    expect(notMovedHere(status({ why_not: 'moved', move: move({ step: 'copying' }) }))).toBe(false);
    expect(notMovedHere(null)).toBe(false);
    const card = readFileSync(new URL('./VaultCard.svelte', import.meta.url), 'utf8');
    expect(card).toContain("{#if status?.why_not && kind === 'blocked' && !movesNext}");
    expect(card).toContain('moveLineKey(move, movesNext)');
  });

  it('turns while a pass works here, never while it is paused or waits for the next pass', () => {
    expect(moveRuns(move({ stage: 'made' }))).toBe(true);
    expect(moveRuns(move({ step: 'copying' }))).toBe(true);
    expect(moveRuns(move({ step: 'verifying' }))).toBe(true);
    expect(moveRuns(move())).toBe(false);
    expect(moveRuns(move({ step: 'copying', paused: 'quota' }))).toBe(false);
    expect(moveRuns(move({ stage: 'switched' }))).toBe(false);
  });

  it('offers no start while a start checks the vault here or another device re-encrypts it', () => {
    const offered = (m: CloudVaultMove | null) => status({ warning: 'vault_v1', remedy: 'recreate', move: m });
    expect(canRecreate(offered(null))).toBe(true);
    expect(canRecreate(offered(move({ stage: 'none' })))).toBe(true);
    expect(canRecreate(offered(move({ stage: 'ended' })))).toBe(true);
    expect(canRecreate(offered(move({ stage: 'none', elsewhere: true })))).toBe(false);
    expect(canRecreate(offered(move({ stage: 'none', step: 'checking' })))).toBe(false);
    expect(startChecks(offered(move({ stage: 'none', step: 'checking' })))).toBe(true);
    expect(startChecks(offered(move({ stage: 'none' })))).toBe(false);
    expect(startChecks(offered(move({ step: 'copying' })))).toBe(false);
    expect(startChecks(null)).toBe(false);
    // A start that checks is followed: the card looks again until the course has its row.
    expect(shouldPoll(offered(move({ stage: 'none', step: 'checking' })), { visible: true, deleteOpen: false })).toBe(true);
  });

  it('keeps a refusal only under the state it was said under', () => {
    const offered = status({ warning: 'vault_v1', remedy: 'recreate' });
    const running = status({ warning: 'vault_v1', remedy: null, move: move({ stage: 'made' }) });
    expect(stateKey(offered)).toBe(stateKey(status({ warning: 'vault_v1', remedy: 'recreate' })));
    expect(stateKey(offered)).not.toBe(stateKey(running));
    // The count of the carry and its step do not take a refusal away; a stage, a pause or a course elsewhere do.
    expect(stateKey(status({ move: move({ done: 1, step: 'copying' }) }))).toBe(stateKey(status({ move: move({ done: 9, step: 'verifying' }) })));
    expect(stateKey(status({ move: move() }))).not.toBe(stateKey(status({ move: move({ paused: 'quota' }) })));
    expect(stateKey(status({ move: move({ stage: 'none' }) }))).not.toBe(stateKey(status({ move: move({ stage: 'none', elsewhere: true }) })));
    expect(stateKey(null)).toBe('');
  });
});

describe('the card looks again only while something goes on and the tab is seen', () => {
  const st = (over: Partial<CloudVaultStatus>) => ({ ...(over as object) }) as CloudVaultStatus;
  it('reads once when nothing runs', () => {
    expect(shouldPoll(st({ anew: { stage: 'none' } }), { visible: true, deleteOpen: false })).toBe(false);
    expect(shouldPoll(null, { visible: true, deleteOpen: false })).toBe(false);
  });
  it('polls a start anew that runs, a re-creation that carries, and the open deletion screen', () => {
    expect(shouldPoll(st({ anew: { stage: 'switched' } }), { visible: true, deleteOpen: false })).toBe(true);
    expect(shouldPoll(st({ anew: { stage: 'deleting' } }), { visible: true, deleteOpen: false })).toBe(true);
    expect(shouldPoll(st({ move: { stage: 'carrying', done: 1, total: 2, paused: null, elsewhere: false, delete_at: null } }), { visible: true, deleteOpen: false })).toBe(true);
    expect(shouldPoll(st({ anew: { stage: 'none' } }), { visible: true, deleteOpen: true })).toBe(true);
  });
  it('never polls while the tab is hidden', () => {
    expect(shouldPoll(st({ anew: { stage: 'switched' } }), { visible: false, deleteOpen: true })).toBe(false);
  });
});

describe('the words of a running start anew', () => {
  it('says the old vault is being deleted, and has no date to promise when none is known', () => {
    expect(runningKey({ stage: 'deleting', delete_at: 5 })).toBe('cloud_anew_deleting_now');
    expect(runningKey({ stage: 'switched', delete_at: 0 })).toBe('cloud_anew_running_nodate');
    expect(runningKey({ stage: 'switched', delete_at: 9 })).toBe('cloud_anew_running');
  });
});

describe('how a device of the old vault is called', () => {
  const known = [{ id: 'abcdef123456', name: 'Phone' }];
  it('uses its name, else the plain id: never «unknown»', () => {
    expect(markLabel({ device: 'abcdef123456', name: null }, known)).toEqual({ name: 'Phone' });
    expect(markLabel({ device: 'abcdef123456', name: 'Tablet' }, known)).toEqual({ name: 'Tablet' });
    expect(markLabel({ device: 'ffffffff0000', name: null }, known)).toEqual({ id: 'ffffffff' });
    expect(markLabel({ device: 'ffffffff0000', name: null }, null)).toEqual({ id: 'ffffffff' });
  });
});

describe('when the card reads the status', () => {
  it('reads each time the tab is shown, never while hidden or while it stays shown', () => {
    expect(readOnShow(true, false)).toBe(true);
    expect(readOnShow(true, true)).toBe(false);
    expect(readOnShow(false, false)).toBe(false);
    expect(readOnShow(false, true)).toBe(false);
  });
});

describe('a start anew made elsewhere', () => {
  it('has its own sentence without a date when the time is not known', () => {
    expect(elsewhereKey({ stage: 'elsewhere', at: 5, delete_at: 9 })).toBe('cloud_anew_elsewhere');
    expect(elsewhereKey({ stage: 'elsewhere', at: 0, delete_at: 9 })).toBe('cloud_anew_elsewhere_nodate');
    expect(elsewhereKey({ stage: 'elsewhere' })).toBe('cloud_anew_elsewhere_nodate');
  });
});

describe('a code nobody wrote a sentence for, on any screen', () => {
  it('gets the general sentence, never the text of the developer', () => {
    expect(sentenceKey('brand_new_code')).toBe('cloud_w_unknown');
    expect(sentenceKey(undefined)).toBe('cloud_w_unknown');
    expect(sentenceKey('vault_no_room')).toBe('cloud_w_vault_no_room');
  });
});

describe('a word of the vault met outside the page of the cloud', () => {
  const downgraded = 'vault_downgraded: the account has a post-quantum secret and the vault in the storage opens without it: join it only if it is yours';

  it('is found in a code, in the text of a join the core refused, and in the last error of the cycle', () => {
    expect(vaultWordOf(refusal('vault_downgraded'))).toBe('vault_downgraded');
    expect(vaultWordOf({ code: 'other', message: downgraded })).toBe('vault_downgraded');
    expect(vaultWordOf(`storage: ${downgraded}`)).toBe('vault_downgraded');
    expect(vaultWordOf('vault_needs_confirm: the account has a key record')).toBe('vault_needs_confirm');
  });

  it('is only a word with a sentence: the words of the engine and unknown codes are not', () => {
    expect(vaultWordOf({ code: 'other', message: 'vault id mismatch' })).toBeNull();
    expect(vaultWordOf({ code: 'other', message: 'vault_never_heard_of: raw' })).toBeNull();
    expect(vaultWordOf('wrong passphrase')).toBeNull();
    expect(vaultWordOf(null)).toBeNull();
    expect(vaultWordOf(42)).toBeNull();
  });

  it('is said in words when it came inside the text of another error', () => {
    const tr = (k: string) => `[${k}]`;
    expect(refusalText({ code: 'other', message: downgraded, request_id: null }, tr)).toBe('[cloud_w_vault_downgraded]');
  });

  it('downgraded offers the person the manifest the status names, and nothing else does', () => {
    const m = 'ab'.repeat(32);
    expect(acceptableOf(status({ opens: false, why_not: 'downgraded', vault: 'v1', refused_manifest: m }))).toBe(m);
    expect(acceptableOf(status({ opens: false, why_not: 'needs_confirm', refused_manifest: m }))).toBeNull();
    expect(acceptableOf(status({ opens: false, why_not: 'downgraded', refused_manifest: null }))).toBeNull();
    expect(acceptableOf(status({ opens: false, why_not: 'downgraded', refused_manifest: 'zz' }))).toBeNull();
    expect(acceptableOf(null)).toBeNull();
  });

  it('vault_absent of a restore has its sentence, and the backend names it so', () => {
    const escrow = readFileSync(new URL('../../../../crates/cloud/src/escrow.rs', import.meta.url), 'utf8');
    expect(escrow).toContain('pub const VAULT_ABSENT: &str = "vault_absent";');
    expect(wordKey('vault_absent')).toBe('cloud_w_vault_absent');
    const restore = readFileSync(new URL('../../../../crates/cloud/src/restore.rs', import.meta.url), 'utf8');
    expect(restore).toContain('pub vault_absent: bool,');
  });
});

describe('the old copy of a re-encryption on every device of the account (RE-2)', () => {
  const told = (stage: 'switched' | 'deleted') =>
    status({ storage: 'cloud', vault: 'v2', opens: true, closed: true, move: { stage, done: 0, total: 0, paused: null, elsewhere: false, delete_at: 1_800_000_000 } });

  it('says when it goes, or that it is gone, and offers no cancel and no new start while it waits', () => {
    expect(moveLineKey(told('switched').move!)).toBe('cloud_vault_move_switched');
    expect(moveLineKey(told('deleted').move!)).toBe('cloud_vault_move_deleted');
    expect(moveRuns(told('deleted').move!)).toBe(false);
    expect(canRecreate({ ...told('switched'), warning: 'vault_v1', remedy: 'recreate' })).toBe(false);
    expect(canRecreate({ ...told('deleted'), warning: 'vault_v1', remedy: 'recreate' })).toBe(true);
  });

  it('is not looked at again and again once it is gone', () => {
    expect(shouldPoll(told('deleted'), { visible: true, deleteOpen: false })).toBe(false);
  });

  it('has its sentence with the date in both languages', () => {
    for (const lang of ['en', 'ru'] as const) {
      locale.set(lang);
      const line = (get(t) as (k: string, p?: Record<string, string>) => string)('cloud_vault_move_deleted', { date: '17 Dec' });
      expect(line, lang).toContain('17 Dec');
    }
    locale.set('ru');
    expect((get(t) as (k: string) => string)('cloud_vault_move_deleted')).toContain('Сейф');
  });
});

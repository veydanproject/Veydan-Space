// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { MessengerMessage, PqStatus } from '../api';
import {
  classicalInProtected, copyKept, editKeeping, goneCopy, isDone, markShown, mayExport, mayFinish, parseDone, replyKeeping, requiredScreen, restoresText,
  unconfirmedStrip, unpublishedStrip, keyLinePeer, withKeyLines, KEY_LINE_TEXT, applyCopies, copiesForgotten, enablingRelays, mayPostponeWait, waitKey, waitStrip, waitTitle, watchHeard, watchRefused, watchStart, wordsKept,
  copyOffer, copyRow, copyStep, copyWaits, foreignSecret, keptWhere, lineKept, lineRow, oldCopyNote, requiredOpen, withheldNote, vaultStepLeft, type CopyRow, type RequiredOpenWhy,
  withheldFix, wordsWithheld,
} from './logic';

const ready: PqStatus = {
  state: 'ready', holds_secret: true, generation: 2, record_generation: 2, unreadable: false,
  backup_generation: null, backup_predates: false, escrow_generation: null, escrow_predates: false,
  escrow_withheld: null, pending: 0, opened_earlier: 0,
};
const status = (over: Partial<PqStatus>): PqStatus => ({ ...ready, ...over });

const done2 = { generation: 2 };

describe('the mandatory screen', () => {
  it('shows after the update to everyone who holds the secret and has not dealt with it', () => {
    expect(requiredScreen(ready, null)).toBe('copy');
    expect(requiredScreen(status({ state: 'unpublished' }), null)).toBe('copy');
  });

  it('does not come back once it is dealt with for the secret of now', () => {
    const kept = status({ backup_generation: 2 });
    expect(requiredScreen(kept, done2)).toBeNull();
    // A copy that became old under the same generation is not a new screen.
    expect(requiredScreen(status({ backup_generation: 1, backup_predates: true }), done2)).toBeNull();
  });

  it('comes back for a new generation of the secret (what was done covers the generation it was done for)', () => {
    expect(requiredScreen(status({ generation: 3 }), done2)).toBe('copy');
    expect(requiredScreen(status({ generation: 1 }), done2)).toBe('copy');
    expect(isDone(status({ generation: 3 }), { generation: 3 })).toBe(true);
    // A status with no generation is generation 0.
    expect(isDone(status({ generation: null }), { generation: 0 })).toBe(true);
    expect(isDone(ready, null)).toBe(false);
  });

  it('asks a device that is to be confirmed, or whose secret does not read, for the confirmation first', () => {
    expect(requiredScreen(status({ state: 'needs_confirm', record_gen: 3, holds_secret: false }), null)).toBe('confirm');
    expect(requiredScreen(status({ state: 'needs_confirm', holds_secret: false }), done2)).toBe('confirm');
    expect(requiredScreen(status({ unreadable: true }), done2)).toBe('confirm');
  });

  it('shows nothing before the status is known, and nothing for an answer that is no status', () => {
    expect(requiredScreen(null, null)).toBeNull();
    expect(requiredScreen(undefined, null)).toBeNull();
    // An unknown command in a preview answers `[]`, a failed read gives a thing with no state: never the copy screen.
    expect(requiredScreen([] as unknown as PqStatus, null)).toBeNull();
    expect(requiredScreen({} as PqStatus, null)).toBeNull();
    expect(requiredScreen({ state: 7 } as unknown as PqStatus, null)).toBeNull();
  });

  it('skips the copy for a secret that came with its copy, and forces it for one made here or of unknown origin', () => {
    for (const origin of ['link', 'words', 'backup'] as const) {
      expect(requiredScreen(ready, null, { origin }), origin).toBeNull();
    }
    for (const origin of ['created', 'unknown'] as const) {
      expect(requiredScreen(ready, null, { origin }), origin).toBe('copy');
      // Dealt with for this generation: it still does not come back.
      expect(requiredScreen(status({ backup_generation: 2 }), done2, { origin }), origin).toBeNull();
    }
    // No origin told: today's rule.
    expect(requiredScreen(ready, null, {})).toBe('copy');
    expect(requiredScreen(ready, null)).toBe('copy');
    // A device that is to be confirmed is asked for the confirming whatever the origin.
    expect(requiredScreen(status({ state: 'needs_confirm', holds_secret: false }), null, { origin: 'link' })).toBe('confirm');
  });

  it('waits while the protection is being turned on, and offers no copy then', () => {
    const off = status({ state: 'off', holds_secret: false, generation: null });
    // `off` with nothing turning it on shows nothing.
    expect(requiredScreen(off, null)).toBeNull();
    expect(requiredScreen(off, null, { enabling: 'relays_unreachable' })).toBe('wait');
    expect(requiredScreen(off, null, { enabling: 'under_way', origin: 'created' })).toBe('wait');
    // Not the copy screen, whatever it would have been.
    expect(requiredScreen(ready, null, { enabling: 'under_way' })).toBe('wait');
    expect(requiredScreen(ready, null, { enabling: null })).toBe('copy');
    expect(requiredScreen(ready, null, { enabling: '' })).toBe('copy');
  });

  it('makes a key backup only from a secret this device holds', () => {
    expect(mayExport(ready)).toBe(true);
    expect(mayExport(status({ state: 'off', holds_secret: false }))).toBe(false);
    expect(mayExport(status({ holds_secret: false }))).toBe(false);
    expect(mayExport(status({ state: 'needs_confirm', holds_secret: false }))).toBe(false);
    expect(mayExport(status({ unreadable: true }))).toBe(false);
    expect(mayExport(status({ state: 'off', enabling: 'under_way' }))).toBe(false);
    expect(mayExport(status({ state: 'unpublished', enabling: 'relay_silent' }))).toBe(true);
    expect(mayExport(status({ state: 'off', enabling: 'relay_silent' }))).toBe(false);
    expect(mayExport(null)).toBe(false);
  });

  it('may be finished only with a copy of the secret of now, never by the other devices', () => {
    expect(mayFinish(ready)).toBe(false);
    expect(mayFinish(status({ backup_generation: 2 }))).toBe(true);
    expect(mayFinish(status({ escrow_generation: 2 }))).toBe(true);
    // A copy made before the latest key carries no protection.
    expect(mayFinish(status({ backup_generation: 1, backup_predates: true }))).toBe(false);
    expect(mayFinish(status({ escrow_generation: 0 }))).toBe(false);
    expect(mayFinish(status({ state: 'needs_confirm', backup_generation: 2 }))).toBe(false);
    expect(mayFinish(null)).toBe(false);
    expect(copyKept(status({ backup_generation: 0 }))).toBe(false);
  });

  it('may be finished only after the tick when a key backup is shown, even if the status already counts the copy', () => {
    const kept = status({ backup_generation: 2 });
    expect(mayFinish(kept, true)).toBe(true);
    // The line is made (the status counts it), the person has not said it is kept.
    expect(mayFinish(kept, false)).toBe(false);
  });

  it('counts the 12 words only when they carry the secret of now: words of before the protection are issued anew on the screen', () => {
    expect(wordsKept(status({ escrow_generation: 2 }))).toBe(true);
    // Issued before 5.3.0: the escrow carries no secret (0) or one of an older generation.
    expect(wordsKept(status({ escrow_generation: 0 }))).toBe(false);
    expect(wordsKept(status({ escrow_generation: 1, escrow_predates: true }))).toBe(false);
    expect(wordsKept(ready)).toBe(false);
    expect(wordsKept(null)).toBe(false);
    // A key backup is not the words: the step of the words still offers them, and «Done» is open by the backup.
    expect(wordsKept(status({ backup_generation: 2 }))).toBe(false);
    expect(copyKept(status({ backup_generation: 2 }))).toBe(true);
  });

  it('keeps «Done» shut while the 12 words are on their card, though a copy already counts', () => {
    const byLine = status({ backup_generation: 2 });
    // The screen asks `mayFinish(status, !lineWaiting && !wordsWaiting)`: words on their card make it false.
    const ask = (lineWaiting: boolean, wordsWaiting: boolean) => mayFinish(byLine, !lineWaiting && !wordsWaiting);
    expect(ask(false, true)).toBe(false);
    expect(ask(true, false)).toBe(false);
    expect(ask(false, false)).toBe(true);
  });
});

describe('the last step of the screen: the vault made before 5.3.0 (row 233 of §11)', () => {
  const vault = (v: string, over: { closed?: boolean; bound?: boolean } = {}) => status({ vault: { vault: v, closed: false, exposed: [], bound: true, moved_at: 0, ...over } });

  it('is said of a vault of Veydan Cloud the update only wrapped again, as its module told the messenger', () => {
    expect(vaultStepLeft(vault('v1'))).toBe(true);
    expect(vaultStepLeft(vault('rewrapped'))).toBe(true);
    // A note of an older side has no `bound`: missing never means «left».
    expect(vaultStepLeft(status({ vault: { vault: 'v1', closed: false } }))).toBe(true);
  });

  it('is not said of a vault made since, the person\'s own storage, no vault, one this device left, or a product without Cloud', () => {
    expect(vaultStepLeft(vault('v2', { closed: true }))).toBe(false);
    expect(vaultStepLeft(vault('v2'))).toBe(false);
    expect(vaultStepLeft(vault('rewrapped', { closed: true }))).toBe(false);
    expect(vaultStepLeft(vault('own'))).toBe(false);
    expect(vaultStepLeft(vault('none'))).toBe(false);
    expect(vaultStepLeft(vault('unknown'))).toBe(false);
    expect(vaultStepLeft(vault('v1', { bound: false }))).toBe(false);
    expect(vaultStepLeft(status({ vault: null }))).toBe(false);
    expect(vaultStepLeft(ready)).toBe(false);
    expect(vaultStepLeft(null)).toBe(false);
  });
});

describe('what a sign-out and a reset of the lock say of the protection key', () => {
  it('says the key leaves with a copy kept only when the 12 words or a key backup carry the secret of now', () => {
    expect(goneCopy(status({ backup_generation: 2 }))).toBe('kept');
    expect(goneCopy(status({ escrow_generation: 2 }))).toBe('kept');
    // A copy made before the latest key carries nothing of the key that leaves.
    expect(goneCopy(status({ backup_generation: 1, backup_predates: true }))).toBe('none');
    expect(goneCopy(status({ escrow_generation: 1, escrow_predates: true }))).toBe('none');
    expect(goneCopy(ready)).toBe('none');
  });

  it('says nothing where this device holds no secret, or before the status is read', () => {
    expect(goneCopy(status({ state: 'off', holds_secret: false }))).toBeNull();
    expect(goneCopy(status({ state: 'needs_confirm', holds_secret: false }))).toBeNull();
    expect(goneCopy(null)).toBeNull();
    expect(goneCopy(undefined)).toBeNull();
    expect(goneCopy({ nonsense: true } as unknown as PqStatus)).toBeNull();
  });
});

// F2, D4 of the QA of 2026-12-10: the copies are the account's, not the device's. A device the account was brought to
// (a link, a confirmation) knew nothing of the copies made before it came, and said «not made yet», «made before the last
// key», «no copy» — and pushed the person to reissue words that worked.
describe('the copies of the account, wherever they were made', () => {
  const linked = status({ origin: 'link', backup_predates: true });

  it('counts a copy another device of the account told of in its card', () => {
    const told = status({ origin: 'link', backup_predates: true, backup_elsewhere: 2, escrow_elsewhere: 2 });
    expect(lineKept(told)).toBe(true);
    expect(wordsKept(told)).toBe(true);
    expect(keptWhere(told, 'line')).toBe('elsewhere');
    expect(copyRow(told, 'words')).toBe('ok_elsewhere');
    expect(goneCopy(told)).toBe('kept');
    expect(mayFinish(told)).toBe(true);
    // A card that tells of a copy of an older secret, or of words without it, is no copy of the secret of now.
    expect(lineKept(status({ backup_elsewhere: 1 }))).toBe(false);
    expect(wordsKept(status({ escrow_elsewhere: 0 }))).toBe(false);
    expect(copyRow(status({ escrow_elsewhere: 0 }), 'words')).toBe('old');
  });

  it('decides the words by what this device knows of the one escrow, when it knows anything', () => {
    // This device wrote the words without the secret since: another card of before does not make them kept.
    expect(wordsKept(status({ escrow_generation: 0, escrow_elsewhere: 2 }))).toBe(false);
    expect(keptWhere(status({ escrow_generation: 2 }), 'words')).toBe('here');
  });

  it('says nothing is known, never «none» or «old», where the secret was brought and no device told of a copy', () => {
    expect(copyRow(linked, 'line')).toBe('unknown');
    expect(copyRow(linked, 'words')).toBe('unknown');
    expect(copyRow(status({ origin: 'words' }), 'words')).toBe('unknown');
    // No warning claims there is no copy of an account that may well have one.
    expect(goneCopy(linked)).toBeNull();
    // A device that made the secret knows: no copy is «none», one of before is «old».
    expect(copyRow(status({ origin: 'created' }), 'line')).toBe('none');
    expect(copyRow(status({ origin: 'created', backup_generation: 1, backup_predates: true }), 'line')).toBe('old');
    expect(goneCopy(status({ origin: 'created' }))).toBe('none');
    // One row known not to carry the secret is enough to warn.
    expect(goneCopy(status({ origin: 'link', backup_generation: 0, backup_predates: true }))).toBe('none');
  });

  it('tells the rows of words without the secret apart: trusted people, or words of before that a reissue settles', () => {
    expect(copyRow(status({ escrow_generation: 0, escrow_withheld: 'shares' }), 'words')).toBe('withheld');
    expect(copyRow(status({ escrow_generation: 0, escrow_withheld: 'shares_unknown' }), 'words')).toBe('old');
  });
});

// F2/D4 of the second QA of 2026-12-10: a device restored by the words said «not made yet» with «Make the key backup
// again» for minutes, until the card of the device that made one came with the sync — while the account had a backup of
// 5.2.4 too; and the line «a copy made before the protection… make it anew» stood over copies that all carried the key.
describe('what the card of the copies offers and warns of', () => {
  it('makes a copy again only over one known to be there without the key, makes one where none is known, else nothing', () => {
    expect(copyOffer('old', 'line')).toBe('msg_pq_reissue_line');
    expect(copyOffer('old', 'words')).toBe('msg_pq_reissue_words');
    // Words whose parts trusted people hold: new ones would go to them without the key too (row 277).
    expect(copyOffer('withheld', 'words')).toBeNull();
    // None known: made, not «again».
    expect(copyOffer('none', 'line')).toBe('msg_pq_line_make');
    expect(copyOffer('none', 'words')).toBe('msg_pq_save_words');
    for (const row of ['ok', 'ok_elsewhere', 'unknown', null] as const) {
      expect(copyOffer(row, 'line'), String(row)).toBeNull();
      expect(copyOffer(row, 'words'), String(row)).toBeNull();
    }
  });

  it('says a copy of before brings back the account but not the protection only where such a copy is known', () => {
    const rows = (...r: (CopyRow | null)[]) => oldCopyNote(r);
    expect(rows('ok', 'ok_elsewhere')).toBe(false);
    expect(rows('ok', 'none')).toBe(false);
    expect(rows('unknown', 'unknown')).toBe(false);
    expect(rows(null, 'ok')).toBe(false);
    expect(rows('withheld', 'ok')).toBe(false);
    expect(rows('ok', 'old')).toBe(true);
    expect(rows('old', 'ok')).toBe(true);
    // The row of the words is not shown without Cloud: its «old» says nothing then.
    expect(rows(null, 'none')).toBe(false);
  });

  it('reads the restored device of the QA honestly: the words here, the backup not known yet, then made elsewhere', () => {
    // Restored by the 12 words that carry the key; this device made no backup, no card told of one yet.
    const restored = status({ origin: 'words', escrow_generation: 2 });
    expect(copyRow(restored, 'words')).toBe('ok');
    expect(copyRow(restored, 'line')).toBe('unknown');
    expect(copyOffer(copyRow(restored, 'line'), 'line')).toBeNull();
    // A device that made the secret itself (protection turned on after a restore by words of before): «none» known,
    // which the card words as not made here and nothing known from the others yet, with a backup to make, not to remake.
    const made = status({ origin: 'created', escrow_generation: 2 });
    expect(copyRow(made, 'line')).toBe('none');
    expect(copyOffer(copyRow(made, 'line'), 'line')).toBe('msg_pq_line_make');
    expect(oldCopyNote([copyRow(made, 'words'), copyRow(made, 'line')])).toBe(false);
    // The card of the other device came: made elsewhere.
    expect(copyRow({ ...made, backup_elsewhere: 2 }, 'line')).toBe('ok_elsewhere');
  });
});

// Rows 276, 277 of §11 of internal/pq-plan.md (the live check of 2026-12-12): an account updated from 5.2.4 with trusted
// people was led to issue a seed phrase that carried no key, and «Копии для восстановления» offered the same circle.
describe('words that new words would not mend', () => {
  it('turns the screen to the key backup only while new words would carry no key either', () => {
    expect(wordsWithheld(status({ escrow_generation: 0, escrow_withheld: 'shares' }))).toBe(true);
    // Any other word: new words carry the key, and the screen offers them.
    for (const why of ['shares_unknown', 'answers', 'set_before_protection', null]) {
      expect(wordsWithheld(status({ escrow_generation: 0, escrow_withheld: why })), String(why)).toBe(false);
    }
    // Words in force that carry the key settle it. What this device noted of them decides over another device's card,
    // as `wordsKept` reads it.
    expect(wordsWithheld(status({ escrow_generation: 2, escrow_withheld: 'shares' }))).toBe(false);
    expect(wordsWithheld(status({ escrow_generation: 0, escrow_withheld: 'shares', escrow_elsewhere: 2 }))).toBe(true);
    expect(wordsWithheld(status({ escrow_generation: null, escrow_withheld: null, escrow_elsewhere: 2 }))).toBe(false);
    expect(wordsWithheld(null)).toBe(false);
  });

  it('leads the row to the steps of the vault only where this device is bound to a vault of Veydan Cloud', () => {
    const vault = (v: string, bound = true) => ({ vault: v, closed: false, exposed: ['escrow_shares'], bound, moved_at: 0 });
    const withheld = (v: ReturnType<typeof vault> | null) => status({ escrow_generation: 0, escrow_withheld: 'shares', vault: v });
    for (const v of ['v1', 'rewrapped', 'v2']) expect(withheldFix(withheld(vault(v))), v).toBe(true);
    // The person's own storage and no vault have no steps; a device bound to none, or told nothing yet, neither.
    for (const v of ['own', 'none', 'unknown']) expect(withheldFix(withheld(vault(v))), v).toBe(false);
    expect(withheldFix(withheld(vault('v2', false)))).toBe(false);
    expect(withheldFix(withheld(null))).toBe(false);
    // Only for that row: words of before are issued anew as ever.
    expect(withheldFix(status({ escrow_generation: 0, escrow_withheld: 'shares_unknown', vault: vault('v2') }))).toBe(false);
  });
});

// F18 of the QA of 2026-12-10: words written without the key while nobody is known to hold a part of them were said to
// be held by trusted people, and «Done» stayed shut for seconds after the check of the three words.
describe('the screen of the protection, the words written without the key', () => {
  it('says trusted people hold parts of them only when they do; otherwise it leads to new words', () => {
    expect(withheldNote(status({ escrow_generation: 0, escrow_withheld: 'shares' }))).toBe('msg_pq_words_withheld');
    for (const why of ['shares_unknown', 'answers', 'set_before_protection']) {
      expect(withheldNote(status({ escrow_generation: 0, escrow_withheld: why })), why).toBe('msg_pq_words_reissue');
    }
    expect(withheldNote(ready)).toBeNull();
    expect(withheldNote(status({ escrow_generation: 2, escrow_withheld: 'shares' }))).toBeNull();
    expect(withheldNote(null)).toBeNull();
  });

  it('lets «Done» go once the status says the words in force carry the key, while the rest is finished behind it', () => {
    const before = status({ escrow_generation: 0, escrow_withheld: 'shares_unknown' });
    const after = status({ escrow_generation: 2 });
    expect(copyWaits(before, false, true)).toBe(true);
    expect(copyWaits(after, false, true)).toBe(false);
    expect(mayFinish(after, !copyWaits(after, false, true))).toBe(true);
    // A key backup shown and not ticked holds it whatever the status says (D3 of the second pass: «Saved» after the tick).
    expect(copyWaits(status({ backup_generation: 2 }), true, false)).toBe(true);
  });
});

// F1 of the QA of 2026-12-10: the screen covered the first start, and a restore showed three things at once.
describe('when the screen of the protection may stand over the app', () => {
  const free: RequiredOpenWhy = { wizard: false, unpacking: false, backupShown: false, backupOwed: false, away: false, inCall: false, identity: true, unlocked: true };

  it('stands only alone: never over the first start, the unpacking of a restore, or a backup just shown', () => {
    expect(requiredOpen('copy', free)).toBe(true);
    expect(requiredOpen('confirm', free)).toBe(true);
    // backupOwed: the app closed on the copy of a new key before it was said to be kept (F1 of the second QA).
    for (const busy of ['wizard', 'unpacking', 'backupShown', 'backupOwed', 'away', 'inCall'] as const) {
      expect(requiredOpen('copy', { ...free, [busy]: true }), busy).toBe(false);
    }
    expect(requiredOpen('copy', { ...free, unlocked: false })).toBe(false);
    expect(requiredOpen('copy', { ...free, identity: false })).toBe(false);
    expect(requiredOpen(null, free)).toBe(false);
  });
});

describe('what «Done» stored', () => {
  it('is read as a generation, and anything else is no done screen', () => {
    expect(parseDone('{"generation":2}')).toEqual({ generation: 2 });
    expect(parseDone('1')).toBeNull();
    expect(parseDone('{"generation":"2"}')).toBeNull();
    expect(parseDone('not json')).toBeNull();
    expect(parseDone(null)).toBeNull();
  });
});

describe('the strip of a device that is not confirmed', () => {
  it('has a count only together with its state', () => {
    expect(unconfirmedStrip(status({ pending: 7 }))).toBeNull();
    expect(unconfirmedStrip(null)).toBeNull();
    expect(unconfirmedStrip(status({ state: 'needs_confirm', holds_secret: false, pending: 7 }))).toEqual({ waiting: 7 });
    expect(unconfirmedStrip(status({ state: 'needs_confirm', holds_secret: false, pending: 0 }))).toEqual({ waiting: 0 });
  });
});

describe('the marks', () => {
  it('read `shown`, not `protected`', () => {
    expect(markShown({ protected: true, shown: false })).toBe(false);
    expect(markShown({ protected: false, shown: true })).toBe(true);
    expect(markShown(null)).toBe(false);
  });

  it('of a group, only where the group applies: a public group has none', () => {
    expect(markShown({ protected: true, shown: true }, false)).toBe(false);
    expect(markShown({ protected: true, shown: true }, true)).toBe(true);
  });

  it('mark a message quietly: only one sealed without the layer, in a chat that is marked', () => {
    expect(classicalInProtected('classical', true)).toBe(true);
    expect(classicalInProtected('hybrid', true)).toBe(false);
    expect(classicalInProtected(undefined, true)).toBe(false);
    expect(classicalInProtected(null, true)).toBe(false);
    // In a chat with no mark every message is classical: marking each would be noise.
    expect(classicalInProtected('classical', false)).toBe(false);
  });
});

describe('a refused send keeps what it was', () => {
  const msg = (id: string) => ({ id });

  it('an edit stays an edit: the mode is kept on a refusal and goes only when the edit was taken', async () => {
    let editing: { id: string } | null = msg('m1');
    const clear = () => { editing = null; };
    await expect(editKeeping(() => editing, clear, 'm1', () => Promise.reject(new Error('pq_peer_key_unknown')))).rejects.toThrow();
    expect(editing).toEqual({ id: 'm1' });
    await editKeeping(() => editing, clear, 'm1', () => Promise.resolve());
    expect(editing).toBeNull();
    // Another message was picked for editing meanwhile: its mode is not touched.
    editing = msg('m2');
    await editKeeping(() => editing, clear, 'm1', () => Promise.resolve());
    expect(editing).toEqual({ id: 'm2' });
  });

  it('an answer stays an answer: the quote comes back on a refusal, unless another was chosen or an edit began', async () => {
    let replyTo: { id: string } | null = msg('q1');
    let editing: unknown = null;
    const set = (m: { id: string } | null) => { replyTo = m; };
    const quoted = replyTo;
    await expect(replyKeeping(quoted, () => replyTo, () => editing, set, () => Promise.reject(new Error('x')))).rejects.toThrow();
    expect(replyTo).toEqual({ id: 'q1' });
    // Sent: the quote is gone.
    await replyKeeping(quoted, () => replyTo, () => editing, set, () => Promise.resolve());
    expect(replyTo).toBeNull();
    // The person began to edit while it was refused: no quote beside an edit.
    replyTo = msg('q1');
    await expect(replyKeeping(quoted, () => replyTo, () => editing, set, async () => { editing = msg('m9'); throw new Error('x'); })).rejects.toThrow();
    expect(replyTo).toBeNull();
  });

  it('a refused file brings the quote back, also when the files before it had gone', async () => {
    let replyTo: { id: string } | null = msg('q1');
    const set = (m: { id: string } | null) => { replyTo = m; };
    const quoted = replyTo;
    const sent: string[] = [];
    await expect(replyKeeping(quoted, () => replyTo, () => null, set, async () => {
      sent.push('file1');
      expect(replyTo).toBeNull();
      throw new Error('pq_peer_key_unknown');
    })).rejects.toThrow();
    expect(replyTo).toEqual({ id: 'q1' });
    // A text sent after the files that failed: the quote is back for the second try.
    replyTo = msg('q1');
    await expect(replyKeeping(quoted, () => replyTo, () => null, set, async () => { sent.push('file1'); sent.push('file2'); throw new Error('x'); })).rejects.toThrow();
    expect(replyTo).toEqual({ id: 'q1' });
  });

  it('the field takes its text back after a refusal of a send or of an edit that is still on, never into a cancelled edit', () => {
    expect(restoresText('', false, false)).toBe(true);
    expect(restoresText('', true, true)).toBe(true);
    expect(restoresText('', true, false)).toBe(false);
    // The person typed something else meanwhile.
    expect(restoresText('more', false, false)).toBe(false);
  });
});

describe('the word that came for a refused send', () => {
  it('is told only to a chat whose send waits, and only once', () => {
    let w = watchStart(0);
    // A word comes while nothing waits: nothing to tell.
    w = watchHeard(w, 1);
    expect(w).toEqual({ waits: false, came: false, seen: 1 });
    w = watchRefused(w, true);
    expect(w.waits).toBe(true);
    w = watchHeard(w, 2);
    expect(w).toEqual({ waits: false, came: true, seen: 2 });
    // The same count again is nothing new.
    expect(watchHeard(w, 2)).toBe(w);
  });

  it('is not told for a refusal that no word lifts, and is cleared by the next send', () => {
    let w = watchRefused(watchStart(0), false);
    w = watchHeard(w, 1);
    expect(w.came).toBe(false);
    w = watchHeard(watchRefused(watchStart(0), true), 1);
    expect(w.came).toBe(true);
    expect(watchRefused(w, true).came).toBe(false);
  });

  it('starts again in another chat: what its peer said before is not news', () => {
    let w = watchHeard(watchRefused(watchStart(0), true), 1);
    expect(w.came).toBe(true);
    w = watchStart(5);
    expect(w).toEqual({ waits: false, came: false, seen: 5 });
    expect(watchHeard(w, 5)).toBe(w);
  });
});

describe('the wait that must not trap the person', () => {
  const off = status({ state: 'off', holds_secret: false, generation: null });

  it('offers «Later» where the wait has no end in sight, and after ten seconds for any wait', () => {
    expect(mayPostponeWait(status({ ...off, enabling: 'relays_unreachable' }), false)).toBe(true);
    expect(mayPostponeWait(status({ ...off, enabling: 'relay_silent', enabling_relays: ['a.example'] }), false)).toBe(true);
    // A short wait of a moment is just waited out; once it is slow, «Later» appears.
    expect(mayPostponeWait(status({ ...off, enabling: 'waiting' }), false)).toBe(false);
    expect(mayPostponeWait(status({ ...off, enabling: 'waiting' }), true)).toBe(true);
    // Nothing waits: nothing to put off.
    expect(mayPostponeWait(off, true)).toBe(false);
    expect(mayPostponeWait(status({ ...off, enabling: null }), true)).toBe(false);
  });

  it('names the silent servers without their scheme, and says nothing of them otherwise', () => {
    const silent = status({ ...off, enabling: 'relay_silent', enabling_relays: ['wss://a.example/', 'b.example'] });
    expect(enablingRelays(silent)).toEqual(['a.example', 'b.example']);
    expect(waitKey(silent)).toEqual({ key: 'msg_pq_enabling_silent', names: 'a.example, b.example' });
    // Silent with no name told, and unreachable: no server answers, so whether the account has the protection is
    // not known — the device turns it on or is to be confirmed once one does (W-2 of the third QA of 2026-12-10).
    expect(waitKey(status({ ...off, enabling: 'relay_silent' }))).toEqual({ key: 'msg_pq_enabling_offline' });
    expect(waitKey(status({ ...off, enabling: 'relays_unreachable' }))).toEqual({ key: 'msg_pq_enabling_offline' });
    expect(waitKey(status({ ...off, enabling: 'waiting' })).key).toBe('msg_pq_enabling_text');
  });

  // W-2 of the third QA of 2026-12-10: an account that came by its key offline, with the protection on its other
  // devices, read «Turning the protection on… No connection to the servers» — though this device is to be confirmed.
  it('does not say the protection is being turned on while no server can tell whether the account has it', () => {
    expect(waitTitle(status({ ...off, enabling: 'relays_unreachable' }))).toBe('msg_pq_enabling_offline_title');
    expect(waitTitle(status({ ...off, enabling: 'relay_silent' }))).toBe('msg_pq_enabling_offline_title');
    expect(waitTitle(status({ ...off, enabling: 'relay_silent', enabling_relays: ['a.example'] }))).toBe('msg_pq_enabling_title');
    expect(waitTitle(status({ ...off, enabling: 'waiting' }))).toBe('msg_pq_enabling_title');
    // The key of an unpublished device works here: its strip says only that the servers do not answer.
    expect(waitKey(status({ state: 'unpublished', enabling: 'relays_unreachable' }))).toEqual({ key: 'msg_pq_enabling_relays' });
  });

  it('draws the strip only for a wait that was put off, and shows nothing for `off` that waits for nothing', () => {
    const w = status({ ...off, enabling: 'relays_unreachable' });
    expect(waitStrip(w, 'relays_unreachable')).toBe(true);
    // Not put off, or put off for another word: the screen is the one that speaks.
    expect(waitStrip(w, null)).toBe(false);
    expect(waitStrip(w, 'relay_silent')).toBe(false);
    expect(waitStrip(status({ ...off, enabling: null }), 'relays_unreachable')).toBe(false);
    expect(requiredScreen(status({ ...off, enabling: null }), null, { enabling: null })).toBeNull();
  });
});

describe('the copies the events tell', () => {
  it('puts a copy of the secret of now in, so the screen turns to «saved» at once', () => {
    const before = status({ escrow_generation: 1, escrow_predates: true });
    expect(copyKept(before)).toBe(false);
    const after = applyCopies(before, { backup_generation: null, escrow_generation: 2 });
    expect(after.escrow_generation).toBe(2);
    expect(after.escrow_predates).toBe(false);
    expect(copyKept(after)).toBe(true);
    // A copy of an older secret still predates it; a generation not told stays as it was.
    const old = applyCopies(ready, { escrow_generation: 1 });
    expect(old.escrow_predates).toBe(true);
    expect(applyCopies(status({ backup_generation: 2 }), { escrow_generation: 2 }).backup_generation).toBe(2);
  });

  it('asks for the copy screen again when a secret taken by itself forgot both copies', () => {
    const kept = status({ backup_generation: 2 });
    expect(requiredScreen(kept, done2)).toBeNull();
    // As the runtime tells it (`pq_copies_forgotten`): both marks gone, and said to be forgotten.
    const forgotten = applyCopies(kept, { backup_generation: null, escrow_generation: null, copies_forgotten: true });
    expect(copiesForgotten(forgotten)).toBe(true);
    expect(requiredScreen(forgotten, done2)).toBe('copy');
    // Whatever way the secret came: both copies gone after «Done» is a screen again.
    expect(requiredScreen(forgotten, done2, { origin: 'words' })).toBe('copy');
    // `0` is «a copy without the secret», not «none known».
    expect(copiesForgotten(status({ backup_generation: 0 }))).toBe(false);
    // A copy noted again: the flag goes with it.
    const again = applyCopies(forgotten, { backup_generation: 2, escrow_generation: null, copies_forgotten: false });
    expect(copiesForgotten(again)).toBe(false);
    expect(requiredScreen(again, done2)).toBeNull();
  });

  // №3 of the review of 2026-12-12, the review of the seams: the messenger drops the note and its word together.
  it('takes the word of why away with an escrow told as none, and keeps it with one told', () => {
    const withheld = status({ escrow_generation: 0, escrow_predates: true, escrow_withheld: 'shares_unknown', escrow_elsewhere: 2 });
    expect(wordsKept(withheld)).toBe(false);
    const replaced = applyCopies(withheld, { backup_generation: null, escrow_generation: null, copies_forgotten: false });
    expect(replaced.escrow_withheld).toBeNull();
    expect(withheldNote(replaced)).toBeNull();
    expect(wordsKept(replaced)).toBe(true);
    expect(applyCopies(withheld, { escrow_generation: 0 }).escrow_withheld).toBe('shares_unknown');
    expect(applyCopies(withheld, { backup_generation: 2 }).escrow_withheld).toBe('shares_unknown');
  });

  it('does not ask again after «Done» when the forgotten copies are made up for by one another device told of', () => {
    const forgotten = status({ copies_forgotten: true, backup_elsewhere: 2 });
    expect(requiredScreen(forgotten, done2)).toBeNull();
    expect(requiredScreen(status({ copies_forgotten: true }), done2)).toBe('copy');
  });

  it('never reads missing marks as forgotten: only the runtime says so', () => {
    // A device that never noted a copy of its own (it was made on another device) has forgotten nothing.
    expect(copiesForgotten(ready)).toBe(false);
    expect(copiesForgotten(status({ copies_forgotten: false }))).toBe(false);
    // An event of an older side says nothing of it: what the status said stays.
    expect(applyCopies(status({ copies_forgotten: true }), { backup_generation: null }).copies_forgotten).toBe(true);
  });
});

// №1 of the review of 2026-12-12: a key backup made and not ticked counted as «Saved» once the screen was left and came
// back (another device confirmed, a call, the lock, the words): `lineWaiting` lived on the screen, and the mark of the
// copy was set when the line was made. The runtime counts it only after the tick now; the screen reads that alone.
describe('the step of the copy on the mandatory screen', () => {
  it('is not «Saved» and «Done» stays shut while the backup made waits for the tick', () => {
    // The backup is made: the runtime notes nothing, so the status is the status of before; the line is on the screen.
    expect(copyStep(ready, copyWaits(ready, true, false))).toEqual({ saved: false, finishable: false });
  });

  it('comes back with neither when the screen was left before the tick: the line is gone, the status has no copy', () => {
    const reopened = copyWaits(ready, false, false);
    expect(reopened).toBe(false);
    expect(copyStep(ready, reopened)).toEqual({ saved: false, finishable: false });
    expect(requiredScreen(ready, null, { origin: 'created' })).toBe('copy');
  });

  it('is «Saved» with «Done» open once the runtime counts the backup the person said is kept', () => {
    const kept = status({ backup_generation: 2 });
    expect(copyStep(kept, false)).toEqual({ saved: true, finishable: true });
    // Another line shown and not ticked holds both, whatever the status says.
    expect(copyStep(kept, true)).toEqual({ saved: false, finishable: false });
    expect(copyStep(null, false)).toEqual({ saved: false, finishable: false });
  });
});

// №2 of the review of 2026-12-12: «Make the key backup» on the card of the copies showed the line under `making &&
// !kept(line)`, and the mark set at the making hid it at once.
describe('the row of the key backup on the card of the copies', () => {
  it('keeps the backup being made under it until the person says it is kept, and says no copy is there before that', () => {
    const made = status({ origin: 'created' });
    expect(lineRow(made, false)).toEqual({ row: 'none', form: false, offer: 'msg_pq_line_make' });
    // Made, not ticked: the status is what it was, the form stays, nothing more is offered.
    expect(lineRow(made, true)).toEqual({ row: 'none', form: true, offer: null });
    // A card of another device comes meanwhile: the row says so, and the backup being made is not taken away.
    expect(lineRow({ ...made, backup_elsewhere: 2 }, true)).toEqual({ row: 'ok_elsewhere', form: true, offer: null });
    // Ticked: the runtime counts it; the card closes the form (`onkept`) and the row carries the key.
    expect(lineRow({ ...made, backup_generation: 2 }, false)).toEqual({ row: 'ok', form: false, offer: null });
  });
});

// №3 of the review of 2026-12-12: «Saved» and «Done» counted a copy made on another device, the rule of the screen did not
// — it saw only this device's own marks, and the screen came back after «Done», also after a restart.
describe('a copy made on another device', () => {
  it('closes the screen as one made here, and it does not come back', () => {
    for (const told of [{ escrow_elsewhere: 2 }, { backup_elsewhere: 2 }]) {
      const s = status({ origin: 'created', ...told });
      expect(requiredScreen(s, null, { origin: 'created' })).toBe('copy');
      expect(copyStep(s, false)).toEqual({ saved: true, finishable: true });
      // «Done» stores the generation; the screen is read again, and at the next start with the same flag.
      expect(requiredScreen(s, { generation: 2 }, { origin: 'created' })).toBeNull();
      expect(requiredScreen(s, parseDone(JSON.stringify({ generation: 2 })), { origin: 'created' })).toBeNull();
    }
  });

  it('counts the words written elsewhere over words of an older generation known here', () => {
    // This device wrote the words before the key of now; the phone issued new ones since, with the key.
    const s = status({ escrow_generation: 1, escrow_predates: true, escrow_elsewhere: 2 });
    expect(wordsKept(s)).toBe(true);
    expect(keptWhere(s, 'words')).toBe('elsewhere');
    // Words written here without the key decide for themselves (another card of before does not make them kept).
    expect(wordsKept(status({ escrow_generation: 0, escrow_elsewhere: 2 }))).toBe(false);
    // Words of the key of now written here are here.
    expect(keptWhere(status({ escrow_generation: 2, escrow_elsewhere: 2 }), 'words')).toBe('here');
  });
});

// №23 of the review of 2026-12-12: two devices turned the protection on at once; one made a copy, the other's key became
// the account's. The first, waiting for its confirmation, said at a sign-out that a copy was kept.
describe('the copies of a device that keeps a secret the account does not stand for', () => {
  const foreign = status({ state: 'needs_confirm', record_gen: 2, holds_secret: true, generation: 2 });

  it('are no copy of the account\'s key at a sign-out, whatever their number', () => {
    expect(foreignSecret(foreign)).toBe(true);
    expect(foreignSecret(ready)).toBe(false);
    expect(foreignSecret(status({ state: 'needs_confirm', holds_secret: false }))).toBe(false);
    // As the runtime tells it: the copies made here predate.
    const told = { ...foreign, backup_generation: 2, backup_predates: true, escrow_generation: 2, escrow_predates: true };
    expect(goneCopy(told)).toBe('none');
    // Even if a status said otherwise, the copies of this device do not count while it waits.
    const unsaid = { ...foreign, backup_generation: 2, escrow_generation: 2 };
    expect(lineKept(unsaid)).toBe(false);
    expect(wordsKept(unsaid)).toBe(false);
    expect(goneCopy(unsaid)).toBe('none');
    // A copy of the account's key another device told of is one: its key backup, or the one escrow of the words it
    // wrote since (what this device wrote of them carried its own secret).
    expect(goneCopy({ ...told, backup_elsewhere: 2 })).toBe('kept');
    expect(wordsKept({ ...told, escrow_elsewhere: 2 })).toBe(true);
    expect(keptWhere({ ...told, escrow_elsewhere: 2 }, 'words')).toBe('elsewhere');
    expect(keptWhere(told, 'line')).toBeNull();
  });

  it('stay no copy when an event tells of them again', () => {
    const after = applyCopies(foreign, { backup_generation: 2, escrow_generation: 2 });
    expect(after.backup_predates).toBe(true);
    expect(after.escrow_predates).toBe(true);
    expect(copyKept(after)).toBe(false);
    // On a holder the same event is a copy of the key of now.
    expect(copyKept(applyCopies(ready, { backup_generation: 2 }))).toBe(true);
  });
});

describe('the lines of a changed key among the messages', () => {
  const msg = (id: string, at: number) => ({ id, chat_id: 'dm:x', content_type: 'text', text: id, created_at: at }) as unknown as MessengerMessage;
  const list = [msg('a', 10), msg('b', 20), msg('c', 30)];

  it('puts each change among the messages by its time, as a system line', () => {
    const out = withKeyLines('dm:x', list, [{ from_gen: 2, to_gen: 2, at: 35 }, { from_gen: 1, to_gen: 2, at: 15 }]);
    expect(out.map((m) => m.id.startsWith('pq-key:') ? 'line' : m.id)).toEqual(['a', 'line', 'b', 'c', 'line']);
    const line = out[1];
    expect([line.content_type, line.text, line.created_at]).toEqual(['system', KEY_LINE_TEXT, 15]);
    expect(out.filter((m) => m.id.startsWith('pq-key:')).map((m) => m.id)).toEqual(['pq-key:15:1:2', 'pq-key:35:2:2']);
  });

  it('is the same list when nothing changed, and waits for older history before showing an older line', () => {
    expect(withKeyLines('dm:x', list, [])).toBe(list);
    const older = [{ from_gen: 1, to_gen: 2, at: 5 }];
    expect(withKeyLines('dm:x', list, older, true)).toBe(list);
    expect(withKeyLines('dm:x', list, older, false)).toHaveLength(4);
  });

  it('is for a chat of two only, never a group', () => {
    expect(keyLinePeer({ kind: 'dm', peer_pubkey: 'aa' })).toBe('aa');
    expect(keyLinePeer({ kind: 'group', peer_pubkey: 'aa' })).toBe('');
    expect(keyLinePeer({ kind: 'dm', peer_pubkey: null })).toBe('');
  });
});

describe('unpublished with the servers that do not answer', () => {
  const unpublished = status({ state: 'unpublished' });

  it('shows a quiet strip naming the silent servers, and no wait screen', () => {
    const silent = status({ state: 'unpublished', enabling: 'relay_silent', enabling_relays: ['wss://a.example/', 'b.example'] });
    expect(unpublishedStrip(silent)).toEqual({ key: 'msg_pq_enabling_silent', names: 'a.example, b.example' });
    expect(unpublishedStrip(status({ state: 'unpublished', enabling: 'relays_unreachable' }))).toEqual({ key: 'msg_pq_enabling_relays' });
    // The key works here: the wait screen of a device without the protection is never drawn for it.
    expect(requiredScreen(silent, null, { origin: 'link', enabling: 'relay_silent' })).toBeNull();
    expect(requiredScreen(silent, null, { origin: 'link', enabling: 'relays_unreachable' })).toBeNull();
  });

  it('shows nothing while it only waits, or when nothing waits', () => {
    expect(unpublishedStrip(status({ state: 'unpublished', enabling: 'waiting' }))).toBeNull();
    expect(unpublishedStrip(status({ state: 'unpublished', enabling: null }))).toBeNull();
    expect(unpublishedStrip(unpublished)).toBeNull();
    expect(unpublishedStrip(null)).toBeNull();
  });

  it('leaves the behaviour while off as it was', () => {
    const off = status({ state: 'off', holds_secret: false, generation: null, enabling: 'relay_silent', enabling_relays: ['a.example'] });
    expect(unpublishedStrip(off)).toBeNull();
    expect(requiredScreen(off, null, { enabling: 'relay_silent' })).toBe('wait');
    expect(waitStrip(off, 'relay_silent')).toBe(true);
    expect(waitStrip(status({ state: 'unpublished', enabling: 'relay_silent' }), 'relay_silent')).toBe(false);
  });
});

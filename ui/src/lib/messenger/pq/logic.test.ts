// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { MessengerMessage, PqStatus } from '../api';
import {
  classicalInProtected, copyKept, editKeeping, goneCopy, isDone, markShown, mayExport, mayFinish, parseDone, replyKeeping, requiredScreen, restoresText,
  unconfirmedStrip, unpublishedStrip, keyLinePeer, withKeyLines, KEY_LINE_TEXT, applyCopies, copiesForgotten, enablingRelays, mayPostponeWait, waitKey, waitStrip, waitTitle, watchHeard, watchRefused, watchStart, wordsKept,
  copyOffer, copyRow, copyWaits, keptWhere, lineKept, oldCopyNote, requiredOpen, withheldNote, vaultStepLeft, type CopyRow, type RequiredOpenWhy,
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
    expect(copyOffer('withheld', 'words')).toBe('msg_pq_reissue_words');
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
    const forgotten = applyCopies(kept, { backup_generation: null, escrow_generation: null });
    expect(copiesForgotten(forgotten)).toBe(true);
    expect(requiredScreen(forgotten, done2)).toBe('copy');
    // Whatever way the secret came: both copies gone after «Done» is a screen again.
    expect(requiredScreen(forgotten, done2, { origin: 'words' })).toBe('copy');
    // `0` is «a copy without the secret», not «none known».
    expect(copiesForgotten(status({ backup_generation: 0 }))).toBe(false);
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

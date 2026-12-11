// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { messengerError } from '../api';
import { mediaErrorText } from '../media/errors';
import { messengerTranslations } from '../i18n';

const en = messengerTranslations.en as Record<string, string>;

describe('the text of an error that is a word of the protection', () => {
  it('is its sentence wherever a screen shows `messengerError`: the invitation, the request, the scan, the card', () => {
    expect(messengerError({ code: 'other', message: 'pq_peer_key_unknown' })).toBe(en.msg_pq_err_pq_peer_key_unknown);
    expect(messengerError('pq_own_key_unknown')).toBe(en.msg_pq_err_pq_own_key_unknown);
  });

  it('is the sentence in a send of a message, an edit, a delete, a file and a reaction (they go through mediaErrorText)', () => {
    expect(mediaErrorText({ code: 'other', message: 'pq_peer_key_unknown' }, (k) => k)).toBe(en.msg_pq_err_pq_peer_key_unknown);
    expect(mediaErrorText('pq_own_key_unknown', (k) => k)).toBe(en.msg_pq_err_pq_own_key_unknown);
  });

  it('finds a word only as a whole word, and leaves every other error as it was', () => {
    // A word inside another word is no word, and the words of the device link are not worded here (the Cloud pages do it).
    expect(messengerError('xpq_off_ish')).toBe('xpq_off_ish');
    expect(messengerError({ code: 'other', message: 'link_expired' })).toBe('link_expired');
    expect(messengerError({ code: 'other', message: 'group_full' })).toBe('group_full');
    expect(messengerError(new Error('boom'))).toBe('boom');
  });

  it('is a sentence for a key backup that was not opened, as the import of an account shows it (the onboarding card)', () => {
    expect(messengerError({ code: 'other', message: 'backup_wrong_password' })).toBe(en.msg_pq_err_wrong_backup);
    expect(messengerError({ code: 'other', message: 'backup_not_backup' })).toBe(en.msg_pq_err_not_backup);
  });

  it('says the truth about a key that could not be checked: the network did not answer, not a promise to tell later', () => {
    expect(en.msg_pq_err_pq_peer_key_unknown).toContain('the network has not answered');
    expect((messengerTranslations.ru as Record<string, string>).msg_pq_err_pq_peer_key_unknown).toContain('сеть ещё не ответила');
    expect(en.msg_pq_err_pq_peer_key_unknown).not.toMatch(/told|notif/i);
    expect((messengerTranslations.ru as Record<string, string>).msg_pq_err_pq_peer_key_unknown).not.toContain('скажут');
  });
});

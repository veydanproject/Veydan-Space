// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import confirmSource from './PqConfirm.svelte?raw';
import requiredSource from './PqRequired.svelte?raw';
import { messengerTranslations } from '../i18n';
import { confirmWays } from './ways';

describe('the ways of «Confirm this device» (review of 2026-12-12)', () => {
  it('offers no link with the user’s own servers, and puts the key backup first (task 10)', () => {
    expect(confirmWays({ ownServers: false, cloud: true, unreadable: false })).toEqual(['device', 'line', 'words', 'anew']);
    expect(confirmWays({ ownServers: true, cloud: false, unreadable: false })).toEqual(['line', 'anew']);
    expect(confirmWays({ ownServers: true, cloud: true, unreadable: false })[0]).toBe('line');
  });

  it('offers the key made anew to one who has neither a device nor a copy, last (task 4)', () => {
    expect(confirmWays({ ownServers: false, cloud: false, unreadable: false }).at(-1)).toBe('anew');
    // A key that does not read has its own block of the same reset, with its own words.
    expect(confirmWays({ ownServers: false, cloud: false, unreadable: true })).not.toContain('anew');
  });

  it('shows the ways it computes, the tick before the reset, and the link of the other device only where it works', () => {
    expect(confirmSource).toContain("ways.includes('device')");
    expect(confirmSource).toContain("ways.includes('anew')");
    expect(confirmSource).toContain("$t('msg_pq_anew_warn')");
    expect(confirmSource).toContain('disabled={!sure || resetting} onclick={reset}');
    expect(requiredSource).toContain("messengerStore.serversMode === 'own'");
    expect(requiredSource).toContain("$t('msg_pq_confirm_other_own')");
  });

  it('says what is lost before the tick, in plain words of both languages', () => {
    const en = messengerTranslations.en as Record<string, string>;
    const ru = messengerTranslations.ru as Record<string, string>;
    // The messages that wait here, an old device, the old copies, the contacts.
    expect(en.msg_pq_anew_warn).toMatch(/never open/);
    expect(en.msg_pq_anew_warn).toMatch(/confirmed again/);
    expect(en.msg_pq_anew_warn).toMatch(/seed phrase or key backup/);
    expect(ru.msg_pq_anew_warn).toMatch(/не откроются/);
    expect(ru.msg_pq_anew_warn).toMatch(/подтвердить заново/);
    expect(ru.msg_pq_anew_warn).toMatch(/сид-фраза/);
    // Not the words of a key that does not read.
    expect(ru.msg_pq_anew_text).not.toBe(ru.msg_pq_reset_text);
  });
});

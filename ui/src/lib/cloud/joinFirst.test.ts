// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The step of the 12 words on a device signed in with its key alone while the vault of the account is there
// (QA 2026-12-10, F9): the device joins first; a join refused because it is to be confirmed offers the confirmation.

import { describe, expect, it } from 'vitest';
import { mockCommand, type SyncConfig } from '$lib/core/api';
import type { TranslationKey } from '$lib/core/i18n';
import { JoinFirst, joinRefusal, NEEDS_CONFIRM } from '$lib/cloud/joinFirst.svelte';
import stepSource from '$lib/cloud/RecoveryStep.svelte?raw';

const tr = (key: TranslationKey) => key;

/** A device that syncs nowhere, asked by the commands of sync; `join` answers the join of the vault. */
function device(probe: 'empty' | 'vault', joined = false, join: () => unknown = () => ({ joined: true })) {
  let kept = { backend: 'cloud', folder_path: '', s3: { endpoint: '', bucket: '' }, webdav: { url: '' }, profile_files: true } as SyncConfig;
  mockCommand('sync_status', () => ({ joined }));
  mockCommand('sync_get_config', () => kept);
  mockCommand('sync_set_config', (args: { cfg: SyncConfig }) => {
    kept = args.cfg;
  });
  mockCommand('sync_probe', () => probe);
  mockCommand('sync_join_vault', join);
}

describe('the words wait for the join (QA 2026-12-10, F9)', () => {
  it('are asked first to join only where the vault of the account is there and this device is in none', async () => {
    const first = new JoinFirst();
    device('vault');
    await first.look('none');
    expect(first.needed).toBe(true);
    // Bound already, or the storage holds no vault: the words as ever.
    await first.look('joined');
    expect(first.needed).toBe(false);
    device('empty');
    await first.look('none');
    expect(first.needed).toBe(false);
    device('vault', true);
    await first.look('none');
    expect(first.needed).toBe(false);
  });

  it('go on once the device joined, and lead to the confirmation when the join waits for it', async () => {
    const first = new JoinFirst();
    device('vault');
    await first.look('none');
    expect(await first.join(null, tr)).toBe(true);
    expect(first.needed).toBe(false);
    expect(first.unconfirmed).toBe(false);

    const refused = new JoinFirst();
    device('vault', false, () => {
      throw { code: 'other', message: `${NEEDS_CONFIRM}: the vault waits for this device to be confirmed`, request_id: null };
    });
    await refused.look('none');
    expect(await refused.join(null, tr)).toBe(false);
    expect(refused.needed).toBe(true);
    expect(refused.unconfirmed).toBe(true);
    // Never the raw text of the core.
    expect(refused.error).not.toContain(':');
  });

  it('say a refusal in words, and only a refusal of an unconfirmed device leads to the confirmation', () => {
    expect(joinRefusal({ code: NEEDS_CONFIRM, message: 'x', request_id: null }, tr).unconfirmed).toBe(true);
    const offline = joinRefusal({ code: 'transport', message: 'https://cloud.example/v1: timed out', request_id: null }, tr);
    expect(offline.unconfirmed).toBe(false);
    expect(offline.text).not.toContain('https://');
    // Not reached on the way: the words that it is offline (R2).
    expect(offline.text).toBe('settings_sync_cloud_unreached');
  });

  it('show «Show 12 words» only after the join, and the confirmation in its place (F9)', () => {
    expect(stepSource).toContain('first.needed');
    expect(stepSource).toContain('cloud_recovery_vault_found');
    expect(stepSource).toContain('CONFIRM_THIS_HREF');
  });
});

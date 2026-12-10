// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The words checked and being put in force (seconds: the escrow, the old words, the lock): every screen that confirms
// them says so in place of the card, as the screen of the protection does (PqWords), and where the screen does not move
// on by itself one line says they are saved once it ends (QA 2026-12-10 round 3, F18b).

import { describe, expect, it } from 'vitest';
import accessSource from './AccessList.svelte?raw';
import reissueSource from './ReissueForShares.svelte?raw';
import stepSource from './RecoveryStep.svelte?raw';

describe('the words being put in force (QA 2026-12-10 round 3, F18b)', () => {
  it('replace the card of the wizard with the line until the wizard goes on, and bring it back on a refusal', () => {
    const saving = stepSource.indexOf('{:else if saving}');
    expect(saving).toBeGreaterThan(-1);
    expect(saving).toBeLessThan(stepSource.indexOf('{:else if flow.words}'));
    expect(stepSource.slice(saving, stepSource.indexOf('{:else if flow.words}'))).toContain("$t('cloud_pq_words_saving')");
    expect(stepSource).toContain('if (await flow.confirmWords()) next();\n    else saving = false;');
  });

  it('replace the card of «Reissue Recovery Key» with the line, then say once that they are saved', () => {
    const saving = accessSource.indexOf('{#if saving}');
    expect(saving).toBeGreaterThan(-1);
    expect(saving).toBeLessThan(accessSource.indexOf('{:else if words}'));
    expect(accessSource.slice(saving, accessSource.indexOf('{:else if words}'))).toContain("$t('cloud_pq_words_saving')");
    // Saved only after the confirmation went through, and not while the card or another wait is on the screen.
    expect(accessSource).toContain('await load();\n      saved = true;');
    expect(accessSource).toContain('const savedShown = $derived(saved && !saving && !asking && !words && !waiting && !way && issued);');
    expect(accessSource).toContain("{#if savedShown}");
    expect(accessSource).toContain("$t('cloud_recovery_words_saved')");
  });

  it('replace the card of the reissue for the shares with the line; that screen moves on by itself', () => {
    expect(reissueSource).toContain("{#if step === 'words' && saving}");
    expect(reissueSource).toContain("$t('cloud_pq_words_saving')");
    expect(reissueSource).toContain("step = 'done';\n      ondone();");
  });
});

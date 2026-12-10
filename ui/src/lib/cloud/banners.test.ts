// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The banners of the cloud never lie on the buttons of a screen (QA 2026-12-10, F7 and D9).

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { WIZARD_COVER } from '$lib/core/onboarding/cover';
import bannersSource from '$lib/cloud/Banners.svelte?raw';
import alertSource from '$lib/cloud/RecoveryAlert.svelte?raw';

describe('the banners of the cloud', () => {
  it('step aside while the wizard of a phone covers the screen (F7)', () => {
    expect(bannersSource).toContain(`:global(html.${WIZARD_COVER}) .banners { visibility: hidden;`);
  });

  it('leave a phone page their room at its foot, so «Continue» scrolls out from under them (D9)', () => {
    expect(bannersSource).toContain("use:zone={isMobile ? '--zone-banners' : '--zone-cloud'}");
    // The page of a phone and its home both end below the column of the banners.
    const mobileCss = readFileSync(new URL('../core/styles/mobile.css', import.meta.url), 'utf8');
    const padded = mobileCss.match(/padding:[^;]*var\(--zone-banners, 0px\)[^;]*;/g) ?? [];
    expect(padded.length).toBeGreaterThanOrEqual(2);
  });

  it('say one notice once, and never warn the device that read the escrow itself (D9, F6)', () => {
    expect(alertSource).toContain('foldAlerts(alertsStore.warnings');
    expect(alertSource).toContain('alertsStore.dismissAll(ids)');
  });
});

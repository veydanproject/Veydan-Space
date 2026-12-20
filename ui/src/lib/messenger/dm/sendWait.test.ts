// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { kept, pressed } from './sendWait';
import composerSource from './Composer.svelte?raw';

describe('a send asked for while the attached loads', () => {
  it('is kept, not dropped', () => {
    expect(pressed('loading', false)).toBe('wait');
    // Nothing loads: the send goes (or is refused) as always.
    expect(pressed('ready', false)).toBe('send');
    expect(pressed(null, false)).toBe('send');
    // A composer that takes no send keeps none.
    expect(pressed('loading', true)).toBe('send');
  });

  it('goes with what loaded, and with nothing when the tray emptied', () => {
    expect(kept('loading')).toBe('wait');
    expect(kept('ready')).toBe('send');
    expect(kept(null)).toBe('drop');
  });

  it('is what the button and Enter of the composer do', () => {
    expect(composerSource).toContain("if (pressed(attached, disabled || tooLong) === 'wait') { sendWaits = true; return; }");
    expect(composerSource).toMatch(/onclick=\{press\}/);
    expect(composerSource).toMatch(/e\.preventDefault\(\); press\(\); \}/);
    // The button no longer looks off once the press is kept.
    expect(composerSource).toContain('class:off={!canSend && !sendWaits}');
  });
});

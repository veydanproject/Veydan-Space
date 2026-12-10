// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The wizard of a phone covers the screen: what floats over the app steps aside from its buttons (QA 2026-12-10, F7).

import { describe, expect, it } from 'vitest';
import { coverScreens, WIZARD_COVER } from './cover';
import wizardSource from './Wizard.svelte?raw';

describe('the wizard of a phone over the screen (QA 2026-12-10, F7)', () => {
  it('marks the page while it is shown, and takes the mark away when it goes', () => {
    const marks = new Set<string>();
    const root = { classList: { toggle: (name: string, on?: boolean) => (on ? marks.add(name) : marks.delete(name), !!on) } } as unknown as HTMLElement;
    coverScreens(true, root);
    expect(marks.has(WIZARD_COVER)).toBe(true);
    coverScreens(false, root);
    expect(marks.has(WIZARD_COVER)).toBe(false);
  });

  it('is marked by the wizard on a phone, and unmarked when the wizard goes', () => {
    expect(wizardSource).toMatch(/coverScreens\(isMobile && onboarding\.active && !onboarding\.hidden && !!step\)/);
    expect(wizardSource).toContain('return () => coverScreens(false)');
  });
});

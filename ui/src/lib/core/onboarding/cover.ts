// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/**
 * The class on <html> while the wizard of a phone covers the screen. The wizard lies under the sheets of the
 * phone (onboarding.css), and what floats over the screens of the app at the same height — the banners of the
 * cloud — lay on its buttons and took their taps (QA 2026-12-10, F7). What floats steps aside under this class,
 * as it does under the scanner (`html.scan-cover`).
 */
export const WIZARD_COVER = 'ob-cover';

/** The wizard of a phone is shown (`on`) or gone. */
export function coverScreens(on: boolean, root: Pick<HTMLElement, 'classList'> = document.documentElement): void {
  root.classList.toggle(WIZARD_COVER, on);
}

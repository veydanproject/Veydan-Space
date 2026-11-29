// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The light entry: the dictionary alone, no stores on the import path of i18n.
export { translations } from '$lib/communities/i18n';

/** The other languages (core/i18n.ts fetches a language's file when it is first shown). */
export const locales = import.meta.glob<{ desktop: Record<string, string>; mobile: Record<string, string> }>(
  '../locales/*.json',
  { import: 'default' },
);

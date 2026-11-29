// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { get } from 'svelte/store';
import { locale } from '$lib/core/i18n';

const collators = new Map<string, Intl.Collator>();

/** Nav order for folders, tags, profiles and workspaces. Follows the app language, not the OS. */
export function compareLabel(a: string, b: string): number {
  const lang = get(locale);
  let collator = collators.get(lang);
  if (!collator) {
    collator = new Intl.Collator(lang, { sensitivity: 'base', numeric: true });
    collators.set(lang, collator);
  }
  return collator.compare(a, b);
}

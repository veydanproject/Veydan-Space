// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Mobile-only routes (note editor stack, search, tags, tools, TOTP, sync settings).
import { redirect } from '@sveltejs/kit';
import { isDesktop } from '$lib/core/platform';

export const ssr = false;

export function load() {
  if (isDesktop) redirect(307, '/');
}

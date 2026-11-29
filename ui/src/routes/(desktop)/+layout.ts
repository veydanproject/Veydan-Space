// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Desktop-only routes (workspaces, proxies, terminal, files, quick capture).
import { redirect } from '@sveltejs/kit';
import { isMobile } from '$lib/core/platform';

export const ssr = false;

export function load() {
  if (isMobile) redirect(307, '/');
}

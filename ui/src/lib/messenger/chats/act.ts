// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// An action over a chat (pin, mute, mark read, archive), from the list of chats
// or from the menu of the open chat: a failure is one error toast that says
// which action failed, with «Повторить».

import { get } from 'svelte/store';
import { t, type TranslationKey } from '$lib/core/i18n';
import { toast } from '$lib/core/ui/toast.svelte';

export function act(failed: TranslationKey, run: () => Promise<unknown>): void {
  run().catch(() => toast.error((get(t) as (k: string) => string)(failed), { onAction: () => act(failed, run) }));
}

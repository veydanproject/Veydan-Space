// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The 12 words on the mandatory screen of the protection are this module's to issue and to put in force
// (internal/pq-plan.md D30): it gives them to the messenger through the messenger's seam when it starts and takes
// them back when it stops. While it gives none (absent from the product) the screen offers the key backup alone.

import { provideRecoveryWords } from '$lib/messenger/seams/words.svelte';
import PqWords from '$lib/cloud/PqWords.svelte';

let drop: (() => void) | null = null;

/** Part of `ModuleDef.start`; idempotent. */
export function takePqWords(): void {
  drop ??= provideRecoveryWords(PqWords);
}

/** Part of `ModuleDef.stop`. */
export function dropPqWords(): void {
  drop?.();
  drop = null;
}

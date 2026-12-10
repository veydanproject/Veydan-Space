// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { NameField } from './nameField.svelte';

describe('the name at the first start of an account brought from elsewhere (F20 of the QA of 2026-12-10)', () => {
  it('shows the name of the account as soon as it is known, until the person types', () => {
    let had = $state('');
    const field = new NameField(() => had);
    expect(field.value).toBe('');
    // The profile came a moment after the session started.
    had = 'Anna';
    expect(field.value).toBe('Anna');
    // The person's text is theirs from then on, an empty one too.
    field.value = 'Ann';
    had = 'Anna K';
    expect(field.value).toBe('Ann');
    field.value = '';
    expect(field.value).toBe('');
  });
});

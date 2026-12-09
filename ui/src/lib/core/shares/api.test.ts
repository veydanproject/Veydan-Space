// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { sharesApi } from './api';

describe('a share of another app in a plain browser', () => {
  it('is none: the inbox offers nothing to the chooser of a chat (it once took an empty list for a share without files)', async () => {
    expect(await sharesApi.take()).toBeNull();
  });
});

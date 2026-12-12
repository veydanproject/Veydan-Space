// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The line of a chat's error that came from the failed ask for earlier messages goes by itself when the
// connection is back; a line of another kind (a failed send, a refused file) stays until the person acts.

/** `error` with the line `earlier` (the text the failed ask put up) taken out; the rest, joined by lines, stays. */
export function withoutEarlierError(error: string, earlier: string): string {
  if (!earlier || !error) return error;
  if (error === earlier) return '';
  return error.split('\n').filter((l) => l !== earlier).join('\n');
}

// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the person is in the middle of, said by the modules to the core,
// which cannot import them: a call under way, an editor with unsaved
// changes or typed in lately. Each window tells the shell (store/
// update-required), and the update the network asks for waits for a moment
// free of both in every window before it takes the screen of a running app.

export type BusyKind = 'call' | 'editor';

const probes = new Set<{ kind: BusyKind; probe: () => boolean }>();

/** `probe` says whether the person is in the middle of `kind`; the returned function takes it back. */
export function registerBusy(kind: BusyKind, probe: () => boolean): () => void {
  const entry = { kind, probe };
  probes.add(entry);
  return () => {
    probes.delete(entry);
  };
}

/** Whether any module says the person is in the middle of `kind`. */
export function isBusy(kind: BusyKind): boolean {
  for (const { kind: k, probe } of probes) {
    if (k === kind && probe()) return true;
  }
  return false;
}

/** Typing this long ago still counts as typing (ms). */
export const TYPED_MS = 2 * 60_000;

let lastTyped = 0;
let hearing = false;

/** The person typed in this page (every key and input, once heard). */
export function typed(now = Date.now()) {
  lastTyped = now;
}

/** Since the first call, every key and input of this page counts as typing. */
function hearTyping() {
  if (hearing || typeof document === 'undefined') return;
  hearing = true;
  const now = () => typed();
  document.addEventListener('keydown', now, true);
  document.addEventListener('input', now, true);
}

/** Whether the person typed in this page within the last TYPED_MS. */
export function typedRecently(now = Date.now()): boolean {
  hearTyping();
  return lastTyped !== 0 && now - lastTyped < TYPED_MS;
}

/**
 * Whether a form differs from what it held when it was opened: `mark` keeps
 * what `read` gives then (call it once the form is filled), `dirty` compares.
 * Not marked yet: not dirty. A form that does not save on its own is busy
 * while dirty (store/update-required).
 */
export class FormMark<T> {
  private opened: string | null = null;
  constructor(private readonly read: () => T) {}

  mark() {
    this.opened = JSON.stringify(this.read());
  }

  dirty(): boolean {
    return this.opened !== null && JSON.stringify(this.read()) !== this.opened;
  }
}

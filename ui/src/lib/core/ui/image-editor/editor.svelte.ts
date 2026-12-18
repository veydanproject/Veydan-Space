// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/**
 * The picture editor as a service: `imageEditor.open({ src, name })` shows the
 * editor over the app (`ImageEditorHost.svelte`, mounted once per shell) and
 * resolves with the edited picture, or with `null` when the user left. Only
 * one editor is open at a time; a second `open` gets `null` at once.
 *
 * The editor holds a place of the history, so the phone's way back and the
 * browser's Back close it instead of leaving the chat under it. A way back
 * while there are unsaved changes asks first, as the ✕ does.
 *
 * The promise resolves only after the editor's place was given back: the
 * caller often closes a layer of its own right after (the media viewer goes
 * back once itself), and two backs asked together may go back once.
 */

import { get } from 'svelte/store';
import { t } from '$lib/core/i18n';
import { ask, confirmState } from '$lib/core/ui/confirm.svelte';
import { BACK_WAIT_MS } from '$lib/core/ui/back';
import { holdBack, type BackPlace, type SheetBackEnv } from '$lib/core/ui/sheetBack';
import type { EditSource, EditedImage } from './types';

const PLACE: BackPlace = 'imageEditor';

export class ImageEditorState {
  /** What is open, for the host component; null while closed. */
  current = $state.raw<EditSource | null>(null);

  private env: SheetBackEnv | undefined;
  private resolve: ((r: EditedImage | null) => void) | null = null;
  /** Lets the held place go; null when there is none (a back took it). */
  private release: (() => void) | null = null;
  private dirty = false;
  /** The question of the unsaved changes is on the screen. */
  private asking = false;

  /** `env` is the history, given to a test in its place of the browser's. */
  constructor(env?: SheetBackEnv) {
    this.env = env;
  }

  open(source: EditSource): Promise<EditedImage | null> {
    if (this.current) return Promise.resolve(null);
    this.dirty = false;
    this.current = source;
    this.hold();
    return new Promise((resolve) => {
      this.resolve = resolve;
    });
  }

  /** The screen tells whether there is anything to lose. */
  setDirty(dirty: boolean): void {
    this.dirty = dirty;
  }

  /** The user is done: closes and resolves with the picture. */
  done(result: EditedImage): void {
    void this.finish(result);
  }

  /** The user wants out (✕, Escape): asks first when there are unsaved changes. */
  async cancel(): Promise<void> {
    const session = this.current;
    if (!session) return;
    if (this.dirty && !(await this.discard(session))) return;
    if (this.current === session) await this.finish(null);
  }

  /** Closes with `null` whatever the changes (the screen failed to load). */
  abort(): Promise<void> {
    return this.finish(null);
  }

  /** The host is gone (the app locks): resolves `null` and lets the place go, waiting for nothing. */
  dismiss(): void {
    void this.finish(null, false);
  }

  private hold(): void {
    this.release = holdBack(() => void this.onBack(), this.env ?? PLACE);
  }

  /** A back popped the place: it is already gone. */
  private async onBack(): Promise<void> {
    const session = this.current;
    this.release = null;
    if (!session) return;
    if (!this.dirty) return void this.finish(null);
    // Staying open needs a place again; the question is asked over it.
    this.hold();
    // A back over the question is its «Отмена»: the picture stays, nothing is asked twice.
    if (this.asking) return confirmState.answer(false);
    if ((await this.discard(session)) && this.current === session) await this.finish(null);
  }

  private discard(session: EditSource): Promise<boolean> {
    const tr = get(t);
    this.asking = true;
    return ask({
      title: tr('imged_discard_title'),
      message: tr('imged_discard_text'),
      confirmLabel: tr('imged_discard_yes'),
      variant: 'danger',
      icon: 'trash-2',
    }).then((yes) => {
      this.asking = false;
      return yes && this.current === session;
    });
  }

  /** Closes, gives the place back (waiting for it when `wait`), and only then resolves. */
  private async finish(result: EditedImage | null, wait = true): Promise<void> {
    const resolve = this.resolve;
    if (!this.current || !resolve) return;
    const release = this.release;
    this.current = null;
    this.resolve = null;
    this.release = null;
    this.dirty = false;
    if (release) {
      if (wait) await this.letGo(release);
      else release();
    }
    resolve(result);
  }

  /** Lets the place go and waits for the `popstate` of that back, or for `BACK_WAIT_MS`. */
  private letGo(release: () => void): Promise<void> {
    const events = this.env?.events ?? (typeof window !== 'undefined' ? window : null);
    if (!events) {
      release();
      return Promise.resolve();
    }
    return new Promise((done) => {
      const arrived = () => {
        clearTimeout(timer);
        events.removeEventListener('popstate', arrived);
        done();
      };
      const timer = setTimeout(arrived, BACK_WAIT_MS);
      events.addEventListener('popstate', arrived);
      release();
    });
  }
}

export const imageEditor = new ImageEditorState();

// In a development build only: a browser preview or a headless check opens the editor by hand.
if (import.meta.env.DEV && typeof window !== 'undefined') {
  (window as unknown as { __veydanImageEditor: ImageEditorState }).__veydanImageEditor = imageEditor;
}

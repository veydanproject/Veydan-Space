// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Full-screen viewer state: one picture or video at a time, paged through
// the pictures and videos of its album.
//
// Opening the viewer is a step of history: the phone's way back (the gesture,
// the button) closes it instead of leaving the chat under it.

import { SvelteMap } from 'svelte/reactivity';
import { pushState } from '$app/navigation';
import { page } from '$app/state';

export interface ViewerItem {
  messageId: string;
  kind: 'image' | 'video';
  src: string;
  name: string;
  /** The file's size in bytes, as it was sent (a photo made smaller, a video written anew: that file's); shown beside its name. */
  size?: number;
  /** What stands for a video until it plays (its preview, the phone's frame); none: no mark of the webview either. */
  poster?: string | null;
  /** Writes its file to `dest` for «Save as»: a module whose files the messenger does not keep gives its own; none, the messenger's. */
  save?: (dest: string) => Promise<unknown>;
  /** Puts its file into the phone's gallery as `name` for «В галерею»: as `save`, a module's own; none, the messenger's. */
  toGallery?: (name: string) => Promise<unknown>;
}

class Viewer {
  /** Pictures and videos on this device, by message: a part of an album is paged to once it is here. */
  readonly here = new SvelteMap<string, ViewerItem>();
  item = $state<ViewerItem | null>(null);
  /** The album the shown one belongs to, in its order. */
  private album = $state<string[]>([]);
  /** The step of history opening made, while it is the current one. */
  private stepped = false;

  /** What can be paged through: the parts of the album that are here. */
  readonly items = $derived(this.album.map((id) => this.here.get(id)).filter((it): it is ViewerItem => !!it));
  readonly index = $derived(this.item ? this.items.findIndex((it) => it.messageId === this.item?.messageId) : -1);

  /** Shows `item`; `album` is the ids of its album's parts, in order (itself alone when none). */
  open(item: ViewerItem, album: string[] = [item.messageId]) {
    if (!this.item) {
      try { pushState('', { ...page.state, mediaViewer: true }); this.stepped = true; } catch { this.stepped = false; }
    }
    this.album = album.includes(item.messageId) ? album : [item.messageId];
    this.item = item;
  }

  /** The next (1) or the previous (-1) part of the album; nothing past its ends. */
  step(by: 1 | -1) {
    const next = this.items[this.index + by];
    if (this.index >= 0 && next) this.item = next;
  }

  /** The user closes it: back over the step it made, which closes it (`left`). */
  dismiss() {
    if (this.stepped && page.state.mediaViewer) history.back();
    else this.close();
  }

  /** History moved off the viewer's step (a back): it closes. */
  left() {
    if (this.item && this.stepped && !page.state.mediaViewer) this.close();
  }

  /** Closes it at once; a step it made stays in history, an ordinary page of the chat. */
  close() {
    this.item = null;
    this.album = [];
    this.stepped = false;
  }
}

export const viewer = new Viewer();

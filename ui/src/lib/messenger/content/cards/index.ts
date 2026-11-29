// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Which card draws which kind of link. The table has a row for every
// kind the runtime may answer with: a new kind without a card does not
// compile.

import type { Component } from 'svelte';
import type { LinkView } from '../../api';
import BridgeCard from './BridgeCard.svelte';
import CallNodeCard from './CallNodeCard.svelte';
import ContactCard from './ContactCard.svelte';
import GroupCard from './GroupCard.svelte';
import RecoverCard from './RecoverCard.svelte';
import ServerCard from './ServerCard.svelte';
import UnknownCard from './UnknownCard.svelte';
import WebCard from './WebCard.svelte';

export type LinkKind = LinkView['kind'];

type CardOf<K extends LinkKind> = Component<{ view: Extract<LinkView, { kind: K }>; text: string }>;

export const CARDS: { [K in LinkKind]: CardOf<K> } = {
  group: GroupCard,
  contact: ContactCard,
  vlink: BridgeCard,
  call_node: CallNodeCard,
  recover: RecoverCard,
  server: ServerCard,
  web: WebCard,
  unknown: UnknownCard,
  invalid: UnknownCard,
  // Drawn by LinkCard itself, which reaches the module owning channels
  // through the sections seam; this row is never used.
  channel: UnknownCard as unknown as CardOf<'channel'>,
};

/** What the text of a message shows in place of a link inside. */
export const ICONS: Record<LinkKind, string> = {
  group: 'users',
  contact: 'user',
  vlink: 'shield',
  call_node: 'network',
  recover: 'key',
  server: 'server-2',
  web: 'world',
  unknown: 'info',
  invalid: 'alert-triangle',
  channel: 'speakerphone',
};

/** The card of a view, to be given that view. */
export function cardOf(view: LinkView): Component<{ view: LinkView; text: string }> {
  return CARDS[view.kind] as Component<{ view: LinkView; text: string }>;
}

<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The text of a message, of a description, of anything a person wrote:
  words, links, and a card for what a link leads to. Every place that
  shows such a text shows it through here.

  `plain`: words only, nothing to press (a quoted message, a line of a list).
  `rich`: the blocks of a message written in Markdown, as the runtime
  parsed them; drawn by Markdown.svelte, unless `plain`.
  `highlight`: what the search of the conversation asked; the words it
  found are marked (in a Markdown message, in its plain words).
  `still`: links look as links and are words: no address, nothing to
  open them, the system's own menu for a link neither (SelectTextDialog).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { ICONS } from './cards';
  import LinkCard from './LinkCard.svelte';
  import Markdown from './Markdown.svelte';
  import { segmentsOf } from './markdown';
  import type { MdBlock } from '../generated/markdown';
  import { linkActions } from './actions';
  import { linkStore } from './linkStore.svelte';
  import { linksOf, tokenize } from './tokenize';
  import type { InternalLinkText } from './types';

  /** More links than this in one message get no cards of their own. */
  const MAX_CARDS = 3;

  interface Props {
    text: string;
    plain?: boolean;
    /** Links are shown; cards are not. */
    cards?: boolean;
    rich?: MdBlock[] | null;
    highlight?: string;
    still?: boolean;
  }
  let { text, plain = false, cards = true, rich = null, highlight = '', still = false }: Props = $props();

  const md = $derived(!plain && !!rich?.length);
  const segments = $derived(md ? segmentsOf(rich!) : tokenize(text));
  const links = $derived(plain || !cards ? [] : linksOf(segments).slice(0, MAX_CARDS));
  /** A message that is a link and nothing else is shown as its card alone. */
  const bare = $derived(!md && links.length === 1 && links[0].type === 'internal' && segments.every((s) => s.type !== 'text' || !s.text.trim()));

  /** What stands in the text in place of a link inside. */
  function label(link: InternalLinkText): { icon: string; text: string } {
    const v = linkStore.view(link);
    const short = link.length > 28 ? `${link.slice(0, 24)}…` : link;
    if (!v) return { icon: 'link', text: short };
    if (v.kind === 'group') return { icon: ICONS.group, text: v.name.trim() || $t('msg_group_unnamed') };
    if (v.kind === 'contact') return { icon: ICONS.contact, text: v.name.trim() || `${v.npub.slice(0, 12)}…` };
    return { icon: ICONS[v.kind], text: short };
  }

  function follow(e: MouseEvent, url: Parameters<typeof linkActions.openExternal>[0]) {
    e.preventDefault();
    void linkActions.follow(url);
  }
</script>

{#snippet words(str: string)}{#each tokenize(str, highlight) as s}{#if s.type === 'text'}{s.text}{:else if s.type === 'mark'}<mark>{s.text}</mark>{:else if s.type === 'external'}{#if plain}{s.text}{:else if still}<span class="link">{s.text}</span>{:else}<a href={s.url} rel="noreferrer noopener" onclick={(e) => follow(e, s.url)}>{s.text}</a>{/if}{:else}{@const l = label(s.link)}<span class="chip" title={s.text}><Icon name={l.icon} size={11} />{l.text}</span>{/if}{/each}{/snippet}

{#if md}
  <Markdown blocks={rich!} {words} {still} />
{:else if !bare}
  <span class="text">{@render words(text)}</span>
{/if}

{#if links.length}
  <div class="cards">
    {#each links as l (l.text)}<LinkCard link={l} />{/each}
  </div>
{/if}

<style>
  .text { font-size: var(--fs-body); line-height: var(--lh-body); white-space: pre-wrap; overflow-wrap: anywhere; user-select: text; }
  /* A word the search found: a yellow under it, in the text's own colour (on my bubble too). */
  mark { background: color-mix(in srgb, var(--warn) 40%, transparent); color: inherit; border-radius: 3px; }
  a, .link { color: var(--accent-text-2); text-decoration: underline; text-underline-offset: 2px; overflow-wrap: anywhere; }
  .chip {
    display: inline-flex; align-items: center; gap: 4px; vertical-align: baseline; max-width: 100%;
    padding: 0 6px; border-radius: var(--radius-pill); background: var(--surface-3); color: var(--accent-text-2);
    font-weight: var(--fw-semibold); white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  }
  /* As wide as its content, 320 to 420 (a file's and an album's width), so a
     long line in a card wraps there and does not widen the bubble past it;
     a phone's card is the bubble's width. */
  .cards { display: flex; flex-direction: column; gap: 6px; width: fit-content; min-width: min(320px, 100%); max-width: min(420px, 100%); }
  :global(.msg-m) .cards { width: 100%; max-width: 100%; }
  /* Touch: a long press opens the menu, so it must not start a selection. */
  @media (pointer: coarse) { .text { user-select: none; -webkit-user-select: none; } }
</style>

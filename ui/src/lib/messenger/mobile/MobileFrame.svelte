<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  One phone screen of the messenger: a bar with an optional back button,
  a title and actions, then the content. The root carries the host's
  `m-page` class only to take the height the mobile shell gives a page.
-->
<script lang="ts">
  import { onMount, type Snippet } from 'svelte';
  import '../shared/emoji/font.css';
  import { onKeyboard } from '../shared/keyboard';
  import { t } from '$lib/core/i18n';
  import HubButton from '$lib/core/ui/HubButton.svelte';
  import Icon from '$lib/core/Icon.svelte';
  import { markPhone } from '../shared/phone';
  import { PHONE_OS } from '../phone';

  interface Props {
    title?: string;
    onback?: () => void;
    /** Left of the title (badge, status dot). */
    lead?: Snippet;
    actions?: Snippet;
    /** `false` lets the content manage its own scrolling (chat). */
    scroll?: boolean;
    /** Hide the bar (the chat brings its own header). */
    bare?: boolean;
    /** The product's apps button left of the title (a tab of the bar, which has no logo). */
    hubButton?: boolean;
    children: Snippet;
  }
  let { title = '', onback, lead, actions, scroll = true, bare = false, hubButton = false, children }: Props = $props();

  // What the content mounts is laid out for a phone (shared/phone.ts).
  markPhone();

  // The keyboard covers the bottom of the screen: lift everything above it.
  let kb = $state(0);
  onMount(() => onKeyboard((inset) => (kb = inset)));
</script>

<div class="m-page msg-m" class:bare class:kb-open={kb > 0} class:ios={PHONE_OS === 'ios'} style:padding-bottom="{kb}px">
  {#if !bare}
    <header class="bar">
      {#if onback}
        <button class="ibtn" onclick={onback} aria-label={$t('common_back')}><Icon name="chevron-left" size={24} /></button>
      {/if}
      {#if hubButton && !onback}<HubButton />{/if}
      <h1>{title}</h1>
      {#if lead}{@render lead()}{/if}
      <span class="spacer"></span>
      {#if actions}{@render actions()}{/if}
    </header>
  {/if}
  <div class="content" class:scroll>
    {@render children()}
  </div>
</div>

<style>
  .msg-m { flex: 1; min-height: 0; display: flex; flex-direction: column; background: transparent; }
  /* A chat, a group, a channel bring their own head, glass over the conversation: no fade in. While a page's
     opacity is under 1 the WebView draws no blur behind that glass, the first 0.2 s the posts showed through it
     as if over the head, and then the head as if over them (ROO-558). */
  .msg-m.bare { animation: none; }
  .bar {
    display: flex; align-items: center; gap: var(--sp-1); flex-shrink: 0; min-height: 52px;
    padding: var(--sp-1) var(--sp-2); background: none; border-bottom: 0;
    --edge-l: var(--sp-2); --edge-r: var(--sp-2); --edge-t: var(--sp-1);
  }
  h1 { margin: 0; font-size: var(--fs-xl); font-weight: var(--fw-bold); letter-spacing: var(--ls-tight); line-height: var(--lh-tight); min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  h1:first-child { padding-left: var(--sp-2); }
  .spacer { flex: 1; }
  .bar :global(.ibtn), .ibtn {
    display: inline-flex; align-items: center; justify-content: center; width: 44px; height: 44px; flex-shrink: 0;
    border: none; border-radius: var(--radius); background: none; color: var(--text); padding: 0;
  }
  .bar :global(.ibtn:active), .ibtn:active { background: var(--surface-3); }
  .bar :global(.ibtn.accent) { color: var(--accent-text-2); }
  /* With the keyboard up the home-indicator inset is under the keyboard. */
  .kb-open { --sab: 0px; }
  /* iOS gives the whole height of the keyboard before the keyboard slides in: on the iPhone the page rises
     with it (about its time and curve) instead of jumping above it at once. */
  .msg-m.ios { transition: padding-bottom 260ms cubic-bezier(0.38, 0.7, 0.125, 1); }
  .content { position: relative; flex: 1; min-height: 0; display: flex; flex-direction: column; }
  .content.scroll { -webkit-mask-image: linear-gradient(to bottom, transparent, black var(--sp-5)); mask-image: linear-gradient(to bottom, transparent, black var(--sp-5)); overflow-y: auto; -webkit-overflow-scrolling: touch; padding: var(--sp-3) var(--sp-3) calc(var(--sp-5) + var(--sab, 0px)); gap: var(--sp-3); }
  /* Over the bottom bar the page dissolves too (24); the top edge is repeated, one mask holds both. */
  :global(.shell:not(.no-bar)) .content.scroll { -webkit-mask-image: linear-gradient(to bottom, transparent, black var(--sp-5), black calc(100% - var(--sp-6)), transparent); mask-image: linear-gradient(to bottom, transparent, black var(--sp-5), black calc(100% - var(--sp-6)), transparent); }
  /* The settings' panels are the desktop's cards: on a phone they take the
     look of the shell's own cards (mobile.css .m-card) and its tighter padding. */
  .content.scroll :global(.card) {
    max-width: none; width: 100%; padding: var(--sp-4);
    background: var(--pane-strong); border-color: var(--m-card-border, var(--border));
    border-radius: var(--radius-card); box-shadow: var(--m-card-shadow, none);
  }
</style>

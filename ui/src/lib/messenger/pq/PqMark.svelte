<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The mark of a chat or of a group in its header (internal/pq-plan.md, task 2е, row 24). It reads `shown`
  of `messenger_pq_chat_mark` / `_group_mark`, never `protected`. A group draws it only when it applies
  (a private group I am in): a public group has none, and a group with a bot is never protected, so it
  never reaches `shown`. A chat whose newest message of the peer came without the layer says why there is no
  mark, quietly, in the tooltip of a muted sign.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import type { PqMark } from '../api';
  import { markShown } from './logic';

  interface Props {
    mark: PqMark | null;
    /** Of a group: `applies` as `group.pq` told it; a public group passes false. */
    applies?: boolean;
    group?: boolean;
    /** Of a chat with a person: the safety code is checked and is the code of now (plan 7а). */
    verified?: boolean;
  }
  let { mark, applies = true, group = false, verified = false }: Props = $props();
  const title = $derived($t(group ? 'msg_pq_mark_group' : verified ? 'msg_pq_mark_chat_verified' : 'msg_pq_mark_chat'));

  const shown = $derived(markShown(mark, applies));
  const why = $derived(!shown && !group && !!mark?.peer_classical);
</script>

{#if shown}
  <span class="pq" {title} aria-label={title} role="img">
    <Icon name="shield-check" size={14} />
  </span>
{:else if why}
  <span class="pq off" title={$t('msg_pq_mark_peer_classical')} aria-label={$t('msg_pq_mark_peer_classical')} role="img">
    <Icon name="shield-off" size={14} />
  </span>
{/if}

<style>
  .pq { display: inline-flex; align-items: center; color: var(--accent-text); flex-shrink: 0; }
  .pq.off { color: var(--text-3); }
</style>

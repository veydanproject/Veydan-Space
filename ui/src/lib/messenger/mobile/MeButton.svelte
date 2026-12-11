<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- My avatar in the header of the phone's tabs: my profile and my key, the chat's other settings being in the app's settings (Space). A product made of this module alone (Veydan Chat) has no Settings in its bar: the shell gives it the app's settings to open here instead (context `app-settings`), the profile their first tab (entry/mobile). -->
<script lang="ts">
  import { getContext } from 'svelte';
  import type { Readable } from 'svelte/store';
  import { goto } from '$app/navigation';
  import { t } from '$lib/core/i18n';
  import AttentionDot from '$lib/core/ui/AttentionDot.svelte';
  import Avatar from '../contacts/Avatar.svelte';
  import { profileLabel } from '../api';
  import { messengerStore } from '../store.svelte';
  import { profileHref } from './routes';

  const app = getContext<{ href: string; label: Readable<string>; dot?: () => boolean } | undefined>('app-settings');
  const appLabel = app?.label;
</script>

<button class="me" onclick={() => goto(app?.href ?? profileHref())} aria-label={$appLabel ?? $t('msg_settings_tab_profile')}>
  <!-- The settings it opens ask for something at their top (a notice of a module): their dot, here at the avatar. -->
  <AttentionDot on={app?.dot?.() ?? false}>
    <Avatar url={messengerStore.ownProfile?.picture ?? null} label={profileLabel(messengerStore.ownProfile) || $t('msg_you')} seed={messengerStore.identity?.pubkey ?? null} size={34} />
  </AttentionDot>
</button>

<style>
  .me { display: inline-flex; padding: 5px; margin-right: 2px; --hit-r: calc(var(--edge-r, 0px) + 2px); border: none; border-radius: 50%; background: none; cursor: pointer; }
  .me:active { opacity: 0.8; }
</style>

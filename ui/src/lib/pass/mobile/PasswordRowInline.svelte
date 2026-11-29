<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The pass module's controls in a row of a note's context sheet for a
  password: copy the username, copy the password (through the lock).
-->
<script lang="ts">
  import Icon from '$lib/core/Icon.svelte';
  import { t } from '$lib/core/mobile/i18n';
  import { hasErrorCode } from '$lib/core/utils';
  import { appLock } from '$lib/core/lock/store.svelte';
  import { copied } from '$lib/core/ui/toast.svelte';
  import { api } from '$lib/pass/api';
  import { copySecret } from '$lib/pass/clipboard';
  import { passwordStore } from '$lib/pass/store/passwords.svelte';
  import VaultUnlock from '$lib/pass/components/VaultUnlock.svelte';

  let { id }: { id: string } = $props();

  const entry = $derived(passwordStore.list.find((e) => e.id === id));
  let unlockOpen = $state(false);
  let pendingCopy = $state(false);

  async function writeClipboard(value: string) {
    try {
      await navigator.clipboard.writeText(value);
    } catch {
      const el = document.createElement('textarea');
      el.value = value;
      el.setAttribute('readonly', '');
      el.style.position = 'fixed';
      el.style.left = '-9999px';
      document.body.appendChild(el);
      el.select();
      document.execCommand('copy');
      el.remove();
    }
  }

  async function copyUsername() {
    if (!entry?.username) return;
    await writeClipboard(entry.username);
    copied();
  }

  async function copyPassword() {
    if (appLock.locked) {
      pendingCopy = true;
      unlockOpen = true;
      return;
    }
    try {
      const value = (await api.passwords.reveal(id, 'password')).value;
      await copySecret(value);
    } catch (e) {
      if (hasErrorCode(e, 'vault_locked') || hasErrorCode(e, 'vault_mismatch') || hasErrorCode(e, 'decrypt_failed')) {
        pendingCopy = true;
        unlockOpen = true;
      }
    }
  }
</script>

{#if entry?.username}
  <button type="button" class="chev" onclick={copyUsername} aria-label={$t('ctx_action_copy_username')}>
    <Icon name="id" size={18} />
  </button>
{/if}
<button type="button" class="chev" onclick={copyPassword} aria-label={$t('ctx_action_copy_password')}>
  <Icon name={appLock.locked ? 'lock-square-rounded' : 'copy'} size={18} />
</button>
<VaultUnlock bind:open={unlockOpen} onunlocked={() => { if (!pendingCopy) return; pendingCopy = false; void copyPassword(); }} />

<style>
  .chev {
    display: inline-flex; align-items: center; justify-content: center;
    width: 40px; height: 44px; border: 0; background: transparent; color: var(--text-3);
  }
</style>

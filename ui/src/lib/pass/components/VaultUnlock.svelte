<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import Dialog from '$lib/core/ui/Dialog.svelte';
  import BottomSheet from '$lib/core/mobile/BottomSheet.svelte';
  import { t } from '$lib/core/i18n';
  import { isMobile } from '$lib/core/platform';
  import { appLock } from '$lib/core/lock/store.svelte';
  import { unlockErrorText } from '$lib/core/utils';

  interface Props {
    open: boolean;
    /** Runs after the vault password is accepted. */
    onunlocked: () => void;
  }

  let { open = $bindable(false), onunlocked }: Props = $props();

  let password = $state('');
  let wrong = $state(false);
  /** The words of the refusal: a wrong secret, or the wait after wrong ones (`lock_wait`). */
  let wrongText = $state('');
  let busy = $state(false);

  $effect(() => {
    if (!open) return;
    password = '';
    wrong = false;
  });

  function close() {
    open = false;
  }

  async function submit() {
    if (!password || busy) return;
    busy = true;
    wrong = false;
    try {
      await appLock.unlock(password);
      close();
      onunlocked();
    } catch (e) {
      wrong = true;
      wrongText = unlockErrorText(e);
      password = '';
    } finally {
      busy = false;
    }
  }
</script>

{#snippet form()}
  <form class="form" onsubmit={(e) => { e.preventDefault(); void submit(); }}>
    <input
      class:pin={appLock.status.kind === 'pin'}
      type={appLock.status.kind === 'pin' ? 'text' : 'password'}
      inputmode={appLock.status.kind === 'pin' ? 'numeric' : 'text'}
      pattern={appLock.status.kind === 'pin' ? '[0-9]*' : undefined}
      bind:value={password}
      aria-invalid={wrong || undefined}
      placeholder={$t('lock_password')}
      autocomplete="off"
      autocapitalize="off"
      spellcheck="false"
    />
    {#if wrong}<p class="error-msg">{wrongText || $t('lock_wrong')}</p>{/if}
    <button class="btn btn-primary" type="submit" disabled={!password || busy}>{$t('lock_unlock')}</button>
  </form>
{/snippet}

{#if isMobile}
  <BottomSheet {open} title={$t('lock_title')} onclose={close}>
    {@render form()}
  </BottomSheet>
{:else}
  <Dialog bind:open title={$t('lock_title')} onclose={close} width="360px">
    {@render form()}
  </Dialog>
{/if}

<style>
  .form { display: flex; flex-direction: column; gap: var(--sp-3); }
  input {
    width: 100%;
    min-height: 40px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface-3);
    color: var(--text);
    font: inherit;
  }
  .error-msg { margin: 0; }
  input.pin { -webkit-text-security: disc; }
</style>

<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { goto } from '$app/navigation';
  import { FormMark, registerBusy, typedRecently } from '$lib/core/ui/busy';
  import { page } from '$app/state';
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import type { TotpPreview } from '$lib/pass/types';
  import { api } from '$lib/pass/api';
  import { formatError } from '$lib/core/utils';
  import { directory } from '$lib/core/directory';
  import { t } from '$lib/core/mobile/i18n';
  import LabelField from '$lib/pass/mobile/LabelField.svelte';
  import TotpNoteLinks from '$lib/pass/components/TotpNoteLinks.svelte';
  import { syncTotpNotes } from '$lib/pass/totp-notes';
  import { totpStore } from '$lib/pass/store/totp.svelte';
  import CustomSelect from '$lib/core/ui/CustomSelect.svelte';
  import { onMount } from 'svelte';

  type Mode = 'manual' | 'uri';
  let mode = $state<Mode>('manual');

  let name = $state('');
  let issuer = $state('');
  let secret = $state('');
  let algorithm = $state('SHA1');
  let digits = $state(6);
  let period = $state(30);
  let advanced = $state(false);

  // Scanner hands the decoded otpauth link over via ?uri=
  const scanned = page.url.searchParams.get('uri') ?? '';
  let uri = $state(scanned);
  if (scanned) mode = 'uri';
  let preview = $state<TotpPreview | null>(null);

  let tags = $state<string[]>([]);
  let notes = $state<{ id: string; title: string }[]>([]);
  let noteIds = $state<string[]>([]);
  let error = $state('');
  let saving = $state(false);
  /** What the form holds, against what it was opened with (a scanned link included). */
  const form = new FormMark(() => ({ name, issuer, secret, algorithm, digits, period, uri, tags, noteIds }));
  form.mark();
  // The field the error is about: its line goes under it; any other above the button.
  const errField = $derived(
    !error ? '' : error === $t('totp_error_name') ? 'name' : error === $t('totp_error_secret') ? 'secret' : error === $t('totp_error_invalid') && mode === 'uri' ? 'uri' : '',
  );

  onMount(() => {
    // Notes to link come through the catalog; a product without them offers none.
    directory.get('note')?.ensureLoaded().then(() => {
      notes = directory.list('note').map((n) => ({ id: n.id, title: n.name }));
    }).catch(() => {});
  });

  // Live preview of a pasted otpauth link; parse errors stay silent until Save.
  $effect(() => {
    const value = uri.trim();
    if (mode !== 'uri' || !value.startsWith('otpauth://')) {
      preview = null;
      return;
    }
    api.totp.previewUri(value).then((p) => (preview = p)).catch(() => (preview = null));
  });

  async function save() {
    error = '';
    if (mode === 'manual') {
      if (!name.trim()) return (error = $t('totp_error_name'));
      if (!secret.trim()) return (error = $t('totp_error_secret'));
    } else if (!uri.trim()) {
      return (error = $t('totp_error_invalid'));
    }

    saving = true;
    try {
      const created = await api.totp.add(
        mode === 'manual'
          ? { name: name.trim(), issuer: issuer.trim() || null, secret, algorithm, digits, period, tags }
          : { name: name.trim(), issuer: issuer.trim() || null, uri: uri.trim(), tags },
      );
      await syncTotpNotes(created.id, noteIds, []);
      // The list beside the form shows the new code at once.
      await totpStore.refresh().catch(() => {});
      goto('/totp', { replaceState: true });
    } catch (e) {
      error = formatError(e);
    } finally {
      saving = false;
    }
  }

  // Changed since it was opened, or typed in lately: the update the network asks for does not take
  // the screen from it (core/ui/busy) — the form does not save on its own.
  $effect(() => registerBusy('editor', () => form.dirty() || typedRecently()));
</script>

<div class="m-page">
  <div class="m-header">
    <a class="m-ibtn" href="/totp" aria-label={$t('common_back')}>
      <Icon name="chevron-left" size={24} />
    </a>
    <h1 class="m-title">{$t('totp_add_title')}</h1>
  </div>

  <div class="m-body">
  <div class="tab-bar plain mode">
    <button class="tab" class:active={mode === 'manual'} onclick={() => (mode = 'manual')}>
      <Icon name="pencil" size={14} />
      {$t('totp_tab_manual')}
    </button>
    <button class="tab" class:active={mode === 'uri'} onclick={() => (mode = 'uri')}>
      <Icon name="link" size={14} />
      {$t('totp_tab_uri')}
    </button>
    <a class="tab" href="/totp/scan">
      <Icon name="scan" size={14} />
      {$t('totp_tab_scan')}
    </a>
  </div>

  {#if mode === 'uri'}
    <div class="m-field">
      <label for="uri">{$t('totp_field_uri')}</label>
      <textarea id="uri" class="mono" rows="3" bind:value={uri} placeholder={$t('totp_field_uri_placeholder')} aria-invalid={errField === 'uri'}></textarea>
      {#if errField === 'uri'}<div class="m-error">{error}</div>{/if}
    </div>
    {#if preview}
      <div class="preview">
        <Icon name="check" size={16} />
        <span>{preview.issuer ? `${preview.issuer} · ` : ''}{preview.name}</span>
        <span class="mono">{preview.secret_masked} · {preview.algorithm}/{preview.digits}/{preview.period}s</span>
      </div>
    {/if}
  {/if}

  <div class="m-field">
    <label for="name">{$t('totp_field_name')}</label>
    <input id="name" bind:value={name} placeholder={$t('totp_field_name_placeholder')} autocomplete="off" aria-invalid={errField === 'name'} />
    {#if errField === 'name'}<div class="m-error">{error}</div>{/if}
  </div>
  <div class="m-field">
    <label for="issuer">{$t('totp_field_issuer')}</label>
    <input id="issuer" bind:value={issuer} placeholder={$t('totp_field_issuer_placeholder')} autocomplete="off" />
  </div>

  {#if mode === 'manual'}
    <div class="m-field">
      <label for="secret">{$t('totp_field_secret')}</label>
      <input
        id="secret"
        class="mono"
        bind:value={secret}
        placeholder={$t('totp_field_secret_placeholder')}
        autocomplete="off"
        autocapitalize="characters"
        spellcheck="false"
        aria-invalid={errField === 'secret'}
      />
      {#if errField === 'secret'}<div class="m-error">{error}</div>{/if}
    </div>

    <button class="advanced-toggle" onclick={() => (advanced = !advanced)}>
      <Icon name={advanced ? 'chevron-up' : 'chevron-down'} size={16} />
      {$t('totp_advanced')}
    </button>
    {#if advanced}
      <div class="advanced">
        <div class="m-field">
          <label for="alg">{$t('totp_field_algorithm')}</label>
          <CustomSelect
            id="alg"
            options={[
              { value: 'SHA1', label: 'SHA1' },
              { value: 'SHA256', label: 'SHA256' },
              { value: 'SHA512', label: 'SHA512' },
            ]}
            bind:value={algorithm}
          />
        </div>
        <div class="m-field">
          <label for="digits">{$t('totp_field_digits')}</label>
          <CustomSelect
            id="digits"
            options={[{ value: '6', label: '6' }, { value: '8', label: '8' }]}
            value={String(digits)}
            onchange={(v) => (digits = Number(v))}
          />
        </div>
        <div class="m-field">
          <label for="period">{$t('totp_field_period')}</label>
          <input id="period" type="number" min="10" max="120" bind:value={period} />
        </div>
      </div>
    {/if}
  {/if}

  <!-- The optional labels after the required secret and its parameters, as in the desktop dialog -->
  <LabelField {tags} onchange={(next) => (tags = next)} />
  {#if directory.owned('note')}
    <TotpNoteLinks mobile {notes} selected={noteIds} onchange={(ids) => (noteIds = ids)} />
  {/if}

  {#if error && !errField}
    <div class="err"><Notice tone="danger">{error}</Notice></div>
  {/if}

  <button type="button" class="m-btn-grad save" onclick={save} disabled={saving}>
    <Icon name="check" size={18} />
    {$t('common_save')}
  </button>
  </div>
</div>

<style>
  .err { margin-bottom: var(--sp-3); }
  .mode {
    display: flex;
    width: 100%;
    margin-bottom: var(--sp-4);
  }
  .mode { overflow-x: auto; scrollbar-width: none; }
  textarea {
    width: 100%;
    resize: none;
    font-size: var(--fs-base);
  }
  .preview {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
    padding: var(--sp-2) var(--sp-3);
    margin-bottom: var(--sp-3);
    border-radius: var(--radius-md);
    background: var(--success-bg);
    color: var(--success-text);
    font-size: var(--fs-sm);
  }
  .preview .mono { flex-basis: 100%; color: var(--text-2); font-size: var(--fs-xs); }
  .advanced-toggle {
    display: flex;
    align-items: center;
    gap: var(--sp-1);
    min-height: var(--touch);
    background: none;
    border: 0;
    padding: 0;
    color: var(--text-2);
    font: inherit;
    font-size: var(--fs-sm);
  }
  .advanced {
    display: grid;
    grid-template-columns: 1fr 1fr 1fr;
    gap: var(--sp-3);
  }
  .save { margin-top: var(--sp-4); }
</style>

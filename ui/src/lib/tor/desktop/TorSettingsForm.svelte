<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The tab «Настройки Tor» of the Tor section: bridges, the proxy for Tor itself,
  network, nodes, launch, the port for other programs and the extra torrc, a
  card each, with Save on a bar that stays at the foot of the pane.
  One form with one Save button: a save restarts the idle instances at once,
  so it is not done at every keystroke, and some fields only make sense together.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { t } from '$lib/core/i18n';
  import { formatError } from '$lib/core/utils';
  import { api } from '$lib/tor/api';
  import {
    formFromSettings, isChanged, settingsFromForm, torErrorText,
    type FormField, type FormProblem, type TorForm,
  } from '$lib/tor/settings';
  import type { BridgeMode } from '$lib/tor/types';
  import Notice from '$lib/core/ui/Notice.svelte';
  import CustomSelect from '$lib/core/ui/CustomSelect.svelte';

  let stored = $state<import('$lib/tor/types').TorSettings | null>(null);
  let form = $state<TorForm | null>(null);
  let builtin = $state<string[]>([]);
  let problems = $state<Partial<Record<FormField, FormProblem>>>({});
  let saving = $state(false);
  let error = $state('');
  let saved = $state(false);
  let loadFailed = $state(false);

  const changed = $derived(form !== null && stored !== null && isChanged(form, stored));
  const BRIDGE_MODES: { id: BridgeMode; label: 'tor_bridges_none' | 'tor_bridges_builtin' | 'tor_bridges_custom' }[] = [
    { id: 'none', label: 'tor_bridges_none' },
    { id: 'builtin', label: 'tor_bridges_builtin' },
    { id: 'custom', label: 'tor_bridges_custom' },
  ];

  onMount(async () => {
    try {
      stored = await api.tor.getSettings();
      form = formFromSettings(stored);
      builtin = await api.tor.builtinBridges().catch(() => []);
    } catch {
      loadFailed = true;
    }
  });

  function problemText(field: FormField): string {
    const p = problems[field];
    return p ? $t(p.key, p.vars) : '';
  }

  function touched() {
    saved = false;
  }

  async function save() {
    if (!form) return;
    error = '';
    saved = false;
    const result = settingsFromForm(form);
    if (!result.ok) {
      problems = result.problems;
      return;
    }
    problems = {};
    saving = true;
    try {
      stored = await api.tor.setSettings(result.settings);
      form = formFromSettings(stored);
      saved = true;
    } catch (e) {
      error = torErrorText(formatError(e), (k) => $t(k));
    } finally {
      saving = false;
    }
  }

  function reset() {
    if (!stored) return;
    form = formFromSettings(stored);
    problems = {};
    error = '';
    saved = false;
  }
</script>

{#if loadFailed}
  <Notice tone="danger">{$t('tor_settings_load_failed')}</Notice>
{:else if form}
  <form class="tor-settings" oninput={touched} onchange={touched} onsubmit={(e) => { e.preventDefault(); save(); }}>
    <p class="scope">{$t('tor_settings_scope')}</p>

    <!-- Bridges -->
    <div class="card" id="bridges">
      <h3 class="card-title">{$t('tor_section_bridges')}</h3>
      <p class="muted small">{$t('tor_bridges_hint')}</p>
      <div class="form-group">
        <label for="tor-bridge-mode">{$t('tor_bridges_mode')}</label>
        <CustomSelect id="tor-bridge-mode" options={BRIDGE_MODES.map((m) => ({ value: m.id, label: $t(m.label) }))} bind:value={form.bridgeMode} />
      </div>
      {#if form.bridgeMode === 'builtin'}
        <div class="form-group">
          <label for="tor-bridge-kind">{$t('tor_bridges_kind')}</label>
          {#if builtin.length}
            <CustomSelect
              id="tor-bridge-kind"
              options={[
                ...(builtin.includes(form.bridgeBuiltin) ? [] : [{ value: form.bridgeBuiltin, label: form.bridgeBuiltin }]),
                ...builtin.map((kind) => ({ value: kind, label: kind })),
              ]}
              bind:value={form.bridgeBuiltin}
            />
          {:else}
            <Notice tone="warn">{$t('tor_bridges_no_builtin')}</Notice>
          {/if}
        </div>
      {:else if form.bridgeMode === 'custom'}
        <div class="form-group">
          <label for="tor-bridge-lines">{$t('tor_bridges_lines')}</label>
          <textarea id="tor-bridge-lines" class="mono" rows="4" bind:value={form.bridgeLines} placeholder={'obfs4 192.0.2.1:443 FINGERPRINT cert=… iat-mode=0'} spellcheck="false" class:bad={!!problems.bridgeLines} aria-invalid={!!problems.bridgeLines}></textarea>
          {#if problems.bridgeLines}<span class="error-msg">{problemText('bridgeLines')}</span>{/if}
          <span class="muted small">{$t('tor_bridges_lines_hint')}</span>
        </div>
      {/if}
    </div>

    <!-- Proxy for Tor itself -->
    <div class="card" id="upstream">
      <h3 class="card-title">{$t('tor_section_upstream')}</h3>
      <p class="muted small">{$t('tor_upstream_hint')}</p>
      <div class="form-group">
        <label for="tor-upstream-kind">{$t('tor_upstream_kind')}</label>
        <CustomSelect
          id="tor-upstream-kind"
          options={[
            { value: 'off', label: $t('tor_upstream_off') },
            { value: 'socks5', label: 'SOCKS5' },
            { value: 'https', label: 'HTTPS' },
          ]}
          bind:value={form.upstreamKind}
        />
      </div>
      {#if form.upstreamKind !== 'off'}
        <div class="form-row">
          <div class="form-group">
            <label for="tor-upstream-host">{$t('tor_upstream_host')}</label>
            <input id="tor-upstream-host" type="text" bind:value={form.upstreamHost} autocomplete="off" spellcheck="false" class:bad={!!problems.upstreamHost} aria-invalid={!!problems.upstreamHost} />
            {#if problems.upstreamHost}<span class="error-msg">{problemText('upstreamHost')}</span>{/if}
          </div>
          <div class="form-group">
            <label for="tor-upstream-port">{$t('tor_upstream_port')}</label>
            <input id="tor-upstream-port" type="text" inputmode="numeric" bind:value={form.upstreamPort} autocomplete="off" class:bad={!!problems.upstreamPort} aria-invalid={!!problems.upstreamPort} />
            {#if problems.upstreamPort}<span class="error-msg">{problemText('upstreamPort')}</span>{/if}
          </div>
        </div>
        <div class="form-row">
          <div class="form-group">
            <label for="tor-upstream-user">{$t('tor_upstream_user')}</label>
            <input id="tor-upstream-user" type="text" bind:value={form.upstreamUser} autocomplete="off" spellcheck="false" />
          </div>
          <div class="form-group">
            <label for="tor-upstream-password">{$t('tor_upstream_password')}</label>
            <input id="tor-upstream-password" type="password" bind:value={form.upstreamPassword} autocomplete="off" />
          </div>
        </div>
        <p class="muted small">{$t('tor_upstream_password_hint')}</p>
      {/if}
    </div>

    <!-- Network -->
    <div class="card" id="network">
      <h3 class="card-title">{$t('tor_section_network')}</h3>
      <div class="form-group">
        <label for="tor-ports">{$t('tor_ports_label')}</label>
        <input id="tor-ports" type="text" bind:value={form.ports} placeholder="80, 443" autocomplete="off" spellcheck="false" class:bad={!!problems.ports} aria-invalid={!!problems.ports} />
        {#if problems.ports}<span class="error-msg">{problemText('ports')}</span>{/if}
        <span class="muted small">{$t('tor_ports_hint')}</span>
      </div>
    </div>

    <!-- Nodes -->
    <div class="card" id="nodes">
      <h3 class="card-title">{$t('tor_section_nodes')}</h3>
      <div class="form-group">
        <label for="tor-exclude">{$t('tor_exclude_label')}</label>
        <input id="tor-exclude" type="text" bind:value={form.exclude} placeholder={$t('tor_countries_placeholder')} autocomplete="off" spellcheck="false" class:bad={!!problems.exclude} aria-invalid={!!problems.exclude} />
        {#if problems.exclude}<span class="error-msg">{problemText('exclude')}</span>{/if}
        <span class="muted small">{$t('tor_exclude_hint')}</span>
      </div>
      <div class="toggle-row">
        <div class="toggle-info">
          <span>{$t('tor_strict_label')}</span>
          <span class="muted">{$t('tor_strict_hint')}</span>
        </div>
        <button
          type="button"
          class="toggle"
          class:on={form.strict}
          onclick={() => { if (form) { form.strict = !form.strict; touched(); } }}
          aria-pressed={form.strict}
          aria-label={$t('tor_strict_label')}
        ></button>
      </div>
    </div>

    <!-- Launch -->
    <div class="card" id="launch">
      <h3 class="card-title">{$t('tor_section_launch')}</h3>
      <div class="toggle-row">
        <div class="toggle-info">
          <span>{$t('tor_start_with_app')}</span>
          <span class="muted">{$t('tor_start_with_app_hint')}</span>
        </div>
        <button
          type="button"
          class="toggle"
          class:on={form.startWithApp}
          onclick={() => { if (form) { form.startWithApp = !form.startWithApp; touched(); } }}
          aria-pressed={form.startWithApp}
          aria-label={$t('tor_start_with_app')}
        ></button>
      </div>
      <div class="form-group">
        <label for="tor-idle">{$t('tor_idle_label')}</label>
        <input id="tor-idle" class="narrow" type="text" inputmode="numeric" bind:value={form.idleMinutes} autocomplete="off" class:bad={!!problems.idleMinutes} aria-invalid={!!problems.idleMinutes} />
        {#if problems.idleMinutes}<span class="error-msg">{problemText('idleMinutes')}</span>{/if}
        <span class="muted small">{$t('tor_idle_hint')}</span>
      </div>
    </div>

    <!-- Port for other programs -->
    <div class="card" id="external">
      <h3 class="card-title">{$t('tor_section_external')}</h3>
      <div class="toggle-row">
        <div class="toggle-info">
          <span>{$t('tor_external_label')}</span>
          <span class="muted">{$t('tor_external_hint')}</span>
        </div>
        <button
          type="button"
          class="toggle"
          class:on={form.externalOn}
          onclick={() => { if (form) { form.externalOn = !form.externalOn; touched(); } }}
          aria-pressed={form.externalOn}
          aria-label={$t('tor_external_label')}
        ></button>
      </div>
      {#if form.externalOn}
        <div class="form-group">
          <label for="tor-external-port">{$t('tor_external_port')}</label>
          <div class="addr-row">
            <span class="mono">127.0.0.1:</span>
            <input id="tor-external-port" class="narrow" type="text" inputmode="numeric" bind:value={form.externalPort} autocomplete="off" class:bad={!!problems.externalPort} aria-invalid={!!problems.externalPort} />
          </div>
          {#if problems.externalPort}<span class="error-msg">{problemText('externalPort')}</span>{/if}
        </div>
      {/if}
    </div>

    <!-- Advanced -->
    <div class="card" id="advanced">
      <h3 class="card-title">{$t('tor_section_advanced')}</h3>
      <Notice tone="warn">{$t('tor_torrc_warning')}</Notice>
      <div class="form-group">
        <label for="tor-torrc">{$t('tor_torrc_label')}</label>
        <textarea id="tor-torrc" class="mono" rows="4" bind:value={form.extraTorrc} placeholder="AvoidDiskWrites 1" spellcheck="false"></textarea>
      </div>
    </div>

    {#if error}<Notice tone="danger">{error}</Notice>{/if}
    <!-- The bar stays at the foot of the pane while the cards scroll: what the save did at the left, the buttons at the right. -->
    <div class="save-bar">
      <div class="said">
        {#if saved}<Notice tone="ok">{$t('tor_saved')}</Notice>{/if}
        {#if Object.keys(problems).length}<Notice tone="danger">{$t('tor_fix_fields')}</Notice>{/if}
      </div>
      <button class="btn btn-ghost" type="button" disabled={saving || !changed} onclick={reset}>{$t('tor_btn_revert')}</button>
      <button class="btn btn-primary" type="submit" disabled={saving || !changed}>
        {saving ? $t('tor_btn_saving') : $t('common_save')}
      </button>
    </div>
  </form>
{/if}

<style>
  .tor-settings { display: flex; flex-direction: column; gap: var(--sp-3); }
  .scope { margin: 0; font-size: var(--fs-base); color: var(--text-2); }
  .card { display: flex; flex-direction: column; gap: var(--sp-3); padding: var(--sp-4) var(--sp-5); }
  .card-title { margin: 0; font-size: var(--fs-md); font-weight: var(--fw-bold); color: var(--text); }
  .card > .muted { margin: calc(var(--sp-1) * -1) 0 0; font-size: var(--fs-base); line-height: var(--lh-base); }
  .small { font-size: var(--fs-sm); line-height: var(--lh-snug); }
  .bad { border-color: var(--danger); }
  .toggle-row { display: flex; align-items: center; justify-content: space-between; gap: var(--sp-4); }
  .toggle-info { display: flex; flex-direction: column; gap: 2px; font-size: var(--fs-base); color: var(--text); }
  .toggle-info .muted { font-size: var(--fs-sm); line-height: var(--lh-snug); }
  .narrow { max-width: 9rem; }
  .addr-row { display: flex; align-items: center; gap: var(--sp-2); font-size: var(--fs-base); }
  textarea { resize: vertical; }
  .save-bar {
    position: sticky; bottom: 0; z-index: var(--z-sticky); display: flex; align-items: center; gap: var(--sp-2);
    padding: var(--sp-3) var(--sp-4); border-radius: var(--radius-lg);
    background: var(--glass-bar); border: 1px solid var(--glass-border);
    -webkit-backdrop-filter: var(--glass-filter); backdrop-filter: var(--glass-filter);
  }
  .said { flex: 1; min-width: 0; }
</style>

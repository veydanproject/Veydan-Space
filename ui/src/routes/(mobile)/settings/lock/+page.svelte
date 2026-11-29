<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import Icon from '$lib/core/Icon.svelte';
  import { t } from '$lib/core/mobile/i18n';
  import LockSetupForm from '$lib/core/lock/LockSetupForm.svelte';
</script>

<div class="m-page">
  <div class="m-header">
    <a class="m-ibtn" href="/settings" aria-label={$t('common_back')}>
      <Icon name="chevron-left" size={24} />
    </a>
    <h1 class="m-title">{$t('settings_lock_section')}</h1>
  </div>

  <div class="m-body">
    <p class="m-hint lead">{$t('settings_lock_hint')}</p>
    <LockSetupForm />
  </div>
</div>

<style>
  /* The first paragraph keeps a line's distance from the header. */
  .lead { margin-top: var(--sp-2); }
  /* A tablet: one column of 560, as the sheets (mobile.css). */
  @media (min-width: 640px) { .m-body { width: 100%; max-width: 560px; margin: 0 auto; } }
</style>

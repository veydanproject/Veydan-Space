<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The card of the key where the lock made none (`recovery_key: null` of `lock_set` / `lock_recover`):
  the recovery of this lock is held by the 12 words of Veydan Cloud (platform-spec 8.1, one set of
  words per account). Never an empty card. Where the wrap of those words is not written yet
  (`has_recovery` false) it says so: no words open the lock until then.
-->
<script lang="ts">
  import Icon from '$lib/core/Icon.svelte';
  import { t } from '$lib/core/i18n';
  import { isMobile } from '$lib/core/platform';

  interface Props {
    /** The wrap of the words is written: they open the lock now. */
    written: boolean;
    ondone: () => void;
  }

  let { written, ondone }: Props = $props();
</script>

<div class="held" class:mobile={isMobile}>
  <div class="head">
    <Icon name="key" size={24} />
    <h3>{$t('lock_held_title')}</h3>
  </div>
  <p class="intro">{written ? $t('lock_held_text') : $t('lock_held_pending')}</p>
  <div class="finish">
    <button class="btn btn-primary" class:btn-sm={!isMobile} type="button" onclick={ondone}>{$t('common_done')}</button>
  </div>
</div>

<style>
  .held { display: flex; flex-direction: column; gap: var(--sp-3); max-width: 560px; }
  .held.mobile { max-width: none; }
  .head { display: flex; align-items: center; gap: var(--sp-2); color: var(--text); }
  .head h3 { margin: 0; font-size: var(--fs-md); font-weight: var(--fw-semibold); }
  .intro { margin: 0; font-size: var(--fs-sm); color: var(--text-2); line-height: var(--lh-snug); }
  .finish { display: flex; justify-content: flex-end; }
  .mobile .finish .btn { width: 100%; min-height: var(--sp-12); justify-content: center; }
</style>

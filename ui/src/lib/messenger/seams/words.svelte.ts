// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The 12 words of Veydan Cloud on the mandatory screen of the post-quantum
// protection (internal/pq-plan.md D30), between the messenger and the
// module that issues them (platform-spec 6.3: a module sees of the
// messenger its seams alone; 17.1: the messenger names none of its
// commands). The messenger keeps the screen and says whether the words of
// now carry the protection key (`messenger_pq_status`); the words are
// issued, shown, checked and put in force by the module, which gives its
// component here when it starts and takes it back when it stops. A product
// without that module gives nothing: the key backup is the copy then.

import type { Component } from 'svelte';

/** What the component of the words is given. */
export interface RecoveryWordsProps {
  /** The words in force carry the protection key of now (`escrow_generation` above 0, not `escrow_predates`): none are issued. */
  kept: boolean;
  /** New words were confirmed and are in force: the screen reads the status again. */
  onkept: () => void;
  /** Words are shown and not confirmed yet (`true`), or no longer (`false`): «Done» of the screen waits for them. */
  onwait?: (waiting: boolean) => void;
  /**
   * The three words were checked and the words are being put in force (`true`), or that ended (`false`): the screen
   * does not ask for a copy meanwhile, it is being made (F18b of the second QA of 2026-12-10).
   */
  onsaving?: (saving: boolean) => void;
}

class WordsSeam {
  // Raw: a deep `$state` would hand back a proxy, not the component the module gave, and giving it back compares the two.
  component = $state.raw<Component<RecoveryWordsProps> | null>(null);
}

export const recoveryWords = new WordsSeam();

/** The module gives the words; returns the way to take them back. */
export function provideRecoveryWords(component: Component<RecoveryWordsProps>): () => void {
  recoveryWords.component = component;
  return () => {
    if (recoveryWords.component === component) recoveryWords.component = null;
  };
}

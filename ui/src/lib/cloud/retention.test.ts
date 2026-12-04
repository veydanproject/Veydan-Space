// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { CloudRetention } from '$lib/cloud/api';
import type { ShownAccount } from '$lib/cloud/account';
import { cardDisabled, cardShown, changeFor, confirmationFor, FREE_RETENTION_DAYS, isBelowFree, isShorter, optionsOf, periodLabel } from '$lib/cloud/retention';

const plus: CloudRetention = { days: 90, chosen: null, plan_days: 90, min: 3, max: 365, steps: [3, 7, 14, 30, 90, 180, 365] };
const top: CloudRetention = { days: 1095, chosen: null, plan_days: 1095, min: 3, max: 1095, steps: [3, 7, 14, 30, 90, 180, 365, 730, 1095] };

const shown = (retention: CloudRetention | null, state: ShownAccount['state'] = 'paid'): ShownAccount => ({
  state,
  plan: 'plus',
  until: null,
  grace_until: null,
  next: null,
  limits: {},
  usage: null,
  recovery: null,
  retention,
  keptAt: null,
});

describe('periodLabel', () => {
  it('says whole years for 365, 730 and 1095 days, else the days', () => {
    expect(periodLabel(365)).toEqual({ key: 'cloud_retention_year_1', params: { n: '365' }, plural: false });
    expect(periodLabel(730).key).toBe('cloud_retention_year_2');
    expect(periodLabel(1095).key).toBe('cloud_retention_year_3');
    expect(periodLabel(90)).toEqual({ key: 'cloud_retention_days', params: { n: '90' }, plural: true });
    expect(periodLabel(3).key).toBe('cloud_retention_days');
  });
});

describe('optionsOf', () => {
  it('lists the steps and locks the steps above the cap', () => {
    const options = optionsOf(plus);
    expect(options.map((o) => [o.days, o.locked])).toEqual([
      [3, false], [7, false], [14, false], [30, false], [90, false], [180, false], [365, false], [730, true], [1095, true],
    ]);
  });

  it('marks the plan default once', () => {
    expect(optionsOf(plus).filter((o) => o.planDefault).map((o) => o.days)).toEqual([90]);
  });

  it('locks nothing on the largest plan', () => {
    expect(optionsOf(top).some((o) => o.locked)).toBe(false);
  });

  it('sorts a steps list that came unsorted and holds no period twice', () => {
    const odd = { ...plus, steps: [30, 3, 30, 90], max: 90 };
    expect(optionsOf(odd).slice(0, 3).map((o) => o.days)).toEqual([3, 30, 90]);
  });
});

describe('isShorter', () => {
  it('compares the days', () => {
    expect(isShorter(90, 30)).toBe(true);
    expect(isShorter(90, 90)).toBe(false);
    expect(isShorter(90, 180)).toBe(false);
  });
});

describe('confirmationFor', () => {
  it('asks the deletion for a shorter period of 14 days or more', () => {
    expect(confirmationFor(90, 30)).toBe('delete');
    expect(confirmationFor(90, 14)).toBe('delete');
    expect(confirmationFor(365, 180)).toBe('delete');
  });

  it('says both sides for a period below the free one', () => {
    expect(confirmationFor(90, 7)).toBe('below');
    expect(confirmationFor(15, 3)).toBe('below');
  });

  it('asks for a shorter period below the free one whatever was in force', () => {
    expect(confirmationFor(14, 3)).toBe('below');
    expect(confirmationFor(7, 3)).toBe('below');
  });

  it('asks nothing for a longer or equal period', () => {
    expect(confirmationFor(7, 90)).toBe('none');
    expect(confirmationFor(3, 14)).toBe('none');
    expect(confirmationFor(30, 30)).toBe('none');
  });

  it('knows the free period and what is below it', () => {
    expect(FREE_RETENTION_DAYS).toBe(14);
    expect(isBelowFree(7)).toBe(true);
    expect(isBelowFree(14)).toBe(false);
  });
});

describe('changeFor', () => {
  it('does nothing for the period in force', () => {
    expect(changeFor(plus, 90)).toEqual({ kind: 'none' });
  });

  it('sets a longer period at once and a shorter one after the confirmation it needs', () => {
    expect(changeFor(plus, 180)).toEqual({ kind: 'set', days: 180, confirm: 'none', saved: 'longer' });
    expect(changeFor(plus, 30)).toEqual({ kind: 'set', days: 30, confirm: 'delete', saved: 'shorter' });
    expect(changeFor(plus, 7)).toEqual({ kind: 'set', days: 7, confirm: 'below', saved: 'below' });
    expect(changeFor({ ...plus, days: 14, chosen: 14 }, 3)).toEqual({ kind: 'set', days: 3, confirm: 'below', saved: 'below' });
    expect(changeFor({ ...plus, days: 7, chosen: 7 }, 3)).toEqual({ kind: 'set', days: 3, confirm: 'below', saved: 'below' });
  });

  it('resets to the plan with a choice stored, shorter or longer', () => {
    expect(changeFor({ ...plus, days: 180, chosen: 180 }, 90)).toEqual({ kind: 'reset', days: 90, confirm: 'delete', saved: 'shorter' });
    expect(changeFor({ ...plus, days: 7, chosen: 7 }, 90)).toEqual({ kind: 'reset', days: 90, confirm: 'none', saved: 'longer' });
  });
});

describe('cardShown and cardDisabled', () => {
  it('shows the card only for an account with a retention to choose', () => {
    expect(cardShown(null)).toBe(false);
    expect(cardShown(shown(null))).toBe(false);
    expect(cardShown(shown(plus))).toBe(true);
  });

  it('shows a lone step with nothing above only when there is something locked', () => {
    expect(cardShown(shown({ ...top, steps: [1095] }))).toBe(false);
    expect(cardShown(shown({ ...plus, steps: [90], max: 90 }))).toBe(true);
  });

  it('disables the card of a suspended account only', () => {
    expect(cardDisabled(shown(plus, 'suspended'))).toBe(true);
    expect(cardDisabled(shown(plus))).toBe(false);
    expect(cardDisabled(null)).toBe(false);
  });
});

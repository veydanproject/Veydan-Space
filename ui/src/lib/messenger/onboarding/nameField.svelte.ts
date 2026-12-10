// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/**
 * The field of the name at the first start (F20 of the QA of 2026-12-10). An account brought from elsewhere (a
 * restore, a device link) comes with its profile a moment after its session starts: the field shows the name of the
 * account as soon as it is known, and is the person's from the first thing they type. Read once when the step opened,
 * it stayed empty — and «Continue» on it would have written the account's name away.
 */
export class NameField {
  private typed = $state('');
  private touched = $state(false);

  constructor(private readonly had: () => string) {}

  /** What the field shows: the person's text once they typed, the account's name until then. */
  get value(): string {
    return this.touched ? this.typed : this.had();
  }

  set value(text: string) {
    this.typed = text;
    this.touched = true;
  }
}

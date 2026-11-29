// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Types of the pass module's commands: TOTP and passwords.

export interface TotpEntry {
  id: string;
  name: string;
  issuer: string | null;
  algorithm: string;
  digits: number;
  period: number;
  tags: string[];
  created_at: string;
  updated_at: string;
  last_used_at: string | null;
}

export interface TotpCode {
  id: string;
  code: string;
  seconds_left: number;
}

export interface TotpPreview {
  name: string;
  issuer: string | null;
  secret_masked: string;
  algorithm: string;
  digits: number;
  period: number;
}

export interface TotpAddRequest {
  name: string;
  issuer?: string | null;
  secret?: string | null;
  uri?: string | null;
  algorithm?: string;
  digits?: number;
  period?: number;
  tags: string[];
}

export interface TotpUpdateRequest {
  name?: string;
  issuer?: string | null;
  tags?: string[];
  /** A new key, typed (Base32 or hex); unlocked only. */
  secret?: string;
  /** A new key from a QR's `otpauth://` link, with its algorithm, digits and period; unlocked only. */
  uri?: string;
}

export interface PasswordEntry {
  id: string;
  title: string;
  username: string | null;
  url: string | null;
  has_note: boolean;
  totp_ids: string[];
  tags: string[];
  created_at: string;
  updated_at: string;
}

export interface PasswordCreateRequest {
  title: string;
  username?: string | null;
  url?: string | null;
  password: string;
  note?: string | null;
  totp_ids?: string[];
  tags?: string[];
}

export interface PasswordUpdateRequest {
  title?: string;
  username?: string | null;
  url?: string | null;
  password?: string | null;
  note?: string | null;
  clear_note?: boolean;
  totp_ids?: string[];
  tags?: string[];
}

export interface RevealedSecret {
  value: string;
}

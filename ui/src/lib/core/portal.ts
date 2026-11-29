// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

export function portal(node: HTMLElement) {
  document.body.appendChild(node);
  return {
    destroy() {
      if (document.body.contains(node)) {
        document.body.removeChild(node);
      }
    },
  };
}

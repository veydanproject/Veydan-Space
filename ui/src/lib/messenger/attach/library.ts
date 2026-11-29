// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The one place that says which source of media the app uses.

import { isTauriHost } from '../api';
import { onPhone } from '../phone';
import { androidMediaLibrary } from './AndroidMediaLibrary';
import { dialogLibrary } from './DialogLibrary';
import { mockLibrary } from './MockLibrary';
import type { MediaLibrary } from './MediaLibrary';
import { systemPickerLibrary } from './SystemPickerLibrary';

/**
 * The grid of the phone's gallery, with the permissions to photos and
 * videos. `false`: the system's Photo Picker and the camera alone, without
 * those permissions — the switch for the day Google Play refuses their
 * declaration (ROO-110 §7); the manifests then drop them too.
 */
export const PHONE_GRID = true;

/**
 * Android and iOS alike take the gallery plugin's library: its commands
 * and answers are the same on both (on iOS PhotoKit, an item of the grid
 * `ph://`, a shot or a pick a file of the app's cache).
 */
export function mediaLibrary(): MediaLibrary {
  if (!isTauriHost) return mockLibrary;
  if (onPhone) return PHONE_GRID ? androidMediaLibrary : systemPickerLibrary;
  return dialogLibrary;
}

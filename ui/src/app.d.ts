// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/** Injected by vite.config.js `define` from TAURI_ENV_PLATFORM. */
declare const __TAURI_PLATFORM__: string;
/**
 * Defined by the Vite plugin veydanModules (vite-veydan-modules.js) from
 * VEYDAN_PRODUCT: the id of the product, its productName and its tagline in
 * each locale (products.json).
 */
declare const __VEYDAN_PRODUCT__: string;
declare const __VEYDAN_PRODUCT_NAME__: string;
declare const __VEYDAN_PRODUCT_TAGLINE__: { en: string; ru: string } & Record<string, string>;
/** The slogan of the first start, where the product has one (products.json `slogan`). */
declare const __VEYDAN_PRODUCT_SLOGAN__: ({ en: string; ru: string } & Record<string, string>) | null;
/** https://github.com/<owner>/<repo> of the product (products.json `repo`). */
declare const __VEYDAN_PRODUCT_REPO__: string;

declare namespace App {
  /** Shallow history steps (`pushState` of `$app/navigation`). */
  interface PageState {
    /** The media viewer of a chat is open (messenger/media/viewer.svelte.ts). */
    mediaViewer?: boolean;
    /** The info of a group is being edited (messenger/groups/GroupInfo.svelte). */
    groupEdit?: boolean;
    /** The sheet of the paperclip is open (core/ui/sheetBack.ts). */
    attachSheet?: boolean;
    /** The picture editor is open over the page (core/ui/image-editor/editor.svelte.ts). */
    imageEditor?: boolean;
    /** The mode of choosing messages of a chat is on (messenger/dm/ChatWindow.svelte). */
    chooseMessages?: boolean;
    /** The search of a chat filters its conversation (messenger/dm/ChatWindow.svelte). */
    searchMessages?: boolean;
    /** The sheet of a forward is open (messenger/content/ForwardDialog.svelte). */
    forwardSheet?: boolean;
    /** The chooser of a chat for what another app shared is open (messenger/share/ShareIn.svelte). */
    shareInSheet?: boolean;
    /** The emoji panel of a phone is open in the keyboard's place (messenger/dm/Composer.svelte). */
    emojiDock?: boolean;
    /** The sheet of a dropdown list of a phone is open (core/ui/CustomSelect.svelte). */
    selectSheet?: boolean;
    /** The window of a message's text to select is open (messenger/content/SelectTextDialog.svelte). */
    selectText?: boolean;
    /** My profile is being edited (messenger/contacts/OwnProfileCard.svelte). */
    profileEdit?: boolean;
  }
}

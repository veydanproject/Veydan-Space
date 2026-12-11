// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/**
 * What a module tells the shell about itself (platform-spec 11.1). The
 * types live in the core so the core never names a module: the set of
 * modules of a product comes from products.json through the virtual
 * modules, and the registry ($lib/core/registry) hands the descriptions to
 * both shells.
 *
 * A module describes what does not depend on the shell once, in
 * `entry/common.ts`; `entry/desktop.ts` and `entry/mobile.ts` spread that
 * description and add what refers to the components of their shell.
 */

import type { Component, Snippet } from 'svelte';
import type { TranslationKey } from './i18n';
import type { MobileKey } from './mobile/i18n';

/** One file another app shared into Veydan (`core/shares`): a copy the shell made, read by `path`. */
export interface SharedFile {
  path: string;
  /** The name its source gave it. */
  name: string;
  mime: string | null;
  size: number;
}

/** What another app shared into Veydan through the system's share sheet (`core/shares`, crates/shell/src/shares.rs). */
export interface IncomingShare {
  /** Names the share to the shell (`shares_forget`). */
  id: string;
  text: string | null;
  subject: string | null;
  /** The chat chosen in the system's sheet itself (Direct Share), when one was: a chat id. */
  target: string | null;
  files: SharedFile[];
  /** Names of files that could not be taken: too large, gone before they were read. */
  refused: string[];
}

/** The same id as in Rust and in products.json. */
export type ModuleId = string;

/**
 * A key of the merged dictionary: the core's and those of the product's
 * modules, on the desktop or layered over for the phone.
 */
export type Key = TranslationKey | MobileKey;

/** An entry of the side bar, the bottom navigation or the Home grid. */
export interface NavItem {
  id: string;
  title: Key;
  icon: string;
  /** Route to open; omit when `onclick` handles it. */
  href?: string;
  onclick?: () => void;
  /** Shown only while true (the messenger before its runtime started). Default: always. */
  visible?: () => boolean;
  /** Count on the entry (unread messages); nothing is shown for 0. */
  badge?: () => number;
  /** A dot on the entry while true and no count stands: something waits there (Settings, `ModuleDef.settingsNotice`). */
  dot?: () => boolean;
  /** The count is of what was missed (calls), not of what is new: it shows red. */
  danger?: boolean;
}

/** A button of the desktop top bar's right side (TOTP, passwords, generator). */
export interface ToolItem {
  id: string;
  title: Key;
  icon: string;
  onclick: () => void;
  /** With client-side decorations the item goes to the title bar, next to Settings. */
  place?: 'title' | 'bar';
  /**
   * Quick access to the module's own screen from the rest of the app (Pass's
   * drawers in Space). A product whose only module this is has no rest of the
   * app: its window is that screen, and the shell leaves the item out.
   */
  quick?: boolean;
}

/**
 * A card of the settings page. Cards with the same `group` form one block of
 * the page's navigation; blocks are ordered by the smallest `order` in them,
 * between the core's own blocks.
 */
export interface SettingsSection {
  id: string;
  title: Key;
  group: Key;
  order: number;
  /** The card's body. */
  component: Component<any>;
  /** What the body is given as props (one component serving several sections: a tab of the messenger's settings). */
  props?: Record<string, unknown>;
  /**
   * A computer: called when the page shows this section, for a module whose
   * sections are views of one state of its own (the tabs of the chat's settings).
   */
  onopen?: () => void;
  /**
   * A computer: true while the module's own state names this section. When
   * that moves to another section (a link inside the module asks for another
   * tab), the page shows it. Goes with `onopen`.
   */
  current?: () => boolean;
  /** One line under the title. */
  hint?: Key;
  /** Tag next to the title (beta). */
  badge?: Key;
  /** Icon of the section in the nav of Settings (Icon.svelte name); a gear by default. */
  icon?: string;
  /** Shown only while true. Default: always. */
  visible?: () => boolean;
  /**
   * The component draws its own cards (a page of several, the account's):
   * a computer shows it without the card around it; the pane's title names it.
   */
  bare?: boolean;
  /**
   * Rendered inside the core's card of this id instead of as a card of its
   * own: `sync` — a module's part of the sync settings form (mobile), whose
   * component exports `save()` for the form's Save; `account` — the
   * account of the product at the very top of the settings of a phone,
   * before the core's blocks and without a title of its own. Where one is
   * shown it also leads to sync, and the phone leaves out its own row to
   * it. (On a computer the same card is an ordinary one of a low order.)
   * `tab` — a phone in a product of one module: a page of its own beside
   * the settings, a tab before «Настройки» and the one the settings open
   * on (the chat's profile and key, behind the avatar). Space shows none.
   */
  into?: 'sync' | 'account' | 'tab';
  /**
   * A phone: the section stands right after the account (and its way to
   * sync) at the top of the page, with the group's title over it, before the
   * core's blocks. Elsewhere `order` places it.
   */
  after?: 'account';
}

/**
 * A step of the first start (`core/onboarding`) a module adds among the
 * core's own — the welcome (0), the modules (10), sync (30): the account
 * and the profile of the messenger (20, 25), the Recovery Key of the cloud
 * (40). The component draws the step's body
 * and its buttons (`.ob-main`, `.ob-foot` of `onboarding.css`) and moves
 * the wizard by what it is given (`OnboardingStepProps`), so a module that
 * imports nothing of the core but this description can give one.
 */
export interface OnboardingStepProps {
  /** The step is done, or passed by: the wizard goes on. */
  next: () => void;
  /** Sends the person to a screen of the app; the wizard comes back when they leave it. */
  detour: (href: string) => void;
  /** What the step was asked to open with (`have`: the account the person has already). */
  intent: string | null;
  /** The product is this module alone: the step cannot be passed by. */
  only: boolean;
  /**
   * A step of more than one screen takes the wizard's Back while it is on
   * an inner one: the handler answers true when it went back itself, false
   * to let the wizard go to the step before. Null gives Back back.
   */
  onback: (handler: (() => boolean) | null) => void;
}

export interface OnboardingStep {
  /** `account` for the step that makes the account: the other steps lead to it by this name. */
  id: string;
  /** The name of the step in the list of steps a computer shows. */
  title: Key;
  order: number;
  /** Given `OnboardingStepProps`; the core's own steps read the wizard's store instead. */
  component: Component<any>;
  /** Shown only while true. Default: always. */
  visible?: () => boolean;
  /**
   * The first start stopped inside this step and left it owed (the messenger: the copy of a new key the app closed on
   * before the person said it was kept, F1 of the second QA of 2026-12-10): the wizard opens again at it when the app
   * starts, as the card «Finish setting up» would, once a run. Default: never.
   */
  owed?: () => boolean;
}

/**
 * What a way of «Забыл пароль» another module gives the lock screen is
 * given (`ModuleDef.lockRecover`). It draws its own steps inside the card of
 * the recovery and reaches the lock only through its own commands.
 */
export interface LockRecoverProps {
  /** Back to the 12 words of the lock's own way. */
  onback: () => void;
  /**
   * The lock is open: the 12 words, shown once more to be written down
   * (the key did not change), and a line the module adds under them.
   */
  onunlocked: (words: string, note: string | null) => void;
}

/**
 * A way of «Забыл пароль» for a lock whose second wrap is the 12 words: the
 * trusted people of the cloud put the words together. The core offers it
 * under the field of the words and opens it again on the locked screen
 * while a request of it runs on this device.
 */
export interface LockRecoverWay {
  /** The link under the field of the words; a key of the desktop dictionary, which the lock screen reads on both platforms. */
  title: TranslationKey;
  component: Component<LockRecoverProps>;
  /** Whether a request of this way runs on this device and the screen should show it. */
  running: () => Promise<boolean>;
  /** The lock opened another way: what runs is let go. */
  forget: () => Promise<void>;
}

/**
 * A save of this device's data a module offers the screen of an update the
 * network asks for (platform-spec 14.8, core/UpdateRequiredExport): the save
 * the product already has, through the module's own commands, so that the
 * core names none of them (17.1). The screen offers the first of the
 * product's saves, by `order`, that is ready. Both of now are commands of a
 * computer — the backup of Space (10), the export of the notes (20) — and are
 * given by `entry/desktop.ts` alone.
 */
export interface DataSave {
  /** The button, named by what it does; a key of the desktop dictionary. */
  title: TranslationKey;
  order: number;
  /** Whether it can save now (the backup: a folder and a passphrase set up). Default: it can; a failure is a no. */
  ready?: () => Promise<boolean>;
  /** The save, with the lock open: the path of what it wrote, '' when the person turned back. */
  run: () => Promise<string>;
  /**
   * It holds the module's own data alone (the notes): where the product keeps
   * passwords or chats too, the screen says that they are not in it.
   */
  part?: boolean;
}

/** Who the account of the product is on this device. */
export interface AccountProfile {
  npub: string;
  /** The name of the profile; empty while the person gave none. */
  name: string;
}

/** A row of the page «Account» that leads to a screen of the key's owner. */
export interface AccountLink {
  id: string;
  title: Key;
  icon: string;
  href: string;
  /** What the row says on its right (whose servers), as a key of the dictionary. */
  value?: Key;
}

/**
 * The account of the product, as the module that owns its key answers for
 * it (the messenger): the card at the top of the settings and the page
 * «Account» name the person and lead to what the owner keeps — the
 * profile, the servers, the copy of the key.
 */
export interface AccountSource {
  /** The account of this device; null while there is none. */
  profile: () => Promise<AccountProfile | null>;
  /** Where an account is made or signed into. */
  createHref: string;
  /** The rows of the owner on the page «Account»; none without an account. */
  links: () => Promise<AccountLink[]>;
}

/**
 * What a module asks the settings to say at their top (`ModuleDef.settingsNotice`): the main page of the settings and
 * the page of sync carry `component` while `shown()` is true, and the entry «Настройки» carries a dot meanwhile, on a
 * computer and on a phone. The component draws its own plate (`core/ui/Notice`) and reaches the module's commands
 * itself; the core names none of them. Veydan Cloud: the last step of the move to post-quantum protection, a vault
 * made before 5.3.0 still to be re-encrypted (row 233 of §11 of internal/pq-plan.md).
 */
export interface SettingsNotice {
  component: Component;
  shown: () => boolean;
  /**
   * The settings were opened (their main page or the page of sync), whether the notice stands or not: a module that
   * has heard nothing yet in this run may look now. Called once each time such a page is shown.
   */
  seen?: () => void;
}

/** A thing left to set up after the first start: a line of the card «Finish setting up». */
export interface SetupItem {
  id: string;
  order: number;
  title: Key;
  /** One line under the title. */
  hint?: Key;
  icon: string;
  /** Where it is set up. */
  href: () => string;
  /**
   * The step of the first start that sets it up: the card opens the wizard
   * again at that step, and `href` is the way only where the product has
   * no such step.
   */
  step?: string;
  /** Whether it is set up already. */
  done: () => Promise<boolean>;
  /** Listed only while true. Default: always. */
  visible?: () => boolean | Promise<boolean>;
}

/** A place another module offers for a share beside the chooser's own («Новая заметка»). */
export interface ShareTarget {
  /** A key of the desktop dictionary: the chooser that shows it reads that one. */
  title: TranslationKey;
  icon: string;
  /** Takes the share: the module shows what it made and forgets the share's files. */
  take: (share: IncomingShare) => Promise<void>;
}

/** How a module takes what another app shares into Veydan (`ModuleDef.shares`). */
export interface ShareHandler {
  /** The module of the lowest order among the active ones shows the share. */
  order: number;
  ready: () => boolean;
  /** Shows the share, with the `alt` of the other modules to offer beside its own targets. */
  show: (share: IncomingShare, others: ShareTarget[]) => Promise<void>;
  /** What this module offers when another one shows the share. */
  alt?: ShareTarget;
}

/** What the shell gives an overlay of the window. */
export interface OverlayProps {
  /**
   * The first start is on (the wizard of section 12, also while one of its steps sent the person aside): an overlay that
   * would stand over the whole app waits for its end — one thing at a time (the screen of the protection, QA of
   * 2026-12-10, F1). The modules do not read the wizard themselves.
   */
  firstStart?: boolean;
}

/** A component the shell mounts once, outside any page; one of the window is given `OverlayProps` (it may take none). */
export interface OverlayDef {
  id: string;
  component: Component;
  /**
   * `bottom`: a bar of the shell's bottom stack, in flow (the dock, the SSH
   * sessions); `content`: over the page, inside the frame (the terminal);
   * `window`: outside the frame, hidden while the app is locked (drawers,
   * banners). Default: `window`.
   */
  place?: 'bottom' | 'content' | 'window';
  /** Position among the overlays of the same place. */
  order?: number;
  /** Like `ToolItem.quick`: left out where the module is the product's only one. */
  quick?: boolean;
}

export type EntityStatus = 'ok' | 'bad' | 'unknown';

/** One entity of a kind, as chips, context cards and pickers show it. */
export interface EntitySummary {
  id: string;
  name: string;
  /** Short second line, e.g. `SOCKS5 · Singapore`. */
  subtitle: string;
  status: EntityStatus | null;
  /**
   * The colour the user gave it (a workspace's, a tag's, a folder's); '' for
   * an entity the user does not colour (a profile, a proxy, a password…):
   * its chip is neutral and its kind is told by the icon, never a colour.
   */
  color: string;
  /** Key `kind:id` of the entity this one belongs to (a profile's workspace). */
  parent?: string;
}

export interface EntityAction {
  id: string;
  label: TranslationKey;
  icon: string;
  run: (id: string) => Promise<void>;
}

/**
 * The owner of an entity kind, on the UI side of the catalog of entities
 * (platform-spec 10). A consumer asks `$lib/core/directory` by kind and id
 * and does not know which module answers.
 */
export interface EntityKindDef {
  kind: string;
  icon: string;
  /** Name of the kind (a key of the desktop dictionary: the kinds are shown there). */
  label: TranslationKey;
  ensureLoaded: () => Promise<void>;
  list: () => EntitySummary[];
  actions: EntityAction[];
  /** Open fields of one entity for the placeholders of a note template (`field` of 10.1). */
  fields?: (id: string) => Record<string, string> | undefined;
  /**
   * Ids of this kind's entities that carry a reference to the entity `key`
   * (`kind:id`): the passwords tagged `note:<id>`.
   */
  referring?: (key: string) => string[];
  /** Owners that let another module create an entity of the kind (a label). */
  create?: (name: string, color?: string) => Promise<EntitySummary>;
  /**
   * Entities of this kind can hold `kind:value` references to others (a
   * note's bindings): add or remove one. The owner refreshes its own store.
   */
  link?: {
    add: (id: string, reference: string) => Promise<void>;
    remove: (id: string, reference: string) => Promise<void>;
  };
  /**
   * The provider answers for the kind only where no module of the product
   * owns it: the notes list the workspaces and profiles by the names the
   * backend keeps (`labels`, 10.2) where the browser module is absent. A
   * fallback has no actions, and its references are shown as 10.3 says.
   */
  fallback?: boolean;
  /** Show the entity in its module's UI (the workspace page, the password drawer). */
  open?: (id: string) => void;
  /**
   * The address of the entity's screen, for a link the core renders (the
   * sync form's list of conflicting notes); `conflict` opens the entity's
   * sync conflict where its module shows one.
   */
  href?: (id: string, view?: 'conflict') => string;
  /** Open the entity's editor where its module keeps it (the proxy form). */
  edit?: (id: string) => void;
  /**
   * A small component showing one entity live where another module lists it
   * (the current TOTP code, the copy buttons of a password in a note's
   * context card). Props: `id`; `children` are the host's own controls,
   * rendered where the component wants them.
   */
  inline?: Component<{ id: string; children?: Snippet }>;
  /** A block under the entity's row where a list shows it (the TOTP codes of a password). */
  details?: Component<{ id: string }>;
}

/**
 * A piece of UI a module shows inside another module's entity screen: a
 * tab of the profile panel, a drawer behind a button of the workspace page,
 * a block inside a form. The host renders the views registered for its
 * `scope` and knows nothing about who provided them.
 */
export interface EntityViewDef {
  id: string;
  /** Kind of the entity the view is shown for: `profile`, `workspace`, `proxy`, `ssh`. */
  scope: string;
  as: 'tab' | 'drawer' | 'inline';
  /** Name of the view: the tab's text, the drawer button's tooltip. */
  title: Key;
  /** Text of a drawer's button when it differs from the title. */
  label?: Key;
  icon: string;
  /** Position among the views of the same scope and form. */
  order: number;
  /** Count shown on a tab; nothing for 0. */
  count?: (id: string) => number;
  /**
   * Props: `id` and `name` of the scope entity; `workspaceId` for a
   * profile; `open` (bindable) for a drawer.
   */
  component: Component<{ id: string; name?: string; workspaceId?: string; open?: boolean }, Record<string, never>, '' | 'open'>;
}

/** Props of the editor of labels and references on a record (`ModuleDef.labelField`). */
export interface LabelFieldProps {
  /** Free labels and `kind:id` references, as stored on the record. */
  tags: string[];
  /** Offer notes and store `note:id` in tags. */
  linkNotes?: boolean;
  /** Hide the add chip. Existing tags can still be removed. */
  allowAdd?: boolean;
  onchange: (tags: string[]) => void;
}

/** A command of the palette as a module gives it (`ModuleDef.palette`; `core/commands.ts`). */
export interface PaletteCommand {
  id: string;
  title: string;
  keywords?: string;
  icon?: string;
  group: string;
  when?: () => boolean;
  /** An action of one entity: only a few of a group are listed before anything is typed. */
  entity?: boolean;
  run: () => void | Promise<void>;
}

/** The list of a wide window's two columns (`ModuleDef.split`). */
export interface SplitDef {
  list: Component<any>;
  props?: Record<string, unknown>;
  /** The address of the list: its own screen, with nothing open beside it. */
  home: string;
  /** The empty right part, nothing open beside the list: an icon, a title and a line (keys of the dictionary). */
  empty?: { icon: string; title?: Key; text?: Key };
}

/** A bug report as the dialog hands it to the module that sends it. */
export interface BugReport {
  /** What the user wrote, with the facts of the version above it. */
  text: string;
  /** The product's id (`space`, `chat`). */
  product: string;
  version: string;
  /** `os/arch`. */
  os: string;
  locale: string;
  /** The lines of the modules (`report` of each). */
  modules: string[];
  /** What `diagnose` gave, when the user attaches it. */
  net?: unknown;
}

/** How a module sends a bug report to the project. */
export interface BugSender {
  /** A report can be sent now: the account is here and the project's servers are in use. */
  available: () => Promise<boolean>;
  /** Measures the network for the report to carry: up to 45 s. */
  diagnose: () => Promise<unknown>;
  /**
   * `sent`, or `queued` when there is no connection: it goes by itself later.
   * A refusal rejects with its word in the message (`rate_limited`, `no_host`, …).
   */
  send: (report: BugReport) => Promise<'sent' | 'queued'>;
}

export interface ModuleDef {
  id: ModuleId;
  /** i18n key of the module's name and the name of its icon. */
  title: Key;
  icon: string;
  /** Route prefixes; the first is the module's home screen. */
  routes: string[];
  /** Entries of the side bar, the bottom navigation and the Home grid. */
  nav: NavItem[];
  /** Cards of the settings page. */
  settings: SettingsSection[];
  /** Registration of palette commands (desktop). */
  commands?: () => void;
  /**
   * Palette commands as data (desktop), for a module that does not import
   * the core's command registry (the messenger, 6.3): the shell lists them
   * while the module is switched on.
   */
  palette?: () => PaletteCommand[];
  /** Owners of entity kinds for the catalog (section 10). */
  entities?: EntityKindDef[];
  /** Sync entity type → refresh of the store that shows it. */
  reloaders?: Record<string, () => Promise<unknown>>;
  /**
   * Subscriptions and loading of the stores (section 12): when the shell
   * starts, and when the user switches the module on; idempotent.
   */
  start?: () => Promise<void>;
  /** When the user switches the module off, and when the shell goes. */
  stop?: () => void;
  /** Lines a module adds to a bug report: a version of what it ships with (Camoufox). */
  report?: () => Promise<string[]>;
  /**
   * The way of a bug report to the project (the messenger: signed by the
   * account's key, kept and tried again while there is no connection). The
   * dialog sends through the first active module that offers one and can
   * send now; without one the user copies the text or opens the mail.
   */
  bug?: BugSender;
  /**
   * The last resort of the lock form when the synced vault cannot be opened
   * (a mismatch): the lock gets a new key under the same secret, carries
   * there what a key at hand reads, and the owner of the key's data deletes
   * the entries nothing reads — on every device, since the deletes sync
   * (section 8; pass: `password_vault_reset`). Offered only where a module
   * provides it; the lock refuses it for a vault it opens
   * (`ERR_NOT_MISMATCH`, 2026-12-09) and, while the vault has a recovery
   * key that would read what goes, without `recoveryUnused`, the person's
   * word that it is not to be had (`recovery_unused`).
   */
  vaultReset?: (secret: string, recoveryUnused: boolean) => Promise<void>;
  /**
   * The boxes of the lock this module keeps values in (`messenger`,
   * `communities`, `cloud`, `recovery_shares`): the give-up names what the
   * module loses when one of them is among those the lock says would lose
   * values (`LockStatus.give_up_boxes`), whether or not the module is
   * switched on — the boxes stay with it off (platform-spec 8).
   */
  vaultBoxes?: readonly string[];
  /**
   * A paragraph of what of this module goes when its boxes of the vault
   * (`vaultBoxes`) are given up: the give-up of the locked screen
   * (`LockRescue`) and the demo wipe show these notes. The reset of the
   * vault does not: it deletes no box value (what nothing reads refuses it
   * until the give-up), so its confirmation only says that the other keys
   * stay. The messenger: its key on this device; Communities: the keys of
   * channels; Veydan Cloud: the 12 words and the shares kept for friends. A
   * function gives the paragraphs for the boxes that lose values (`lost`)
   * as the module's state has them now (the messenger: whether a copy of
   * its protection key is kept, D19); read with `vaultResetNotes`.
   */
  vaultResetNote?: Key | ((lost: readonly string[]) => Key[]);

  // Stage 8 additions (platform-spec 18.1): what the shells needed beyond 11.1.

  /** Components the shell mounts once: drawers, banners, the terminal, the dock. */
  overlays?: OverlayDef[];
  /** Buttons of the desktop top bar. */
  tools?: ToolItem[];
  /** Views shown inside other modules' entity screens. */
  views?: EntityViewDef[];
  /** The desktop screen at `/` when the module is the default one. */
  home?: Component;
  /**
   * Mobile: the module's own bottom bar for a path of its routes, or `null`
   * for a screen that takes the whole height. `undefined` leaves the bar to
   * the shell (the root bar).
   */
  bar?: (url: URL) => NavItem[] | null | undefined;
  /**
   * Mobile, a wide window (core/ui/split, ≥600 × 480): the list a path of
   * the module's routes stands beside, or `undefined` for a screen shown as on
   * a phone. `home` is the address of the list itself: there the right part is
   * empty, and its bar gives the column of sections.
   */
  split?: (url: URL) => SplitDef | undefined;
  /**
   * Mobile: asked once at start, before the default screen opens. True when
   * the module took the user somewhere (the chat of a tapped notification).
   */
  resume?: () => Promise<boolean>;
  /**
   * The module that shows the links the system hands to the app (a
   * `veydan://…` clicked outside it; `core/links`): the messenger, whose
   * cards they are. `read` takes the waiting link and shows its card, false
   * when the module cannot read yet; `ready` says when it can, read
   * reactively: the router asks again once it turns true. The shell lets it
   * read only while the app is unlocked.
   */
  links?: { ready: () => boolean; read: () => Promise<boolean> };
  /**
   * Mobile: the module that takes what another app shares into Veydan
   * through the system's share sheet (`core/shares`): a text, files. The
   * module of the lowest `order` among the active ones shows the share
   * (`show`: the messenger's chooser of a chat; the notes alone, a new note)
   * and is given the `alt` of the others to offer beside its own targets
   * («Новая заметка» in the chooser). `ready` says when it can show, read
   * reactively. Whoever takes the share lets its files go with
   * `sharesApi.forget` when it is done.
   */
  shares?: ShareHandler;
  /**
   * Mobile: the editor of labels and references another module's forms show
   * on their records (passwords, TOTP). The notes keep the labels, so the
   * notes module provides it; without it a form has no label editor.
   */
  labelField?: Component<LabelFieldProps>;
  /**
   * Desktop: labels of the module's entries in the tray menu, in the active
   * locale, under the keys its Rust tray reads (`tray_set_labels`). The shell
   * adds its own (show, hide, quit, tooltip) and sends them again when the
   * language changes.
   */
  tray?: () => Record<string, string>;
  /**
   * Desktop: the module's own windows besides `main` (the notes window, quick
   * capture), by window label. Such a window gets the theme and its chrome
   * only; the title bar shows `title`.
   */
  windows?: { label: string; title: Key }[];
  /** Desktop: route prefixes whose pages take the whole content area (the notes' panes). */
  fullWidth?: string[];
  /**
   * Links the About card adds for this module: what it is built on (the
   * browser's Camoufox). A product without the module does not show them.
   */
  about?: { id: string; title: Key; url: string }[];
  /**
   * The module has demo data (its Rust side registers a `DemoPart`, 5.9):
   * "Load demo data" is offered only in a product where some module has.
   */
  demo?: boolean;
  /**
   * The module's data in the sync vault holds files (the notes' attachments,
   * the browser's profile files): Settings → Sync offers the large-file
   * transfer settings only in a product where some module has.
   */
  syncsFiles?: boolean;
  /**
   * The module's shortcuts in Settings → Hotkeys, as ids of
   * `core/keybindings.ts` groups (the notes' editor). The core's own groups
   * are always listed; a module's only where the module is switched on.
   */
  hotkeys?: string[];
  /**
   * A service of the product (Space's backup), not a module the user works
   * in: no navigation, not in the Modules section (section 12), never the
   * module opened at `/`, not counted when a product is told to have one
   * module.
   */
  service?: boolean;
  /**
   * The modules this one requires (`requires` in products.json, 11.3): it is
   * on only while each of them is (`Switch::Follows` of the shell), so its
   * entries, routes and start follow theirs without a check of its own.
   */
  requires?: ModuleId[];
  /**
   * Mobile: the screen Home's search bar opens (the notes' search). Without
   * one Home shows no search bar.
   */
  search?: string;
  /** The module's steps of the first start (the account of the messenger). */
  onboarding?: OnboardingStep[];
  /** What of the module is left to set up after the first start. */
  setup?: SetupItem[];
  /** The module owns the key of the product's account and answers for it. */
  account?: AccountSource;
  /** A way of «Забыл пароль» on the lock screen beside the 12 words. */
  lockRecover?: LockRecoverWay;
  /** Desktop: the save of this device's data on the screen of an update the network asks for (14.8). */
  dataSave?: DataSave;
  /** What the settings say at their top while it stands, with a dot on «Настройки» meanwhile. */
  settingsNotice?: SettingsNotice;
}

/**
 * The paragraphs of what a module loses when the boxes of the vault are given up (`ModuleDef.vaultResetNote`), as
 * of now. `lost`: the boxes that would lose values (`LockStatus.give_up_boxes`) — none of the module's
 * (`ModuleDef.vaultBoxes`) among them, it loses nothing; left out, every box goes (the demo data).
 */
export function vaultResetNotes(m: Pick<ModuleDef, 'vaultResetNote' | 'vaultBoxes'>, lost?: readonly string[]): Key[] {
  const own = m.vaultBoxes ?? [];
  const going = lost ? own.filter((b) => lost.includes(b)) : own;
  if (lost && going.length === 0) return [];
  const note = m.vaultResetNote;
  return typeof note === 'function' ? note(going) : note ? [note] : [];
}

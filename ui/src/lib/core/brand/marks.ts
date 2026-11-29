// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The marks of the brand inside the apps, from the owner's brand pack
// (2026-11-29). The rule of the owner: the icon of an app (the launcher, the
// dock, the store) is the glossy shield (apps/<product>/app-icon.png); inside
// the apps the matte one is shown; the full logo with the tagline where it
// fits (the first screen, About).
//
// Every mark is drawn twice: `-light` for the light theme (a dark V, dark
// letters), `-dark` for the dark theme (light ones); BrandMark shows the one
// of the current theme. The files are the pack's own, cut to their inked box
// (their viewBox), without the XML prologue:
//   symbol   the matte shield alone (05 icons, matte), inline;
//   logo     the matte shield and the name (03 small logo, matte), inline;
//   tagline  the glossy logo with the tagline (02), as an image: ten times
//            the weight of the others, loaded only where it is shown; Cloud
//            has none yet (the owner, 2026-11-29).
//
// Space shows the mark of the module the user is in (Chat in the messenger,
// Notes in the notes...); every other product its own.

import { product } from '$lib/core/product';

const raw = import.meta.glob('./svg/*-{symbol,logo}-{light,dark}.svg', {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;
const urls = import.meta.glob('./svg/*-tagline-{light,dark}.svg', {
  query: '?url',
  import: 'default',
  eager: true,
}) as Record<string, string>;

export type BrandModule = 'space' | 'chat' | 'notes' | 'pass' | 'cloud';
export type BrandKind = 'symbol' | 'logo' | 'tagline';
export type BrandTheme = 'light' | 'dark';

const MODULES: BrandModule[] = ['space', 'chat', 'notes', 'pass', 'cloud'];

/** The module whose mark a page shows: Space by the path, every other product its own. */
export function brandModuleOf(pathname: string): BrandModule {
  if (product.id !== 'space') return brandModuleOfProduct(product.id);
  switch (pathname.split('/')[1] ?? '') {
    case 'messenger':
      return 'chat';
    case 'notes':
      return 'notes';
    case 'passwords':
    case 'totp':
    case 'tools':
      return 'pass';
    case 'cloud':
      return 'cloud';
    default:
      return 'space';
  }
}

/** The mark of a product (an id of products.json). */
export function brandModuleOfProduct(id: string): BrandModule {
  return (MODULES as string[]).includes(id) ? (id as BrandModule) : 'space';
}

/** Whether a module has a mark of this kind (Cloud has no tagline). */
export function brandHas(module: BrandModule, kind: BrandKind): boolean {
  return kind === 'tagline' ? `./svg/${module}-tagline-light.svg` in urls : true;
}

function source(module: BrandModule, kind: BrandKind, theme: BrandTheme): string {
  const file = `./svg/${module}-${kind}-${theme}.svg`;
  const found = kind === 'tagline' ? urls[file] : raw[file];
  if (!found) throw new Error(`no mark ${file}`);
  return found;
}

// The shields are one shape at one scale in every file (872 units wide), but
// Chat's box is lower: the slit takes the tip off, its inked top stands 16
// units under the others'. Every symbol is shown in the box of the tallest,
// its bottom on the bottom: at one height all the shields are the same size.
const SYMBOL_H = Math.max(...MODULES.map((m) => viewBox(source(m, 'symbol', 'light'))[3]));

function symbolBox(module: BrandModule): number[] {
  const [x, y, w, h] = viewBox(source(module, 'symbol', 'light'));
  return [x, y + h - SYMBOL_H, w, SYMBOL_H];
}

function box(module: BrandModule, kind: BrandKind): number[] {
  if (kind === 'tagline') return ASPECT_TAGLINE[module] ?? [0, 0, 1, 1];
  return kind === 'symbol' ? symbolBox(module) : viewBox(source(module, kind, 'light'));
}

/** Width / height of a mark (the two themes are drawn alike). */
export function brandAspect(module: BrandModule, kind: BrandKind): number {
  const [, , w, h] = box(module, kind);
  return w / h;
}

/** The widest width / height of a kind of mark over every module that has it. */
export function brandWidest(kind: BrandKind): number {
  return Math.max(...MODULES.filter((m) => brandHas(m, kind)).map((m) => brandAspect(m, kind)));
}

function viewBox(svg: string): number[] {
  const m = svg.match(/viewBox="([^"]+)"/);
  return m ? m[1].trim().split(/\s+/).map(Number) : [0, 0, 1, 1];
}

// The boxes of the tagline files (they are loaded by URL, not read here).
const ASPECT_TAGLINE: Partial<Record<BrandModule, number[]>> = {
  space: [0, 0, 1160.4, 294.9],
  chat: [0, 0, 940.5, 290.3],
  notes: [0, 0, 1118.4, 275.3],
  pass: [0, 0, 965.5, 305.7],
};

let serial = 0;

const r2 = (n: number) => Math.round(n * 100) / 100;

/**
 * The markup of an inline mark (a symbol or a logo) of one theme, `height` CSS
 * px tall. Every id of the file (its clips) gets a prefix of its own: several
 * marks on one page would otherwise share them, and the mark of the other
 * theme, hidden by CSS, would take its clips with it.
 */
export function brandMarkup(module: BrandModule, kind: Exclude<BrandKind, 'tagline'>, theme: BrandTheme, height: number): string {
  const prefix = `vb${++serial}-`;
  const width = r2(height * brandAspect(module, kind));
  return source(module, kind, theme)
    .replace(/(\sid="|url\(#|href="#)/g, `$1${prefix}`)
    .replace(
      /<svg width="100%" height="100%" viewBox="[^"]*"/,
      `<svg width="${width}" height="${height}" viewBox="${box(module, kind).map(r2).join(' ')}" aria-hidden="true" focusable="false"`,
    );
}

/** The URL of a tagline logo of one theme. */
export function brandTaglineUrl(module: BrandModule, theme: BrandTheme): string {
  return source(module, 'tagline', theme);
}

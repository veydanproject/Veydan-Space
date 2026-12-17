#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md
//
// The App Store for a release of a product with iOS (docs/ci-cd.md, "The App
// Store"). The release.yml of the product's repository on GitHub runs it in
// the job `appstore`, after `publish`, on a release only:
//
//   node scripts/release/appstore.mjs ship
//       the build the job ios of this run uploaded to TestFlight (its build
//       number, BUILD_NUMBER) becomes version X.Y.Z of the app in App Store
//       Connect and goes to App Review: "What's New" from the note of the
//       version in English and from its Russian copy (X.Y.Z.ru.md) in
//       Russian, released by Apple as soon as it is approved, to everyone at
//       once (no phased release). An rc sends nothing more: TestFlight has it.
//       An app with no version on the App Store yet is left alone: its first
//       version (the page, the screenshots, the forms) is the owner's, by
//       hand. Without the Apple secrets: a notice, nothing sent.
//   node scripts/release/appstore.mjs check <AuthKey_<id>.p8>
//       by hand, with IOS_API_ISSUER and IOS_API_KEY_ID set: what App Store
//       Connect holds of every product with iOS (the versions and their
//       states, the last builds, the open submissions); nothing changes.
//
// The key is an App Store Connect API key of the team (the one the job ios
// signs and uploads with). The demo account of App Review is copied from the
// previous version when the new one has none, and never printed.
// No dependency: a JWT of ES256 signed with node:crypto, the API over
// node:https.
import crypto from 'node:crypto';
import fs from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { strip, LANGS, russianOf } from './notes.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const API = 'https://api.appstoreconnect.apple.com';

/** What App Store Connect takes in "What's New" of one language. */
export const WHATS_NEW_MAX = 4000;
/** How long the build of this run may stay in processing at Apple. */
export const BUILD_WAIT_MINUTES = 90;

/** Versions the developer may still change (and send). */
export const EDITABLE = ['PREPARE_FOR_SUBMISSION', 'DEVELOPER_REJECTED', 'REJECTED', 'METADATA_REJECTED', 'INVALID_BINARY', 'READY_FOR_REVIEW'];
/** Versions that were (or are being) on the App Store: the app is past its first version. */
export const PUBLISHED = ['READY_FOR_SALE', 'READY_FOR_DISTRIBUTION', 'REPLACED_WITH_NEW_VERSION', 'REMOVED_FROM_SALE', 'DEVELOPER_REMOVED_FROM_SALE',
  'PROCESSING_FOR_APP_STORE', 'PROCESSING_FOR_DISTRIBUTION', 'PENDING_APPLE_RELEASE'];
/** Versions in the hands of Apple or waiting for the developer's button: one at a time. */
export const BUSY = ['WAITING_FOR_REVIEW', 'IN_REVIEW', 'PENDING_DEVELOPER_RELEASE', 'ACCEPTED', 'WAITING_FOR_EXPORT_COMPLIANCE', 'PENDING_APPLE_RELEASE',
  'PROCESSING_FOR_APP_STORE', 'PROCESSING_FOR_DISTRIBUTION'];

/** The state of a version: the new attribute, or the old one. */
export const stateOf = (v) => v.attributes?.appVersionState ?? v.attributes?.appStoreState ?? 'UNKNOWN';

/** X.Y.Z against X.Y.Z: <0, 0, >0. */
export function compareVersions(a, b) {
  const pa = a.split('.').map(Number);
  const pb = b.split('.').map(Number);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const d = (pa[i] ?? 0) - (pb[i] ?? 0);
    if (d) return d;
  }
  return 0;
}

/**
 * What to do with version `version` among the iOS versions of the app:
 *   { skip }            the app has no version on the App Store yet
 *   { done, state }     this version is already sent or out (a run again)
 *   { use: v }          this version is there and may be changed
 *   { rename: v }       another version waits unsent: it becomes this one
 *   { create: true }    a new version
 * Throws when Apple holds another version or this one is not above the
 * last one on the App Store.
 */
export function decide(versions, version) {
  const published = versions.filter((v) => PUBLISHED.includes(stateOf(v)));
  if (!published.length) return { skip: 'the app has no version on the App Store yet: its first version is sent by hand in App Store Connect' };
  const same = versions.find((v) => v.attributes.versionString === version);
  if (same) {
    const state = stateOf(same);
    if (EDITABLE.includes(state)) return { use: same };
    return { done: true, state, version: same };
  }
  const top = published.map((v) => v.attributes.versionString).sort(compareVersions).at(-1);
  if (compareVersions(version, top) <= 0) throw new Error(`${version} is not above ${top}, the last version on the App Store`);
  const busy = versions.find((v) => BUSY.includes(stateOf(v)));
  if (busy) throw new Error(`version ${busy.attributes.versionString} is ${stateOf(busy)}: the App Store takes one version at a time. Once it is out or removed from review, "Re-run failed jobs" of this run`);
  const open = versions.find((v) => EDITABLE.includes(stateOf(v)));
  if (open) return { rename: open };
  return { create: true };
}

/**
 * "What's New" of one language from a note: the sections by their names,
 * each line a bullet, a blank line between sections. lang: en | ru.
 */
export function whatsNew(text, lang = 'en') {
  const { sections } = LANGS[lang];
  const blocks = [];
  let current = null;
  for (const raw of strip(text).split('\n')) {
    const line = raw.trim();
    if (!line) continue;
    const heading = /^## (.+)$/.exec(line);
    if (heading) {
      const name = heading[1].trim();
      current = sections.includes(name) ? { name, items: [] } : null;
      if (current) blocks.push(current);
      continue;
    }
    const item = /^- (.*)$/.exec(line);
    if (item && current && item[1].trim()) current.items.push(`• ${item[1].trim()}`);
  }
  const out = blocks.filter((b) => b.items.length).map((b) => [b.name, ...b.items].join('\n')).join('\n\n');
  if (!out) throw new Error(`the ${lang} note has no line`);
  if (out.length > WHATS_NEW_MAX) throw new Error(`the ${lang} note is ${out.length} characters, the App Store takes ${WHATS_NEW_MAX}`);
  return out;
}

/** The text of a locale of the App Store: Russian for ru, English for the rest. */
export function textFor(locale, notes) {
  if (/^ru(-|$)/i.test(locale)) return notes.ru ? { text: notes.ru } : { text: notes.en, fallback: true };
  return { text: notes.en, fallback: !/^en(-|$)/i.test(locale) };
}

/** The fields of App Review information copied from one version to the next. */
export const REVIEW_FIELDS = ['contactFirstName', 'contactLastName', 'contactPhone', 'contactEmail', 'demoAccountName', 'demoAccountPassword', 'demoAccountRequired', 'notes'];

// ------------------------------------------------------------------- the API

function request(method, url, { headers = {}, body = null } = {}) {
  return new Promise((resolve, reject) => {
    const u = new URL(url);
    const h = { ...headers };
    if (body !== null) h['content-length'] = Buffer.byteLength(body);
    const req = https.request({ method, hostname: u.hostname, path: u.pathname + u.search, headers: h, timeout: 120_000 }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8');
        let json = null;
        try { json = text ? JSON.parse(text) : null; } catch { /* not JSON */ }
        resolve({ status: res.statusCode, text, json });
      });
    });
    req.on('timeout', () => req.destroy(new Error('no answer within 120 s')));
    req.on('error', reject);
    req.end(body ?? undefined);
  });
}

/** A token of App Store Connect: a JWT of ES256, 15 minutes. */
export function token({ issuer, keyId, p8 }) {
  const now = Math.floor(Date.now() / 1000);
  const b64 = (o) => Buffer.from(JSON.stringify(o)).toString('base64url');
  const unsigned = `${b64({ alg: 'ES256', kid: keyId, typ: 'JWT' })}.${b64({ iss: issuer, iat: now, exp: now + 900, aud: 'appstoreconnect-v1' })}`;
  const sig = crypto.sign('sha256', Buffer.from(unsigned), { key: p8, dsaEncoding: 'ieee-p1363' }).toString('base64url');
  return `${unsigned}.${sig}`;
}

/** The error of an answer of the API, in its own words. */
const said = (r) => `${r.status} ${(r.json?.errors ?? []).map((e) => `${e.code ?? ''}: ${e.detail ?? e.title ?? ''}`).join('; ') || r.text.slice(0, 300)}`;
const passing = (r) => r.status === 429 || r.status >= 500;

/** The calls of App Store Connect that ship() makes. */
export function ascApi(key) {
  // absent: a relation the version does not have yet answers 404 or null data.
  const call = async (what, method, url, data = undefined, { absent = false } = {}) => {
    for (let attempt = 1; ; attempt++) {
      const headers = { authorization: `Bearer ${token(key)}`, accept: 'application/json' };
      if (data !== undefined) headers['content-type'] = 'application/json';
      let r;
      try { r = await request(method, `${API}${url}`, { headers, body: data === undefined ? null : JSON.stringify({ data }) }); } catch (e) {
        if (attempt < 4) { await new Promise((ok) => setTimeout(ok, 5000 * attempt)); continue; }
        throw new Error(`${what}: ${e.message}`);
      }
      if (r.status >= 200 && r.status < 300) return r.json;
      if (absent && r.status === 404) return null;
      if (passing(r) && attempt < 4) { await new Promise((ok) => setTimeout(ok, 5000 * attempt)); continue; }
      throw new Error(`${what}: ${said(r)}`);
    }
  };
  const ref = (type, id) => ({ data: { type, id } });
  return {
    app: async (bundleId) => ((await call('apps', 'GET', `/v1/apps?filter[bundleId]=${encodeURIComponent(bundleId)}&limit=20`))?.data ?? [])
      .find((a) => a.attributes?.bundleId === bundleId) ?? null,
    versions: async (appId) => (await call('appStoreVersions', 'GET', `/v1/apps/${appId}/appStoreVersions?filter[platform]=IOS&limit=50`))?.data ?? [],
    build: async (appId, number, version) => {
      const r = await call('builds', 'GET', `/v1/builds?filter[app]=${appId}&filter[version]=${encodeURIComponent(number)}&include=preReleaseVersion&limit=10`);
      const pre = new Map((r?.included ?? []).filter((x) => x.type === 'preReleaseVersions').map((x) => [x.id, x.attributes?.version]));
      return (r?.data ?? []).find((b) => pre.get(b.relationships?.preReleaseVersion?.data?.id) === version) ?? null;
    },
    builds: async (appId) => (await call('builds', 'GET', `/v1/builds?filter[app]=${appId}&sort=-uploadedDate&limit=3&include=preReleaseVersion`)) ?? { data: [] },
    createVersion: async (appId, attributes, buildId) => (await call('appStoreVersions.create', 'POST', '/v1/appStoreVersions', {
      type: 'appStoreVersions', attributes: { platform: 'IOS', ...attributes },
      relationships: { app: ref('apps', appId), build: ref('builds', buildId) },
    })).data,
    updateVersion: (id, attributes) => call('appStoreVersions.update', 'PATCH', `/v1/appStoreVersions/${id}`, { type: 'appStoreVersions', id, attributes }),
    attachBuild: (id, buildId) => call('appStoreVersions.build', 'PATCH', `/v1/appStoreVersions/${id}/relationships/build`, { type: 'builds', id: buildId }),
    phased: async (id) => (await call('phasedRelease', 'GET', `/v1/appStoreVersions/${id}/appStoreVersionPhasedRelease`, undefined, { absent: true }))?.data ?? null,
    dropPhased: (id) => call('phasedRelease.delete', 'DELETE', `/v1/appStoreVersionPhasedReleases/${id}`),
    reviewDetail: async (id) => (await call('appStoreReviewDetail', 'GET', `/v1/appStoreVersions/${id}/appStoreReviewDetail`, undefined, { absent: true }))?.data ?? null,
    createReviewDetail: (id, attributes) => call('appStoreReviewDetails.create', 'POST', '/v1/appStoreReviewDetails', {
      type: 'appStoreReviewDetails', attributes, relationships: { appStoreVersion: ref('appStoreVersions', id) },
    }),
    localizations: async (id) => (await call('localizations', 'GET', `/v1/appStoreVersions/${id}/appStoreVersionLocalizations?limit=50`))?.data ?? [],
    setWhatsNew: (id, whatsNew) => call('localizations.update', 'PATCH', `/v1/appStoreVersionLocalizations/${id}`, { type: 'appStoreVersionLocalizations', id, attributes: { whatsNew } }),
    submissions: async (appId) => (await call('reviewSubmissions', 'GET', `/v1/reviewSubmissions?filter[app]=${appId}&filter[platform]=IOS&limit=20`))?.data ?? [],
    submissionItems: async (id) => (await call('reviewSubmissions.items', 'GET', `/v1/reviewSubmissions/${id}/items?limit=50`))?.data ?? [],
    createSubmission: async (appId) => (await call('reviewSubmissions.create', 'POST', '/v1/reviewSubmissions', {
      type: 'reviewSubmissions', attributes: { platform: 'IOS' }, relationships: { app: ref('apps', appId) },
    })).data,
    addItem: (submissionId, versionId) => call('reviewSubmissionItems.create', 'POST', '/v1/reviewSubmissionItems', {
      type: 'reviewSubmissionItems',
      relationships: { reviewSubmission: ref('reviewSubmissions', submissionId), appStoreVersion: ref('appStoreVersions', versionId) },
    }),
    submit: (id) => call('reviewSubmissions.submit', 'PATCH', `/v1/reviewSubmissions/${id}`, { type: 'reviewSubmissions', id, attributes: { submitted: true } }),
  };
}

// ------------------------------------------------------------------ the plan

/** Open submissions of the developer: one not sent yet, or one Apple sent back. */
const OPEN_SUBMISSION = ['READY_FOR_REVIEW', 'UNRESOLVED_ISSUES'];

/**
 * One release into App Review through `api` (ascApi or a stand-in).
 * Returns the lines to report; throws on a refusal.
 */
export async function ship(api, { bundleId, version, buildNumber, notes, log = () => {}, sleep = (ms) => new Promise((ok) => setTimeout(ok, ms)), waitMinutes = BUILD_WAIT_MINUTES }) {
  const report = [];
  const app = await api.app(bundleId);
  if (!app) return { skipped: true, report: [`${bundleId} is not an app of App Store Connect: nothing was sent`] };
  const versions = await api.versions(app.id);
  const plan = decide(versions, version);
  if (plan.skip) return { skipped: true, report: [`${bundleId}: ${plan.skip}`] };
  if (plan.done) return { skipped: false, report: [`${bundleId}: version ${version} is already ${plan.state} (sent before; nothing to do)`] };

  // The build of this run, once Apple has processed it.
  const deadline = Date.now() + waitMinutes * 60_000;
  let build = null;
  for (let round = 0; ; round++) {
    build = await api.build(app.id, buildNumber, version);
    const state = build?.attributes?.processingState;
    if (state === 'VALID') break;
    if (state === 'FAILED' || state === 'INVALID') throw new Error(`build ${buildNumber} of ${version} is ${state} in App Store Connect: Apple refused it (its e-mail says why)`);
    if (Date.now() > deadline) throw new Error(`build ${buildNumber} of ${version} is ${state ? `still ${state}` : 'not in App Store Connect'} after ${waitMinutes} minutes: "Re-run failed jobs" of this run once TestFlight shows it`);
    if (round % 5 === 0) log(`build ${buildNumber}: ${state ?? 'not there yet'}, waiting`);
    await sleep(60_000);
  }
  if (build.attributes?.expired) throw new Error(`build ${buildNumber} of ${version} has expired in TestFlight`);
  if (build.attributes?.usesNonExemptEncryption == null) {
    throw new Error(`build ${buildNumber} waits for the export compliance answer: Info.plist of the app lacks ITSAppUsesNonExemptEncryption. Answer it in TestFlight, then "Re-run failed jobs"`);
  }
  report.push(`build ${buildNumber} of ${version}: processed`);

  // The version: a new one, the unsent one renamed, or this one again.
  const last = versions.filter((v) => PUBLISHED.includes(stateOf(v))).sort((a, b) => compareVersions(a.attributes.versionString, b.attributes.versionString)).at(-1);
  const copyright = last?.attributes?.copyright ?? null;
  let target;
  if (plan.create) {
    target = await api.createVersion(app.id, { versionString: version, releaseType: 'AFTER_APPROVAL', ...(copyright ? { copyright } : {}) }, build.id);
    report.push(`version ${version}: made`);
  } else {
    target = plan.use ?? plan.rename;
    const attrs = { releaseType: 'AFTER_APPROVAL' };
    if (plan.rename) attrs.versionString = version;
    if (!target.attributes?.copyright && copyright) attrs.copyright = copyright;
    await api.updateVersion(target.id, attrs);
    await api.attachBuild(target.id, build.id);
    report.push(plan.rename ? `version ${target.attributes.versionString} (not sent) renamed ${version}` : `version ${version}: there already (${stateOf(target)}), taken again`);
  }
  report.push(`build ${buildNumber} attached; released by Apple as soon as it is approved`);

  // To everyone at once.
  const phased = await api.phased(target.id);
  if (phased) { await api.dropPhased(phased.id); report.push('phased release removed: to everyone at once'); }

  // App Review information: the previous version's when this one has none.
  if (!(await api.reviewDetail(target.id))) {
    const prev = last ? await api.reviewDetail(last.id) : null;
    if (!prev) throw new Error(`version ${version} has no App Review information, and ${last?.attributes?.versionString ?? 'no version'} before it has none to copy: fill it in App Store Connect, then "Re-run failed jobs"`);
    const attributes = Object.fromEntries(REVIEW_FIELDS.filter((k) => prev.attributes?.[k] != null).map((k) => [k, prev.attributes[k]]));
    await api.createReviewDetail(target.id, attributes);
    report.push(`App Review information copied from ${last.attributes.versionString}`);
  }

  // "What's New" of every language of the version.
  const locs = await api.localizations(target.id);
  if (!locs.length) throw new Error(`version ${version} has no language in App Store Connect`);
  const fell = [];
  for (const loc of locs) {
    const { text, fallback } = textFor(loc.attributes.locale, notes);
    if (fallback) fell.push(loc.attributes.locale);
    await api.setWhatsNew(loc.id, text);
  }
  report.push(`What's New: ${locs.map((l) => l.attributes.locale).join(', ')}`);
  if (fell.length) report.push(`!! ${fell.join(', ')}: no note of that language, the English one was written`);

  // App Review: the open submission of the app, or a new one.
  const open = (await api.submissions(app.id)).find((s) => OPEN_SUBMISSION.includes(s.attributes?.state));
  const submission = open ?? await api.createSubmission(app.id);
  const items = open ? await api.submissionItems(open.id) : [];
  if (!items.some((i) => i.relationships?.appStoreVersion?.data?.id === target.id)) await api.addItem(submission.id, target.id);
  await api.submit(submission.id);
  report.push(`sent to App Review${open ? ` (the open submission, ${open.attributes.state})` : ''}`);
  return { skipped: false, report };
}

// --------------------------------------------------------------- the commands

function summary(lines) {
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${lines.map((l) => `- ${l}`).join('\n')}\n`);
}

const products = () => JSON.parse(fs.readFileSync(path.join(ROOT, 'products.json'), 'utf8')).targets;

/** The bundle id of the iOS app of a product: tauri.ios.conf.json, or tauri.conf.json. */
export function bundleIdOf(app, root = ROOT) {
  for (const f of ['tauri.ios.conf.json', 'tauri.conf.json']) {
    const file = path.join(root, app, f);
    if (!fs.existsSync(file)) continue;
    const id = JSON.parse(fs.readFileSync(file, 'utf8')).identifier;
    if (id) return id;
  }
  throw new Error(`${app}: no identifier in tauri.ios.conf.json or tauri.conf.json`);
}

async function main(argv) {
  const [cmd] = argv;
  const env = process.env;
  if (cmd === 'ship') {
    if (env.KIND !== 'release') {
      console.log(`KIND=${env.KIND}: only a release goes to App Review; TestFlight has the build`);
      return 0;
    }
    if (!env.IOS_API_ISSUER || !env.IOS_API_KEY_ID || !env.IOS_API_KEY_P8) {
      const line = 'no Apple secrets: nothing was sent to App Review; the build is in TestFlight to send by hand';
      console.log(`::notice::${line}`);
      summary([line]);
      return 0;
    }
    for (const k of ['PRODUCT', 'VERSION', 'BUILD_NUMBER', 'NOTES_SOURCE']) if (!env[k]) throw new Error(`${k} is required`);
    const target = products()[env.PRODUCT];
    if (!target) throw new Error(`'${env.PRODUCT}' is not a product of products.json`);
    const bundleId = bundleIdOf(target.app);
    const notes = { en: whatsNew(fs.readFileSync(env.NOTES_SOURCE, 'utf8'), 'en') };
    const ru = russianOf(env.NOTES_SOURCE);
    if (fs.existsSync(ru)) notes.ru = whatsNew(fs.readFileSync(ru, 'utf8'), 'ru');
    const key = { issuer: env.IOS_API_ISSUER, keyId: env.IOS_API_KEY_ID, p8: Buffer.from(env.IOS_API_KEY_P8, 'base64').toString('utf8') };
    const { skipped, report } = await ship(ascApi(key), { bundleId, version: env.VERSION, buildNumber: env.BUILD_NUMBER, notes, log: (l) => console.log(l) });
    for (const l of report) console.log(l.startsWith('!!') ? `::warning::${l.slice(3)}` : (skipped ? `::notice::${l}` : l));
    summary([`App Store, ${bundleId}:`, ...report]);
    return 0;
  }
  if (cmd === 'check') {
    if (!argv[1] || !env.IOS_API_ISSUER || !env.IOS_API_KEY_ID) {
      console.error('usage: IOS_API_ISSUER=… IOS_API_KEY_ID=… node scripts/release/appstore.mjs check <AuthKey_<id>.p8>');
      return 2;
    }
    const api = ascApi({ issuer: env.IOS_API_ISSUER, keyId: env.IOS_API_KEY_ID, p8: fs.readFileSync(argv[1], 'utf8') });
    let bad = 0;
    for (const [name, t] of Object.entries(products())) {
      if (t.kind !== 'product' || !fs.existsSync(path.join(ROOT, t.app, 'gen/apple'))) continue;
      const bundleId = bundleIdOf(t.app);
      try {
        const app = await api.app(bundleId);
        if (!app) { console.log(`${name} ${bundleId}: not an app of App Store Connect`); continue; }
        console.log(`${name} ${bundleId}: ${app.attributes?.name ?? '?'} (${app.id})`);
        const versions = (await api.versions(app.id)).sort((a, b) => compareVersions(b.attributes.versionString, a.attributes.versionString));
        console.log(`  versions: ${versions.slice(0, 5).map((v) => `${v.attributes.versionString} ${stateOf(v)} ${v.attributes.releaseType ?? ''}`.trim()).join('; ') || 'none'}`);
        const b = await api.builds(app.id);
        const pre = new Map((b.included ?? []).filter((x) => x.type === 'preReleaseVersions').map((x) => [x.id, x.attributes?.version]));
        console.log(`  builds: ${(b.data ?? []).map((x) => `${pre.get(x.relationships?.preReleaseVersion?.data?.id) ?? '?'} (${x.attributes?.version}) ${x.attributes?.processingState}`).join('; ') || 'none'}`);
        const subs = (await api.submissions(app.id)).filter((s) => s.attributes?.state !== 'COMPLETE');
        console.log(`  open submissions: ${subs.map((s) => s.attributes?.state).join(', ') || 'none'}`);
      } catch (e) {
        bad++;
        console.log(`${name} ${bundleId}: ${e.message}`);
      }
    }
    return bad ? 1 : 0;
  }
  console.error('usage: node scripts/release/appstore.mjs ship|check (the header of the script)');
  return 2;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).then((c) => process.exit(c), (e) => {
    console.log(`::error::App Store: ${e.message}`);
    summary([`App Store: ${e.message}`]);
    process.exit(1);
  });
}

#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md
//
// Google Play for an rc and a release of a product (docs/ci-cd.md, "Google
// Play"). The release.yml of the product's repository on GitHub runs it:
//
//   node scripts/release/play.mjs code
//       the Android version code of the build of this tag, as outputs of
//       the meta job (android_code=…, play_rc=…). An rc vX.Y.Z-rc.N:
//       base·100 + N. A release vX.Y.Z: the code of its last rc (the tag of
//       the release is on the commit of that rc, so the APK of GitHub and the
//       app of Google Play carry one code and install over each other); a
//       release without an rc (--unrehearsed): base·100 + 99, the code of
//       the folder. base = 2000000 + 10000·X + 100·Y + Z.
//   node scripts/release/play.mjs ship
//       an rc: its app bundle into the track of open testing ("beta").
//       A release: the bundle of its last rc, already in Google Play, is
//       moved to production for every user; nothing is uploaded. A release
//       without an rc uploads its own bundle to production.
//       Without PLAY_SERVICE_ACCOUNT_JSON: a notice, nothing sent.
//   node scripts/release/play.mjs check [key.json]
//       by hand: what Google Play holds of every product with Android (the
//       bundles, the releases of each track), read through an edit that is
//       thrown away; nothing changes. The key: the file, or
//       ~/.veydan/play/play-ci.json.
//
// The key is a service account of Google Cloud invited into the Play Console
// with the rights to release to testing and to production; nothing else.
// No dependency: a JWT signed with node:crypto, the API over node:https.
import crypto from 'node:crypto';
import fs from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { strip, SECTIONS } from './notes.mjs';

/** The highest rc of a version Google Play can tell apart: N ≤ 98, 99 is the folder's. */
export const MAX_RC = 98;
/** What Google Play shows of a release note, per language. */
export const PLAY_NOTE_MAX = 500;
/** The track of open testing in the API. */
export const OPEN_TRACK = 'beta';
export const PRODUCTION = 'production';
const SCOPE = 'https://www.googleapis.com/auth/androidpublisher';
const API = 'https://androidpublisher.googleapis.com';

/** base·100 of a version X.Y.Z, the first code of it. */
export function baseCode(version) {
  const m = /^(\d+)\.(\d+)\.(\d+)$/.exec(version);
  if (!m) throw new Error(`${version}: not X.Y.Z`);
  const [major, minor, patch] = m.slice(1).map(Number);
  if (minor > 99 || patch > 99) throw new Error(`${version}: a part past 99 has no version code`);
  return (2000000 + major * 10000 + minor * 100 + patch) * 100;
}

/** The code of the folder (scripts/set-version.sh): above every rc of the version. */
export const folderCode = (version) => baseCode(version) + 99;

/** The code of rc N of a version. */
export function rcCode(version, n) {
  if (!Number.isInteger(n) || n < 1 || n > MAX_RC) throw new Error(`rc.${n} of ${version}: Google Play takes rc.1 … rc.${MAX_RC} of a version`);
  return baseCode(version) + n;
}

/** The last rc of a version among the names of tags (vX.Y.Z-rc.N), or null. */
export function lastRc(version, tags) {
  const re = new RegExp(`^v${version.replace(/\./g, '\\.')}-rc\\.(\\d+)$`);
  let best = null;
  for (const t of tags) {
    const m = re.exec(t.replace(/^refs\/tags\//, '').replace(/\^\{\}$/, ''));
    if (m && (best === null || Number(m[1]) > best)) best = Number(m[1]);
  }
  return best;
}

/**
 * The code of the build of a tag and the rc a release moves to production.
 * tag: vX.Y.Z-rc.N or vX.Y.Z; tags: every tag of the repository.
 */
export function codeFor(tag, tags) {
  const rc = /^v(\d+\.\d+\.\d+)-rc\.(\d+)$/.exec(tag);
  if (rc) return { version: rc[1], code: rcCode(rc[1], Number(rc[2])), rc: tag };
  const rel = /^v(\d+\.\d+\.\d+)$/.exec(tag);
  if (!rel) throw new Error(`${tag}: not vX.Y.Z or vX.Y.Z-rc.N`);
  const n = lastRc(rel[1], tags);
  if (n === null) return { version: rel[1], code: folderCode(rel[1]), rc: null };
  return { version: rel[1], code: rcCode(rel[1], n), rc: `v${rel[1]}-rc.${n}` };
}

/**
 * The note of the version as Google Play shows it: plain lines, the sections
 * by name, at most PLAY_NOTE_MAX characters; whole lines only, and a section
 * name only above a line of it that fits.
 */
export function playNotes(text) {
  const out = [];
  let size = 0;
  let pending = null;
  let dropped = false;
  const more = '…and more in the full notes.';
  const fits = (s, extra = 0) => size + (out.length ? 1 : 0) + s.length + extra <= PLAY_NOTE_MAX - more.length - 1;
  for (const raw of strip(text).split('\n')) {
    const line = raw.trim();
    if (!line) continue;
    const heading = /^## (.+)$/.exec(line);
    if (heading) {
      pending = SECTIONS.includes(heading[1].trim()) ? `${heading[1].trim()}:` : null;
      continue;
    }
    const item = /^- (.*)$/.exec(line);
    if (!item) continue;
    const entry = `• ${item[1].trim()}`;
    const head = pending ? pending.length + 1 : 0;
    if (dropped || !fits(entry, head)) { dropped = true; continue; }
    for (const s of pending ? [pending, entry] : [entry]) { size += (out.length ? 1 : 0) + s.length; out.push(s); }
    pending = null;
  }
  if (dropped) out.push(more);
  return out.join('\n');
}

// ------------------------------------------------------------------- the API

/** A request over node:https (no timeout: a large bundle takes minutes to be read). */
function request(method, url, { headers = {}, body = null, file = null } = {}) {
  return new Promise((resolve, reject) => {
    const u = new URL(url);
    const h = { ...headers };
    if (file) h['content-length'] = fs.statSync(file).size;
    else if (body !== null) h['content-length'] = Buffer.byteLength(body);
    const req = https.request({ method, hostname: u.hostname, path: u.pathname + u.search, headers: h }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8');
        let json = null;
        try { json = text ? JSON.parse(text) : null; } catch { /* not JSON */ }
        resolve({ status: res.statusCode, text, json });
      });
    });
    req.on('error', reject);
    if (file) fs.createReadStream(file).on('error', reject).pipe(req);
    else req.end(body ?? undefined);
  });
}

/** An access token of the service account (a JWT of RS256 exchanged at Google). */
export async function accessToken(key) {
  const now = Math.floor(Date.now() / 1000);
  const b64 = (o) => Buffer.from(JSON.stringify(o)).toString('base64url');
  const aud = key.token_uri || 'https://oauth2.googleapis.com/token';
  const unsigned = `${b64({ alg: 'RS256', typ: 'JWT' })}.${b64({ iss: key.client_email, scope: SCOPE, aud, iat: now, exp: now + 3600 })}`;
  const jwt = `${unsigned}.${crypto.sign('RSA-SHA256', Buffer.from(unsigned), key.private_key).toString('base64url')}`;
  const body = new URLSearchParams({ grant_type: 'urn:ietf:params:oauth:grant-type:jwt-bearer', assertion: jwt }).toString();
  const r = await request('POST', aud, { headers: { 'content-type': 'application/x-www-form-urlencoded' }, body });
  if (r.status !== 200 || !r.json?.access_token) throw new Error(`Google refused the key of ${key.client_email}: ${r.status} ${r.json?.error_description ?? r.json?.error ?? ''}`);
  return r.json.access_token;
}

/** The error of an answer of the API, in its own words. */
const said = (r) => `${r.status} ${r.json?.error?.message ?? r.text.slice(0, 300)}`;
const passing = (r) => r.status === 429 || r.status >= 500;

/** The calls of one application of the API. ship() takes any object with these. */
export function playApi(token, pkg) {
  const base = `${API}/androidpublisher/v3/applications/${pkg}/edits`;
  const auth = { authorization: `Bearer ${token}` };
  const json = { ...auth, 'content-type': 'application/json' };
  const call = async (what, method, url, opts = {}) => {
    for (let attempt = 1; ; attempt++) {
      let r;
      try { r = await request(method, url, opts); } catch (e) {
        if (attempt < 3) { await new Promise((ok) => setTimeout(ok, 5000 * attempt)); continue; }
        throw new Error(`${what}: ${e.message}`);
      }
      if (r.status >= 200 && r.status < 300) return r.json;
      if (passing(r) && attempt < 3) { await new Promise((ok) => setTimeout(ok, 5000 * attempt)); continue; }
      throw new Error(`${what}: ${said(r)}`);
    }
  };
  return {
    insert: async () => (await call('edits.insert', 'POST', base, { headers: json, body: '{}' })).id,
    drop: async (edit) => { await request('DELETE', `${base}/${edit}`, { headers: auth }).catch(() => {}); },
    tracks: async (edit) => (await call('tracks.list', 'GET', `${base}/${edit}/tracks`, { headers: auth }))?.tracks ?? [],
    codes: async (edit) => ((await call('bundles.list', 'GET', `${base}/${edit}/bundles`, { headers: auth }))?.bundles ?? []).map((b) => Number(b.versionCode)),
    // One try: a bundle the API read and did not answer for is found by codes() before a second.
    upload: async (edit, file) => {
      const r = await request('POST', `${API}/upload/androidpublisher/v3/applications/${pkg}/edits/${edit}/bundles?uploadType=media`,
        { headers: { ...auth, 'content-type': 'application/octet-stream' }, file });
      if (r.status < 200 || r.status >= 300) throw Object.assign(new Error(`bundles.upload: ${said(r)}`), { passing: passing(r) });
      return Number(r.json.versionCode);
    },
    track: (edit, track, release) => call(`tracks.update ${track}`, 'PUT', `${base}/${edit}/tracks/${track}`,
      { headers: json, body: JSON.stringify({ track, releases: [release] }) }),
    commit: (edit, { notSentForReview = false } = {}) => call('edits.commit', 'POST',
      `${base}/${edit}:commit${notSentForReview ? '?changesNotSentForReview=true' : ''}`, { headers: json, body: '{}' }),
  };
}

// ------------------------------------------------------------------ the plan

/**
 * One rc or release into Google Play through `api` (playApi or a stand-in).
 * kind: rc|release; code: the version code of the build (codeFor); rc: the
 * rc a release moves (null: a release without one); bundle: the .aab of
 * this run. Returns the lines to report; throws on a refusal.
 */
export async function ship(api, { kind, code, rc, bundle, notes, name, log = () => {} }) {
  const track = kind === 'rc' ? OPEN_TRACK : PRODUCTION;
  const upload = kind === 'rc' || rc === null;
  let status = 'completed';
  let notSentForReview = false;
  for (let round = 1; round <= 3; round++) {
    const report = [];
    const edit = await api.insert();
    try {
      let codes = await api.codes(edit);
      if (!codes.includes(code)) {
        if (!upload) throw new Error(`the app bundle of ${rc} (version code ${code}) is not in Google Play: it was not sent to open testing. Upload the artifact play-bundle of the run of ${rc} by hand, or of this run (the same commit)`);
        for (let attempt = 1; ; attempt++) {
          log(`upload ${path.basename(bundle)} (${Math.round(fs.statSync(bundle).size / 1048576)} MiB)`);
          try {
            const got = await api.upload(edit, bundle);
            if (got !== code) throw new Error(`the bundle carries version code ${got}, not ${code}: the build did not take the code of this tag`);
            break;
          } catch (e) {
            if (!e.passing && !/ECONNRESET|ETIMEDOUT|socket hang up|EPIPE/.test(e.message)) throw e;
            codes = await api.codes(edit);
            if (codes.includes(code)) break;
            if (attempt >= 3) throw e;
            log(`upload failed (${e.message}), again`);
          }
        }
        report.push(`uploaded version code ${code}`);
      } else report.push(kind === 'rc' ? `version code ${code} was already in Google Play (a run again): not uploaded twice` : `the bundle of ${rc} (version code ${code}), tested in open testing`);
      await api.track(edit, track, { name, versionCodes: [String(code)], status, releaseNotes: [{ language: 'en-US', text: notes }] });
      await api.commit(edit, { notSentForReview });
      report.push(`${track === OPEN_TRACK ? 'open testing' : 'production'}: ${name}, version code ${code}, ${status === 'completed' ? (track === PRODUCTION ? 'to every user (100%)' : 'to the testers') : 'a DRAFT'}`);
      if (status === 'draft') report.push('!! the app is a draft in the Play Console (never published): Google takes drafts alone. Publish the release from the Console by hand; the next ones go by themselves');
      if (notSentForReview) report.push('!! Google did not send the changes for review by itself (managed publishing or a change of the Console waiting): press "Send for review" in the Publishing overview of the Console');
      return report;
    } catch (e) {
      await api.drop(edit);
      if (/draft app/i.test(e.message) && status !== 'draft') { status = 'draft'; log('a draft app: again as a draft'); continue; }
      if (/changesNotSentForReview/i.test(e.message) && !notSentForReview) { notSentForReview = true; log('not sent for review by itself: again with changesNotSentForReview'); continue; }
      throw e;
    }
  }
  throw new Error('Google Play refused three edits');
}

// --------------------------------------------------------------- the commands

function out(lines) {
  const file = process.env.GITHUB_OUTPUT;
  if (file) fs.appendFileSync(file, `${lines.join('\n')}\n`);
  else console.log(lines.join('\n'));
}

function summary(lines) {
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${lines.map((l) => `- ${l}`).join('\n')}\n`);
}

/** The tags of the repository of the run (public: no token). */
function remoteTags() {
  const server = process.env.GITHUB_SERVER_URL || 'https://github.com';
  const repo = process.env.GITHUB_REPOSITORY;
  if (!repo) throw new Error('GITHUB_REPOSITORY must name the repository');
  const text = execFileSync('git', ['ls-remote', '--tags', `${server}/${repo}.git`], { encoding: 'utf8' });
  return text.split('\n').map((l) => l.split('\t')[1]).filter(Boolean);
}

async function main(argv) {
  const [cmd] = argv;
  const env = process.env;
  if (cmd === 'code') {
    const tag = env.GITHUB_REF_NAME ?? '';
    const c = codeFor(tag, /-rc\.\d+$/.test(tag) ? [] : remoteTags());
    console.error(`android version code of ${tag}: ${c.code}${c.rc && c.rc !== tag ? ` (the code of ${c.rc})` : ''}`);
    out([`android_code=${c.code}`, `play_rc=${c.rc ?? ''}`]);
    return 0;
  }
  if (cmd === 'check') {
    const file = argv[1] ?? path.join(process.env.HOME ?? '', '.veydan/play/play-ci.json');
    const key = JSON.parse(fs.readFileSync(file, 'utf8'));
    const token = await accessToken(key);
    const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
    const targets = JSON.parse(fs.readFileSync(path.join(root, 'products.json'), 'utf8')).targets;
    let bad = 0;
    console.log(`key ${key.client_email}`);
    for (const [name, t] of Object.entries(targets)) {
      if (t.kind !== 'product') continue;
      const pkg = t.androidIdentifier ?? t.identifier;
      const api = playApi(token, pkg);
      let edit = null;
      try {
        edit = await api.insert();
        const codes = (await api.codes(edit)).sort((a, b) => a - b);
        console.log(`${name} ${pkg}: bundles ${codes.length ? codes.slice(-3).join(', ') : 'none'}`);
        for (const tr of await api.tracks(edit)) {
          const rel = (tr.releases ?? []).map((r) => `${r.name ?? '?'} [${(r.versionCodes ?? []).join(',')}] ${r.status}${r.userFraction ? ` ${r.userFraction * 100}%` : ''}`);
          console.log(`  ${tr.track}: ${rel.join('; ') || 'empty'}`);
        }
      } catch (e) {
        bad++;
        console.log(`${name} ${pkg}: ${e.message}`);
      } finally {
        if (edit) await api.drop(edit);
      }
    }
    return bad ? 1 : 0;
  }
  if (cmd === 'ship') {
    const kind = env.KIND;
    if (kind !== 'rc' && kind !== 'release') throw new Error(`KIND=${kind}: an rc or a release`);
    if (!env.PLAY_SERVICE_ACCOUNT_JSON) {
      const line = 'no PLAY_SERVICE_ACCOUNT_JSON: nothing was sent to Google Play; the artifact play-bundle is there to upload by hand';
      console.log(`::notice::${line}`);
      summary([line]);
      return 0;
    }
    const key = JSON.parse(env.PLAY_SERVICE_ACCOUNT_JSON);
    for (const k of ['PACKAGE', 'VERSION', 'CODE', 'NOTES_SOURCE']) if (!env[k]) throw new Error(`${k} is required`);
    const code = Number(env.CODE);
    const rc = env.PLAY_RC || null;
    const bundle = env.BUNDLE_DIR ? fs.readdirSync(env.BUNDLE_DIR).filter((f) => f.endsWith('.aab')).map((f) => path.join(env.BUNDLE_DIR, f))[0] : null;
    const upload = kind === 'rc' || rc === null;
    if (upload && !bundle) throw new Error(`no .aab in ${env.BUNDLE_DIR}`);
    const name = kind === 'rc' ? (env.GITHUB_REF_NAME ?? '').replace(/^v/, '') : env.VERSION;
    const notes = playNotes(fs.readFileSync(env.NOTES_SOURCE, 'utf8'));
    const api = playApi(await accessToken(key), env.PACKAGE);
    let report;
    try {
      report = await ship(api, { kind, code, rc, bundle, notes, name, log: (l) => console.log(l) });
    } catch (e) {
      // A product the Play Console has no app of yet (Pass): nothing to send to.
      if (!/edits\.insert: 404/.test(e.message)) throw e;
      const line = `${env.PACKAGE} is not an app of the Play Console yet: nothing was sent; the artifact play-bundle is there for its first upload by hand`;
      console.log(`::warning::${line}`);
      summary([line]);
      return 0;
    }
    for (const l of report) console.log(l.startsWith('!!') ? `::warning::${l.slice(3)}` : l);
    summary([`Google Play, ${env.PACKAGE}:`, ...report]);
    return 0;
  }
  console.error('usage: node scripts/release/play.mjs code|ship|check (the header of the script)');
  return 2;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).then((c) => process.exit(c), (e) => {
    console.log(`::error::Google Play: ${e.message}`);
    summary([`Google Play: ${e.message}`]);
    process.exit(1);
  });
}

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.svg">
    <img src="docs/images/logo-light.svg" width="380" alt="The logo of Veydan Space: Life. Work. Connection.">
  </picture>
</p>

<h1 align="center">Veydan Space</h1>

<p align="center">
  <b>One workspace for many accounts.</b><br>
  Isolated browser profiles, proxies, SSH, notes, passwords, chat and calls — in one local-first app.<br>
  <a href="#post-quantum-protection">Post-quantum protection</a> of direct messages, private groups, calls and your cloud vault.
</p>

<p align="center">
  <a href="https://github.com/veydanproject/Veydan-Space/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/veydanproject/Veydan-Space?style=flat-square&color=2a6fd6&label=release"></a>
  <img alt="Platforms" src="https://img.shields.io/badge/Windows%20·%20macOS%20·%20Linux%20·%20Android%20·%20iOS-0b0d14?style=flat-square">
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-AGPL--3.0-0b0d14?style=flat-square"></a>
</p>

<p align="center">
  <sub>15 languages: English · Deutsch · Español · Français · Italiano · Polski · Русский · Українська · Português (Brasil) · Türkçe · Bahasa Indonesia · Tiếng Việt · 简体中文 · 日本語 · 한국어</sub>
</p>

<p align="center">
  <a href="https://github.com/veydanproject/Veydan-Space/releases/latest"><b>Download</b></a> ·
  <a href="https://play.google.com/store/apps/details?id=net.veydan.mobile">Google Play</a> ·
  <a href="https://apps.apple.com/app/id6836577843">App Store</a> ·
  <a href="#features">Features</a> ·
  <a href="#on-your-phone">On your phone</a> ·
  <a href="#privacy-and-security">Privacy</a> ·
  <a href="docs/DEVELOPMENT.md">Build from source</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/hero-dark.jpg">
  <img alt="Veydan Space: a workspace board on the computer and the chats on a phone" src="docs/images/hero-light.jpg">
</picture>

## Why Veydan Space

If you run many accounts, proxies and servers at once, your day is spread
across a dozen tools. Veydan Space puts it in one window: every account gets
its own isolated browser identity, every proxy and server is one click away,
and the notes, passwords and one-time codes of a project sit right next to
it.

- **Everything about a project in one place** — profiles, proxies, servers,
  notes, passwords and 2FA, grouped into workspaces.
- **Accounts that never touch each other** — each browser profile is a
  separate identity with its own fingerprint, cookies and proxy.
- **Local-first** — your data lives on your computer. No account is
  needed, and there is no telemetry.
- **Sync your way** — through your folder, S3 bucket or WebDAV, or the free
  Veydan Cloud. Everything is encrypted on the device before it leaves.
- **Ready for quantum computers** — direct messages, private groups and calls
  between two people also use ML-KEM-768, a NIST standard, and your Veydan
  Cloud vault a post-quantum secret of its own.
  [What is covered](#post-quantum-protection).

## Features

### Workspaces

Group profiles by client, project or team. Each workspace has its color,
icon and notes, and three views: a **Kanban board** whose columns come from
your tags, a **table**, and a **topology graph** of profiles and their
proxies.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-home-dark.webp">
  <img alt="Workspaces" src="docs/images/screen-home-light.webp">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-topology-dark.webp">
  <img alt="The topology of a workspace: profiles and the proxies they use" src="docs/images/screen-topology-light.webp">
</picture>

### Isolated browser profiles

Profiles run in [Camoufox](https://camoufox.com/), a hardened Firefox built
against fingerprinting. Every profile is its own identity, so accounts never
cross-contaminate:

- **Fingerprint per profile** — canvas, audio and font noise, WebGL vendor
  and renderer, screen, navigator properties.
- **OS presets** — Windows 10, Windows 11, macOS and Linux, each with a
  matching user agent and platform.
- **Timezone, locale and languages, screen size, WebRTC policy and
  geolocation** — set per profile.
- **Its own proxy, cookies, search engine and color stripe** in the browser
  window, so windows are easy to tell apart.
- **Cookie import and export** (EditThisCookie format) and **profile
  export/import** as portable ZIP archives.
- Camoufox is **downloaded and updated for you**.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-profile-dark.webp">
  <img alt="A browser profile: its OS, proxy, locale, passwords, notes and 2FA" src="docs/images/screen-profile-light.webp">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-profile-edit-dark.webp">
  <img alt="Editing a profile: browser, proxy and fingerprint" src="docs/images/screen-profile-edit-light.webp">
</picture>

### Proxies

HTTP, HTTPS, SOCKS5, SSH and Tor proxies with credentials, country and city
labels and tags. **One-click check** shows the exit IP and location.
**Bulk import** takes a pasted list in the usual formats and checks every
line before saving. Proxy settings **fail closed**: if a profile's proxy is
missing, the profile does not connect directly and expose your real IP.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-proxies-dark.webp">
  <img alt="Proxies" src="docs/images/screen-proxies-light.webp">
</picture>

### SSH terminal and file manager

A complete SSH client, not just a tunnel:

- **Saved connections** with password, key or key + passphrase.
- **SSH key manager** — generate Ed25519, RSA and ECDSA keys or import your
  own.
- **2FA auto-fill** — link a connection to a TOTP secret and the app answers
  the one-time-code prompt for you.
- **Through a proxy or a jump host** — SOCKS5, HTTP or another SSH server,
  with host keys pinned on first use.
- **Many sessions at once**, a real terminal with resize, links and
  scrollback.
- **Dual-pane SFTP file manager** — copy and move in any direction, resume
  interrupted transfers, permissions, keyboard shortcuts.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-ssh-dark.webp">
  <img alt="SSH connections" src="docs/images/screen-ssh-light.webp">
</picture>

### Notes

Markdown notes with folders, colored tags, pins and archive, full-text
search, attachments, **version history with diff, restore and three-way
merge**, and crash-safe drafts. Notes are plain Markdown files on your disk,
and a note can be attached to a workspace or a profile so it shows up where
you need it. The same notes are in [Veydan Notes](https://github.com/veydanproject/Veydan-Notes).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-notes-dark.webp">
  <img alt="Notes" src="docs/images/screen-notes-light.webp">
</picture>

### Passwords and 2FA

A password manager, a TOTP generator (Base32 secrets or `otpauth://` links,
SHA-1/256/512) and a password generator. Passwords can be linked to a
workspace or a profile. The same vault is in [Veydan Pass](https://github.com/veydanproject/Veydan-Pass).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-passwords-dark.webp">
  <img alt="Passwords, one-time codes and the password generator" src="docs/images/screen-passwords-light.webp">
</picture>

### Chat

End-to-end encrypted chat on the Nostr protocol, built in: direct messages,
groups, channels, bots, photos, files, voice and video messages, and voice
and video calls, one to one or in a group, with screen sharing from a
computer.
No phone number — your identity is a key only you hold. Add the server of
your team and talk with its people in private chats and groups that live
on that server alone. Direct messages, private groups and calls between two
people also have post-quantum protection when everyone's app is updated
([what is covered](#post-quantum-protection)). Also
available on its own as
[Veydan Chat](https://github.com/veydanproject/Veydan-Chat).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/screen-chat-dark.webp">
  <img alt="A conversation with formatted text, reactions and a photo" src="docs/images/screen-chat-light.webp">
</picture>

### Sync, lock and the rest

- **Sync** — point the app at a folder your cloud client already
  mirrors (Dropbox, Seafile…), an S3-compatible bucket (MinIO, R2…) or a
  WebDAV share. Everything is encrypted on the device before it leaves; one
  passphrase joins your other devices.
- **Veydan account and Cloud (optional)** — the account is a key, with no
  e-mail and no phone number. It comes with a free Veydan Cloud: 2 GB, sync
  between your devices, and a way back into your data with your seed
  phrase or through people you trust. A larger plan is turned on with an
  activation key.
- **Backup** — full encrypted backups of all app data on a computer, by
  hand or on a schedule, and restore from them.
- **App lock** — PIN or password, auto-lock when you step away, and after
  three wrong tries a wait that grows each time. If you forget it, your seed
  phrase or the trusted people you chose let you back in without losing data.
- **Automatic, signed updates.**
- **15 languages**, the language of the system on the first start; light and dark themes.

## On your phone

Veydan Space for Android and iPhone carries your notes, passwords, one-time
codes, the password generator, chat and calls, synced with your computer.
Share a photo, a file or a text from any other app straight into a chat, and
on Android into a new note. On an unfolded phone or a small tablet the list and the open item
stand side by side.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/phones-dark.webp">
  <img alt="Veydan Space on a phone: home, chats, one-time codes and notes" src="docs/images/phones-light.webp">
</picture>

## Download

Get the latest version from the
**[releases page](https://github.com/veydanproject/Veydan-Space/releases/latest)**.
Under its icon the app is called **vSpace**.

| Platform | What to download |
|---|---|
| **Windows** 10 and 11 (x64) | the `.exe` installer (or the `.msi`) |
| **macOS** — Apple Silicon | the `.dmg` marked `aarch64` |
| **macOS** — Intel | the `.dmg` marked `x64` |
| **Linux** (x64) | `.AppImage`, or `.deb` / `.rpm` for your distribution |
| **Android** 8.0 and newer (64-bit ARM) | [Google Play](https://play.google.com/store/apps/details?id=net.veydan.mobile), or the `.apk` |
| **iPhone** — iOS 15 and newer | [**vSpace - by Veydan** on the App Store](https://apps.apple.com/app/id6836577843) (the `.ipa` of a release is the same app, signed for the store: it does not install by itself) |

The macOS app is signed with our Developer ID and notarized by Apple.

The app updates itself when a new version comes out. Installed from a
`.deb` or `.rpm`? The app tells you about the new version, and you install it
from the releases page. An app from a store is updated by the store.
Every release comes with a short note of what is new, improved and fixed:
read it on the releases page before you update.

## Privacy and security

Local-first means your data is yours, on your disk. Here is exactly what
each protection does.

- **Sync storage only ever sees ciphertext.** Everything is encrypted on the
  device (XChaCha20-Poly1305, key from your passphrase via Argon2id) before
  it reaches your folder, bucket, WebDAV share or Veydan Cloud. On Veydan
  Cloud that passphrase is made from the key of your account and, once a
  copy of your post-quantum key exists off the device, from that key too;
  to protect what the vault held before, make it anew when the app offers.
- **The app's own connections to servers**, TLS and SSH (not those of
  browser profiles), offer a post-quantum key exchange (X25519 with
  ML-KEM-768), used when the server supports it.
- **Passwords are encrypted at rest** and decrypted only while the vault is
  open.
- **The rest of the local database is not encrypted at rest** — SSH
  passwords and keys, proxy credentials and TOTP secrets are stored in the
  local SQLite file, and notes are plain Markdown files. Use full-disk
  encryption: that is the layer that protects them.
- **The app lock protects the app, not the disk.** It locks the window and
  auto-locks on inactivity; it does not encrypt files.
- **Proxies fail closed** — a profile or SSH connection set to use a proxy
  never falls back to a direct connection.
- **No telemetry.**

### Post-quantum protection

On for everyone from version 5.3.0, with no switch. ML-KEM-768 (the NIST
standard FIPS 203) works together with the classical encryption: to open a
message, both have to be broken.

| What | Post-quantum protection |
|---|---|
| **Direct messages**, with their files, voice and reactions | yes, when the other person has version 5.3.0 or newer |
| **Private groups** | yes, when every member has it: the key of the group is sealed this way to each of them, and the group shows the mark |
| **Calls between two people** | yes, when both apps are updated |
| **Group calls** in a private group | sound and picture are as protected as the key of the group |
| **Veydan Cloud vault** | yes, its password is made from your post-quantum secret too; make an older vault anew when the app offers |
| **Adding a device** | yes, your post-quantum secret never travels by a path that your account key alone opens |
| **The app's own connections**, TLS and SSH | yes, when the server supports it; the connections of browser profiles are not the app's own |
| **Public groups and channels** | no: a public group's key is in its link, and channels are not covered yet |
| **Your public key and signatures** | no, they stay classical, as everywhere on Nostr |

It covers what is sent from the moment both sides have it. A person on
another Nostr app, or on an older version, gets the classical encryption, and
their chat shows no protection mark; so does a group with such a member. The
chat archive and the group keys kept in Veydan Cloud are only as strong as
the vault of each person in the chat.

A new device of yours is confirmed once: from another of your devices, with a
key backup, or with your seed phrase when its copy carries the protection
("Copies for recovery" in the app shows it).

[How it works, and its limits](crates/pq/SCHEME.md). The scheme has not had
an external audit yet.

## Where your data lives

| System | Folder |
|---|---|
| Windows | `%APPDATA%\net.veydan.space` |
| macOS | `~/Library/Application Support/net.veydan.space` |
| Linux | `~/.local/share/net.veydan.space` |

Run several independent copies side by side with `--workdir <folder>`: each
keeps everything in its own folder.

## The Veydan family

| | App | What it is |
|---|---|---|
| <img src="docs/images/logo.png" width="36" alt=""> | **Veydan Space** | Everything below in one workspace, plus browser profiles, proxies and SSH |
| <img src="https://raw.githubusercontent.com/veydanproject/Veydan-Notes/main/docs/images/logo.png" width="36" alt=""> | [Veydan Notes](https://github.com/veydanproject/Veydan-Notes) | Markdown notes with end-to-end encrypted sync |
| <img src="https://raw.githubusercontent.com/veydanproject/Veydan-Pass/main/docs/images/logo.png" width="36" alt=""> | [Veydan Pass](https://github.com/veydanproject/Veydan-Pass) | Passwords and one-time codes, encrypted and synced |
| <img src="https://raw.githubusercontent.com/veydanproject/Veydan-Chat/main/docs/images/logo.png" width="36" alt=""> | [Veydan Chat](https://github.com/veydanproject/Veydan-Chat) | End-to-end encrypted chat on Nostr |

## Feedback

Found a bug or have an idea? [Open an issue](https://github.com/veydanproject/Veydan-Space/issues).
Developers: see [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) for building from
source.

## License

Copyright © 2026 **Veydan Project**.

Developed by **Rookbeam Technologies LLC**, USA.

Veydan Space is **free and open-source** software under the
[GNU Affero General Public License, version 3](https://www.gnu.org/licenses/agpl-3.0.html) (`AGPL-3.0-only`):
see [`LICENSE`](LICENSE), the copyright, the additional terms and the commercial
licence in [`NOTICE.md`](NOTICE.md), a summary in [`LICENSE-SUMMARY.md`](LICENSE-SUMMARY.md)
and the licences of what it is built from in
[`THIRD-PARTY-LICENSES.md`](THIRD-PARTY-LICENSES.md).

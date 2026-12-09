# Post-quantum protection in Veydan

This is the open description of the post-quantum protection of Veydan Chat
and of the chat in Veydan Space, from version 5.3.0. It says what is
protected, how, and what is not. The exact bytes of the seal, the envelope
and the key record are in this crate, with test vectors (`golden/`) and the
known answers of NIST for ML-KEM-768 (`kat/`).

## The threat

Veydan Chat runs on Nostr. Every account is a secp256k1 key pair, and the
public key (npub) is public by design. Today a message is sealed with NIP-44:
an elliptic-curve Diffie-Hellman exchange between keys of that curve. A
quantum computer large enough to run Shor's algorithm would compute the
private key from the public one, and with it open everything sealed to that
key.

Nobody needs such a computer today to profit from it later: a relay, a
network or a storage provider can record the ciphertext now and decrypt it
the day the computer exists ("harvest now, decrypt later"). The protection
below is against that adversary: one who records today and gets a quantum
computer later. An adversary who has a quantum computer at the time of the
attack and forges signatures is outside it (see the last section).

## The idea: hybrid, not a replacement

Each protected seal is made with two key exchanges at once: the classical
ECDH on secp256k1, as in NIP-44, and ML-KEM-768, the key encapsulation
mechanism standardised by NIST in FIPS 203. The two shared secrets go
together into one key. To open the seal one needs both private keys: if
ML-KEM-768 is ever broken, the classical half still holds as it does today;
if the curve falls to a quantum computer, ML-KEM-768 holds. No new primitive
is invented: only standard ones (ML-KEM-768, secp256k1, HKDF-SHA256, ChaCha20,
HMAC-SHA256) and the body of NIP-44 v2. The combiner, the wrap and the
envelope below are our own composition of published constructions (the
hybrid key exchange of TLS 1.3, the key derivation of NIST SP 800-56C and the
combiners of the hybrid KEM drafts of the IRTF).

The protection is on for every account of the app, with no switch. It covers
what is sent from the moment both sides have it; what was sent before stays
under the classical encryption it had.

## The secret of an account

An account gets a post-quantum secret: 32 random bytes. It is **not**
derived from the account key, so whoever computes the account key from the
npub does not get it. Every key the protection uses comes from this secret
by HKDF-SHA256 with the salt `veydan-pq` and a label:

| Label | What it gives |
|---|---|
| `kem/1` | the 64-byte seed `d ‖ z` of the account's ML-KEM-768 key (FIPS 203, key generation from a seed) |
| `vault/1` | the post-quantum half of the password of the Veydan Cloud vault |
| `presence/1` | the post-quantum half of the keys of online status |
| `sig/1` | reserved for a post-quantum signature key; not used |

The same secret gives the same ML-KEM-768 key on every device of the account.
The secret has a **generation**, a number that starts at 1 and grows when the
secret is made anew (for example after a device was lost).

## The key record

An account publishes its ML-KEM-768 public key in its own replaceable Nostr
event of **kind 10390**, signed by the account key, without tags. Its content
is:

```json
{"v":1,"kem":{"alg":"ml-kem-768","key":"<base64 of 1184 bytes>"},"gen":1,"sig":null}
```

A reader takes only version 1 and `ml-kem-768`, checks the key as FIPS 203
section 7.2 asks (length and every coefficient below q), skips unknown fields
and refuses a field written twice. `sig` is the place for a future signature
key and is not read. The key is a separate event, not a field of the profile
(kind 0), so that another client that edits the profile does not erase it.

## The hybrid seal

Sender and receiver compute one 32-byte key `K`. The sender holds a one-time
secp256k1 key `e` (public `E`); the receiver has the npub `P` and the ML-KEM
key `ek` from the key record:

```text
ss_m, ct = ML-KEM-768.Encaps(ek)
ss_x     = x coordinate of e · P                     (as NIP-44 computes it)
K        = HKDF-SHA256(salt = label,
                       ikm  = ss_m ‖ ss_x,
                       info = version ‖ ct ‖ E ‖ ek ‖ P ‖ context)
```

The two secrets alone are the input keying material, the ML-KEM one first, as
in the hybrid key exchange of TLS 1.3 and the hybrid secret of NIST SP 800-56C
rev. 2. Everything public goes into `info`: both ciphertexts (`ct`, `E`) and
both public keys (`ek`, `P`) in full, as KEM combiners that assume nothing of
their parts require. So `K` stays secret while either ML-KEM-768 or the ECDH
holds, and it belongs to one ciphertext, one sender key and one receiver.

`K` then takes the place of the conversation key of NIP-44 v2: the body is a
NIP-44 v2 payload (ChaCha20, HMAC-SHA256, the same padding) under `K`.

**The gift wrap.** A direct message keeps the shape of NIP-17 and NIP-59: the
rumor, the seal (kind 13, signed by the author) and the gift wrap (kind 1059,
signed by a one-time key). Only the encryption of the outer layer changes:

```text
content = base64( 0x50 ‖ ct (1088 bytes) ‖ NIP-44 v2 payload under K )
label "veydan-pq-wrap/1", version 0x50, E = the key of the wrap event, empty context
```

The first byte is `0x50` where NIP-44 v2 has `0x02`: a client without the
layer reads "unknown version" and passes the wrap by. A protected wrap is
1089 bytes larger before base64.

**The envelope of a group key.** A 32-byte secret for one person:

```text
envelope = 0x51 ‖ ct (1088) ‖ E (32) ‖ NIP-44 v2 payload under K       1220 bytes
label "veydan-pq-env/1", version 0x51, a fresh one-time key per envelope,
context = "veydan-group-env/1" ‖ group id ‖ key id ‖ author of the operation
```

An envelope opens only under the context it was sealed for, and it does not
say who made it: the signed operation of the group that carries it does.

## When a message is sealed this way

Every copy of a wrap, the one to the other person and the copy to one's own
devices, is decided on its own:

- the device holds the person's key record: the hybrid seal;
- the relays answered, in full, that the person has no key record: classical
  NIP-44, as before;
- the relays have not answered: a wrap that carries words or secrets (a
  message, an edit, a file, a reaction, an invitation, a request to join, a
  note of a channel) is **not sent** and the app says so; it is never sent
  classically because the relays were silent.

**No downgrade.** A key record once seen is kept: a later "no record", a
deleted record, a record of a lower generation or a failed seal never brings
the classical seal back to that person. A record of a higher generation is
taken, and the chat says that the person's protection key changed. A device
that does not yet know the key of its own account waits for the relays before
it sends.

A chat shows a protection mark when this device is confirmed (it holds the
secret of its account), seals to the person in the hybrid way, and the last
message the person sent since both keys were known, if there is one, came
sealed the same way. Each message also carries how it came; a message
that came or went without the protection is marked in a protected chat.

## A new device

The secret never travels by a path that the account key alone opens: not by
Veydan Cloud sync, not by a note to oneself. It reaches a device in one of
these ways:

- **Linking from another device.** The new device makes a one-time ML-KEM-768
  key pair and publishes its public key in the event of the linking code. The
  device that already holds the secret seals the account to that key with the
  hybrid seal. An app that publishes no such key gets the account without the
  secret.
- **The 12 recovery words** of Veydan Cloud. The copy under the words carries
  the secret only when the app could put it there: not when a share of the
  words went to, or came back from, a trusted person in a classical wrap, not
  when the trusted people were chosen before the protection, not while the
  device does not know how the shares went, and not while an older version on
  another device of the account still writes the copy in its earlier format.
  Without the secret the words bring the account back unprotected. "Copies
  for recovery" in the app shows which copies carry it.
- **A key backup**: a string protected by a password (scrypt and
  XChaCha20-Poly1305, as NIP-49) that holds the account key, the secret and
  its generation.
- **A full backup of Veydan Space**: a file encrypted with the password of
  the backup holds the data of the app, the secret with it; restoring it
  brings the secret back.

"Confirm this device" brings the secret to a device that is already signed
in, by the first three ways. A device signed in with the account key alone
sends protected messages but cannot open them: it keeps the protected wraps
that reach it, for up to 30 days and up to a limit of their number and size,
and opens them once it is confirmed. A device that is never confirmed just stops
reading new protected messages. Another Nostr client signed in with the same
key cannot open protected wraps either.

## Groups

The messages of a group are encrypted with the group's key (AES-256-GCM). The
key of a private group goes from the device that sets it to each holder in an
envelope: hybrid to a holder whose key record is known, classical to one the
relays said has none; a holder about whom nothing is known yet gets the key
later, by the same rule, once the relays answer. A private group is marked
protected only when its current key went to every holder in hybrid envelopes.
When a person without the protection joins, the group key changes and the
group loses its mark until that person has the protection.

Public groups are not covered: their key is derived from the group's link,
which is shared openly by design.

## Calls

A call between two people is encrypted by DTLS-SRTP between the two devices.
Each app offers the hybrid group X25519MLKEM768 (ML-KEM-768 with X25519) over
DTLS 1.3, with a classical X25519 share beside it. Two apps of this version
agree on the hybrid; an older app answers with X25519 in the same round trip.
In a group call the link to the call server uses classical DTLS 1.2. Sound
and picture are encrypted end to end with keys derived from a secret of the
call, which travels in the group's own messages under the group's key: they
are as protected as that key is (see Groups).

## Veydan Cloud sync

The vault of Veydan Cloud keeps a random vault key, wrapped under a password
the device makes (Argon2id, XChaCha20-Poly1305; the format of the vault is
unchanged). Before, that password came from the account key alone. Now it
comes from both, and `k_vault` below is that password:

```text
k_cl    = HKDF-SHA256(account key, salt "veydan-cloud", info "sync-vault-passphrase/1")
k_pq    = HKDF-SHA256(post-quantum secret, salt "veydan-pq", info "vault/1")
k_vault = HKDF-SHA256(salt "veydan-vault-pass/2", ikm = k_pq ‖ k_cl,
                      info = 0x02 ‖ npub ‖ generation ‖ vault id)
```

A new vault made by a device that holds the secret is made this way. An
existing one is wrapped again under the new password once a copy of the
secret exists outside the device (12 words whose copy carries it, a key
backup or another confirmed device). Wrapping again does not help against
someone who already recorded the old wrap, so the app offers to make the
vault anew: everything is copied under a new vault key, and the old vault is
deleted after a while. What the old vault held stays as readable as before to
whoever recorded it.

The chat archive and the keys of groups sit in the vault of every person in
the chat or the group, and are only as strong as each of those vaults. A
vault still closed by the account key alone opens to whoever computes that
key; one only wrapped again opens to whoever recorded its old wrap. The mark
of a group cannot see the vaults of the other members: a group's key is
fully protected only when every member has an updated app and a vault made
anew. The protection mark of a chat speaks of how its messages travel, not
of any vault. With recovery set up, the vault key also lies in the copy
under the 12 words, protected as described under Recovery below.

## Connections (TLS)

The TLS connections the app opens itself offer X25519MLKEM768 first, with a
classical X25519 share beside it. A server that supports it agrees on the
hybrid; one that does not picks X25519 in the same round trip. Connections of
the browser profiles of Veydan Space are not the app's own and are not covered
here.

## What is not covered

- **Signatures and identity.** The npub, the signatures of events and the key
  record itself stay on secp256k1. Whoever can forge signatures at the time of
  the attack can publish a key record of a higher generation for an account.
  Post-quantum signatures are not in this release.
- **No forward secrecy.** The keys of a person last until the secret is made
  anew. Whoever obtains both the account key and the post-quantum secret of an
  account, for example from one of its devices, opens what was recorded for
  it.
- **Metadata.** Relays still see the recipient, the time and the size of each
  wrap.
- **The past.** What was sent before both sides had the protection keeps the
  classical encryption it had.
- **People without the protection.** Another Nostr client, or an older
  version, gets classical NIP-44. Their chat shows no protection mark.
- **Public groups**, as said above.
- **What the app sends by itself before the relays answer.** The signals of a
  call (its connection data, not its media), delivery and read receipts, the
  "typing" signal, notes to one's own devices, signals about a chat that carry
  no secret, and requests and refusals about groups that carry no key take the
  key the device already holds, and go classical until the relays have
  answered. The "typing" signal is always classical.
- **A "no record" is believed for an hour.** When the relays say that a
  person has no key record, the app keeps that answer for an hour: a person
  who turns the protection on within that hour may still get classical
  messages, marked as such.
- **Online status.** One key of online status per period is told to every
  contact, each copy sealed with what the device holds for that contact. A
  single classical copy, to a contact without the protection, gives whoever
  breaks it the online status that every contact sees in that period.
- **The list one's devices share.** Chats and contacts, invitations with
  their secrets and one's private servers travel between one's own devices in
  a list sealed classically to oneself.
- **The journal of a group.** A welcome into a group carries its signed
  journal: name, description, members and their roles. A newcomer without the
  protection gets it in a classical wrap.
- **Channels.** What the app sends to the keeper of a channel, the account that
  serves it, goes classical: the keeper has no key record yet.
- **Push from a private server.** It is sealed classically to the push key of
  the device and names the event it is about, not its content.
- **Recovery.** The copy under the 12 words is protected by the 128-bit secret
  of the words through a memory-hard function, not by ML-KEM. A share of the
  words sent to, or an answer coming back from, a trusted person without the
  protection goes classical.
- **Reports.** A report sends the messages one chooses to attach in a form the
  moderators can read.
- **A generation at its maximum.** A key record with the highest possible
  generation stops the account's key from ever changing again; only the
  holder of the account key can publish one.
- **The mark of a chat** relies on the time the sender writes into a message.

## Audit

The scheme uses the NIST standard ML-KEM-768 and published constructions. It
has not had an external audit.

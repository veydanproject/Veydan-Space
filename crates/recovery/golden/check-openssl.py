#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Veydan Project
# SPDX-License-Identifier: AGPL-3.0-only
# Additional terms of the licence (its section 7): NOTICE.md
#
# recovery-v2.json, the fixed vector of the key backup v2,
# vault-pass-v2.json (the passphrase v2 of the sync vault) and
# vault-origin-seal.json (the seal of its origin) recomputed by
# somebody else's code: every sealed value is made again from the inputs of
# the file with the command line of OpenSSL (3.2 or newer: it has Argon2id)
# and compared. OpenSSL does HKDF, HMAC, Argon2id, scrypt, ChaCha20 and Poly1305;
# Python writes the CBOR and the bech32 by its own few lines (which is the
# second writer of both), moves the bytes between the commands and does no
# cryptography but SHA-256 and the subtraction of the ChaCha20 input words
# that turns the first block of key stream into HChaCha20.
#
#   python3 crates/recovery/golden/check-openssl.py [openssl] [recovery-v2.json]
#
# It is run by hand when the golden file is made (2026-12-05: OpenSSL
# 4.1.0); no test and no build depends on it.
import hashlib, json, os, struct, subprocess, sys

OPENSSL = sys.argv[1] if len(sys.argv) > 1 else 'openssl'
GOLDEN = sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(os.path.abspath(__file__)), 'recovery-v2.json')
g = json.load(open(GOLDEN))
i = g['inputs']

def run(args, data=None):
    return subprocess.run([OPENSSL] + args, input=data, capture_output=True, check=True).stdout

def check(name, got, want_hex):
    ok = got.hex() == want_hex
    print(('ok   ' if ok else 'FAIL ') + name)
    if not ok:
        print('   got ', got.hex()[:96]); print('   want', want_hex[:96]); sys.exit(1)

# ── The primitives, by OpenSSL ──────────────────────────────────────────

def hkdf(key, salt, info, n):
    return run(['kdf', '-keylen', str(n), '-binary', '-kdfopt', 'digest:SHA256', '-kdfopt', 'hexkey:' + key.hex(),
                '-kdfopt', 'hexsalt:' + salt.hex(), '-kdfopt', 'hexinfo:' + info.hex(), 'HKDF'])

def argon2id(password, salt, m_kib, t, p):
    return run(['kdf', '-keylen', '32', '-binary', '-kdfopt', 'hexpass:' + password.hex(), '-kdfopt', 'hexsalt:' + salt.hex(),
                '-kdfopt', 'iter:%d' % t, '-kdfopt', 'memcost:%d' % m_kib, '-kdfopt', 'lanes:%d' % p, 'ARGON2ID'])

def scrypt(password, salt, log_n):
    return run(['kdf', '-keylen', '32', '-binary', '-kdfopt', 'hexpass:' + password.hex(), '-kdfopt', 'hexsalt:' + salt.hex(),
                '-kdfopt', 'n:%d' % (1 << log_n), '-kdfopt', 'r:8', '-kdfopt', 'p:1',
                '-kdfopt', 'maxmem_bytes:%d' % (1 << 30), 'SCRYPT'])

def chacha20(key, counter_and_nonce, data):
    # OpenSSL's 16 bytes of "iv" are the last four words of the ChaCha20
    # input: the block counter (little-endian) and the 12 bytes of nonce.
    return run(['enc', '-chacha20', '-K', key.hex(), '-iv', counter_and_nonce.hex()], data)

def poly1305(key, data):
    return run(['mac', '-binary', '-macopt', 'hexkey:' + key.hex(), 'POLY1305'], data)

def hchacha20(key, nonce16):
    # A block of key stream is permute(input) + input, word by word; the
    # HChaCha20 of draft-irtf-cfrg-xchacha is words 0..3 and 12..15 of
    # permute(input). Their input words are the constants and the 16 bytes
    # given: subtract them.
    block = struct.unpack('<16I', chacha20(key, nonce16, bytes(64)))
    start = struct.unpack('<4I', b'expand 32-byte k') + (0,) * 8 + struct.unpack('<4I', nonce16)
    words = [(block[w] - start[w]) & 0xffffffff for w in (0, 1, 2, 3, 12, 13, 14, 15)]
    return struct.pack('<8I', *words)

def pad16(data):
    return bytes(-len(data) % 16)

def xchacha20poly1305(key, nonce24, aad, plaintext):
    # draft-irtf-cfrg-xchacha 2.3 over RFC 8439 2.8.
    subkey = hchacha20(key, nonce24[:16])
    nonce12 = bytes(4) + nonce24[16:]
    poly_key = chacha20(subkey, struct.pack('<I', 0) + nonce12, bytes(32))
    ct = chacha20(subkey, struct.pack('<I', 1) + nonce12, plaintext)
    mac_data = aad + pad16(aad) + ct + pad16(ct) + struct.pack('<QQ', len(aad), len(ct))
    return ct + poly1305(poly_key, mac_data)

# The pieces against vectors that are nobody's of ours, before they are
# trusted with ours: draft-irtf-cfrg-xchacha-03, 2.2.1 and A.3.1.
check('HChaCha20 of the draft (2.2.1)',
      hchacha20(bytes(range(32)), bytes.fromhex('000000090000004a0000000031415927')),
      '82413b4227b27bfed30e42508a877d73a0f9e4d58a74a853c12ec41326d3ecdc')
check('XChaCha20-Poly1305 of the draft (A.3.1)',
      xchacha20poly1305(bytes(range(0x80, 0xa0)), bytes(range(0x40, 0x58)), bytes.fromhex('50515253c0c1c2c3c4c5c6c7'),
                        b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it."),
      'bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452'
      '2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff921f9664c97637da9768812f615c68b13b52e'
      'c0875924c1c7987947deafd8780acf49')

# ── CBOR as the formats write it: shortest heads, definite lengths ──────

def head(major, n):
    m = major << 5
    if n < 24: return bytes([m | n])
    if n < 1 << 8: return bytes([m | 24, n])
    if n < 1 << 16: return bytes([m | 25]) + struct.pack('>H', n)
    if n < 1 << 32: return bytes([m | 26]) + struct.pack('>I', n)
    return bytes([m | 27]) + struct.pack('>Q', n)

def cbor(v):
    if v is None: return b'\xf6'
    if isinstance(v, int): return head(0, v)
    if isinstance(v, bytes): return head(2, len(v)) + v
    if isinstance(v, str): return head(3, len(v.encode())) + v.encode()
    # A map is a list of pairs: the order is the format's, not the encoder's.
    return head(5, len(v)) + b''.join(cbor(k) + cbor(x) for k, x in v)

npub, nsec, pqs = (bytes.fromhex(i[k]) for k in ('npub_hex', 'nsec_hex', 'pqs_hex'))
PQ = [('gen', i['pq_generation']), ('pqs', pqs)]
SYNC = {
    'cloud': [('vault_id', i['sync_vault_id']), ('vmk', bytes.fromhex(i['vmk_hex'])), ('storage', 'cloud')],
    's3': [('vault_id', i['sync_vault_id']), ('vmk', bytes.fromhex(i['vmk_hex'])), ('storage', 's3'),
           ('access', [(k, i['s3'][k]) for k in ('endpoint', 'region', 'bucket', 'prefix', 'access_key', 'secret_key', 'path_style')])],
    None: None,
}

# ── The device link ─────────────────────────────────────────────────────

t_pub = bytes.fromhex(i['t_pub_hex'])
link_key = argon2id(i['link_code'].encode(), hashlib.sha256(t_pub).digest()[:16], 65536, 3, 1)
for name, v in g['device_link'].items():
    if not isinstance(v, dict):
        continue
    holds = v['holds']
    if v['kind'] == 'account':
        payload = [('v', 2), ('kind', 'account'), ('npub', npub), ('nsec', nsec), ('created_at', i['created_at']),
                   ('sync', SYNC[holds['sync']]), ('pq', PQ if holds['pq'] else None)]
    else:
        payload = [('v', 2), ('kind', 'confirm'), ('npub', npub), ('created_at', i['created_at']), ('pq', PQ)]
    payload = cbor(payload)
    check('device link %s: payload' % name, payload, v['payload_cbor_hex'])
    nonce = bytes.fromhex(v['nonce_hex'])
    blob = b'\x02' + nonce + xchacha20poly1305(link_key, nonce, b'veydan-device-link/2' + t_pub, payload)
    check('device link %s: blob (%d bytes)' % (name, len(blob)), blob, v['blob_hex'])

# ── The proof of a code event ───────────────────────────────────────────

def hmac_sha256(key, data):
    return run(['mac', '-binary', '-digest', 'SHA256', '-macopt', 'hexkey:' + key.hex(), 'HMAC'], data)

o = g['link_offer']
# No salt: RFC 5869 reads an absent one as HashLen zeros.
k_offer = hkdf(link_key, bytes(32), o['info'].encode(), 32)
kem_key = bytes.fromhex(o['kem_key_hex'])
for purpose in ('account', 'confirm'):
    mac = hmac_sha256(k_offer, t_pub + bytes([len(purpose)]) + purpose.encode() + kem_key)
    check('link offer %s: mac' % purpose, mac, o[purpose])

# ── The escrow ──────────────────────────────────────────────────────────

escrow_enc = hkdf(bytes.fromhex(i['rk_hex']), b'veydan-recovery', b'veydan-recovery/escrow-enc/1', 32)
check('escrow_enc = HKDF(rk, veydan-recovery, veydan-recovery/escrow-enc/1)', escrow_enc, i['escrow_enc_hex'])
salt = bytes.fromhex(g['escrow']['salt_hex'])
escrow_key = argon2id(escrow_enc, salt, 65536, 3, 1)
auth_pub = bytes.fromhex(i['auth_pubkey_hex'])
for name, v in g['escrow'].items():
    if not isinstance(v, dict):
        continue
    holds = v['holds']
    lock = [('vault_id', i['lock_vault_id']), ('vault_key', bytes.fromhex(i['lock_vault_key_hex']))] if holds['lock'] else None
    plaintext = cbor([('v', 2), ('npub', npub), ('created_at', i['created_at']), ('generation', i['rk_generation']), ('nsec', nsec),
                      ('sync', SYNC[holds['sync']]), ('lock', lock),
                      ('recovery', [(k, i['recovery'][k]) for k in ('k', 'n', 'generation')]),
                      ('pq', PQ if holds['pq'] else None)]
                     + ([('pq_why', holds['pq_why'])] if holds.get('pq_why') else []))
    check('escrow %s: plaintext' % name, plaintext, v['plaintext_cbor_hex'])
    nonce = bytes.fromhex(v['nonce_hex'])
    sealed = b'\x02' + struct.pack('>III', 65536, 3, 1) + salt + nonce + xchacha20poly1305(escrow_key, nonce, b'veydan-escrow/2' + auth_pub, plaintext)
    check('escrow %s: sealed (%d bytes)' % (name, len(sealed)), sealed, v['sealed_hex'])

# ── The key backup v2 (crates/messenger/identity/src/keys.rs, VECTOR) ───

CHARSET = 'qpzry9x8gf2tvdw0s3jn54khce6mua7l'

def bech32(hrp, data):
    # BIP-173: 8 bits to 5 with zero padding, the checksum of constant 1.
    acc = bits = 0
    values = []
    for b in data:
        acc, bits = (acc << 8) | b, bits + 8
        while bits >= 5:
            bits -= 5
            values.append((acc >> bits) & 31)
    if bits:
        values.append((acc << (5 - bits)) & 31)
    def polymod(vs):
        chk = 1
        for v in vs:
            top, chk = chk >> 25, ((chk & 0x1ffffff) << 5) ^ v
            for n, gen in enumerate((0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3)):
                chk ^= gen if (top >> n) & 1 else 0
        return chk
    expanded = [ord(c) >> 5 for c in hrp] + [0] + [ord(c) & 31 for c in hrp]
    mod = polymod(expanded + values + [0] * 6) ^ 1
    return hrp + '1' + ''.join(CHARSET[v] for v in values + [(mod >> 5 * (5 - n)) & 31 for n in range(6)])

# The inputs of the vector, as the test `backup_v2_fixed_vector` has them:
# the key of the NIP-06 vector, the secret and the generation of this
# file, salt 11…, nonce 22…, the real cost 2^16.
BACKUP_NSEC = bytes.fromhex('7f7ff03d123792d6ac594bfa67bf6d0c0ab55b6b1fdb6249303fe861f1ccba9a')
BACKUP_PASSWORD = b'correct horse battery staple'
BACKUP_VECTOR = ('vbackup1qggpzyg3zyg3zyg3zyg3zyg3zyg3zg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg39ps7qczt92df97ruwyswhn2jwnqc2x6qk5c34'
                 'uv408d38s84fvn9emvewyg2fm28v7glx2fnxtgkhr78lkk62l6cgvs3nzfk8fzzht3nndar3cgj0ud39nzvr0jzemctadt5vcsf5stfz')
header = bytes([2, 16]) + bytes([0x11] * 16) + bytes([0x22] * 24)
backup_key = scrypt(BACKUP_PASSWORD, header[2:18], 16)
body = xchacha20poly1305(backup_key, header[18:], b'veydan-backup/2' + header, BACKUP_NSEC + struct.pack('>I', i['pq_generation']) + pqs)
made = bech32('vbackup', header + body)
check('key backup v2: string (%d characters)' % len(made), made.encode(), BACKUP_VECTOR.encode().hex())

# ── The passphrase v2 of the sync vault (vault-pass-v2.json) ────────────
# internal/cloud-recovery.md 14.2: three HKDF, all by OpenSSL.
vp = json.load(open(os.path.join(os.path.dirname(os.path.abspath(GOLDEN)), 'vault-pass-v2.json')))
vi = vp['inputs']
k_cl = hkdf(bytes.fromhex(vi['nsec_hex']), b'veydan-cloud', b'sync-vault-passphrase/1', 32)
check('vault passphrase v2: k_cl', k_cl, vp['k_cl_hex'])
k_pq = hkdf(bytes.fromhex(vi['pqs_hex']), b'veydan-pq', b'vault/1', 32)
check('vault passphrase v2: k_pq', k_pq, vp['k_pq_hex'])
for v in vp['vectors']:
    info = bytes([2]) + bytes.fromhex(vi['npub_hex']) + struct.pack('>I', v['generation']) + bytes.fromhex(vi['vault_id'])
    okm = hkdf(k_pq + k_cl, b'veydan-vault-pass/2', info, 32)
    check('vault passphrase v2: generation %d' % v['generation'], okm, v['okm_hex'])
    check('vault passphrase v2: base64 of generation %d' % v['generation'],
          run(['base64', '-A'], okm), v['passphrase'].encode().hex())
# ── The seal of the origin of the sync vault (vault-origin-seal.json) ───
# internal/cloud-recovery.md 14.2: two HKDF and one HMAC, all by OpenSSL;
# Python writes the bytes of the claim from the fields of the vector.
vo = json.load(open(os.path.join(os.path.dirname(os.path.abspath(GOLDEN)), 'vault-origin-seal.json')))
oi = vo['inputs']
k_pq = hkdf(bytes.fromhex(oi['pqs_hex']), b'veydan-pq', b'vault/1', 32)
check('vault origin seal: k_pq', k_pq, vo['k_pq_hex'])
for v in vo['vectors']:
    claim = b'veydan-vault-origin/1\x00' + bytes.fromhex(v['vault_id']) + bytes([len(v['kind'])]) + v['kind'].encode()
    claim += struct.pack('>I', v['moves']) + struct.pack('>I', v['generation'])
    claim += struct.pack('>I', v['lived']) + struct.pack('>I', v['revision']) + struct.pack('>H', len(v['ancestors']))
    claim += b''.join(bytes.fromhex(a) for a in v['ancestors'])
    words = sorted(v['exposed'], key=lambda w: w[0].encode())
    claim += struct.pack('>H', len(words))
    for why, at in words:
        claim += bytes([len(why)]) + why.encode() + struct.pack('>Q', at)
    check('vault origin seal: claim of generation %d' % v['generation'], claim, v['claim_hex'])
    info = bytes([1]) + bytes.fromhex(oi['npub_hex']) + struct.pack('>I', v['generation'])
    key = hkdf(k_pq, b'veydan-vault-origin/1', info, 32)
    check('vault origin seal: key of generation %d' % v['generation'], key, v['key_hex'])
    mac = run(['mac', '-binary', '-digest', 'SHA256', '-macopt', 'hexkey:' + key.hex(), 'HMAC'], claim)
    check('vault origin seal: mac of generation %d' % v['generation'], mac, v['mac_hex'])
print('all of recovery-v2.json, the backup vector, vault-pass-v2.json and vault-origin-seal.json recomputed with', run(['version']).decode().strip())

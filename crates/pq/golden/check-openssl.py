#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Veydan Project
# SPDX-License-Identifier: AGPL-3.0-only
# Additional terms of the licence (its section 7): NOTICE.md
#
# pq-v1.json recomputed by somebody else's code: every value of the golden
# file is made again with the command line of OpenSSL (3.5 or newer: it
# has ML-KEM) and compared. OpenSSL makes the ML-KEM-768 key from the seed,
# decapsulates, does the ECDH on secp256k1, HKDF, HMAC and ChaCha20; Python
# moves the bytes between its commands and does no cryptography but the
# SHA-256 of a value the file gives by its hash. The wrap of a long
# plaintext (wrap_long) is given by its hash, so it is made here again, as
# the sender makes it, from the ML-KEM ciphertext of the file.
#
#   python3 crates/pq/golden/check-openssl.py [openssl] [pq-v1.json]
#
# It is run by hand when the golden file is made (2026-12-05: OpenSSL
# 4.1.0, and again the same day with wrap_long); no test and no build
# depends on it.
import base64, hashlib, json, os, subprocess, sys, tempfile

OPENSSL = sys.argv[1] if len(sys.argv) > 1 else 'openssl'
GOLDEN = sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(os.path.abspath(__file__)), 'pq-v1.json')
g = json.load(open(GOLDEN))
tmp = tempfile.mkdtemp()

def run(args, data=None):
    return subprocess.run([OPENSSL] + args, input=data, capture_output=True, check=True).stdout

def path(name, data=None):
    p = os.path.join(tmp, name)
    if data is not None:
        open(p, 'wb').write(data)
    return p

def hkdf(key, salt, info, n, mode=None):
    args = ['kdf', '-keylen', str(n), '-binary', '-kdfopt', 'digest:SHA256', '-kdfopt', 'hexkey:' + key.hex()]
    if salt is not None:
        args += ['-kdfopt', 'hexsalt:' + salt.hex()]
    args += ['-kdfopt', 'hexinfo:' + info.hex()]
    if mode:
        args += ['-kdfopt', 'mode:' + mode]
    return run(args + ['HKDF'])

def check(name, got, want_hex):
    ok = got.hex() == want_hex
    print(('ok   ' if ok else 'FAIL ') + name)
    if not ok:
        print('   got ', got.hex()[:80]); print('   want', want_hex[:80]); sys.exit(1)

a = g['account']
pqs = bytes.fromhex(a['pqs_hex'])
seed = hkdf(pqs, b'veydan-pq', b'kem/1', 64)
check('kem seed = HKDF(pqs, veydan-pq, kem/1, 64)', seed, a['kem_seed_hex'])
for label in ['vault', 'presence', 'relations']:
    check(label + '/1', hkdf(pqs, b'veydan-pq', (label + '/1').encode(), 32), a[label + '_hex'])

# The ML-KEM-768 key of the seed, made by OpenSSL.
dk = path('dk.pem')
run(['genpkey', '-algorithm', 'ML-KEM-768', '-pkeyopt', 'hexseed:' + seed.hex(), '-out', dk])
ek = run(['pkey', '-in', dk, '-pubout', '-outform', 'DER'])[-1184:]
check('sha256(ek) of the key OpenSSL makes from the seed', hashlib.sha256(ek).digest(), a['kem_ek_sha256_hex'])
record = json.loads(g['record']['content'])
check('the key of the record is that ek', base64.b64decode(record['kem']['key']), ek.hex())
assert record == {'v': 1, 'kem': {'alg': 'ml-kem-768', 'key': record['kem']['key']}, 'gen': g['record']['gen'], 'sig': None}

def ec_private(scalar):  # SEC1 ECPrivateKey with the OID of secp256k1
    return bytes.fromhex('302e0201010420') + scalar + bytes.fromhex('a00706052b8104000a')

def ec_public(x):  # SubjectPublicKeyInfo of the point 02 ‖ x
    return bytes.fromhex('3036301006072a8648ce3d020106052b8104000a03220002') + x

def ecdh(scalar, x):
    return run(['pkeyutl', '-derive', '-inkey', path('sk.der', ec_private(scalar)), '-keyform', 'DER',
                '-peerkey', path('pk.der', ec_public(x)), '-peerform', 'DER'])

def open_body(k, payload, want_plain):
    assert payload[0] == 2
    nonce, ct, mac = payload[1:33], payload[33:-32], payload[-32:]
    keys = hkdf(k, None, nonce, 76, 'EXPAND_ONLY')
    got = run(['mac', '-binary', '-digest', 'SHA256', '-macopt', 'hexkey:' + keys[44:].hex(), '-in', path('m.bin', nonce + ct), 'HMAC'])
    check('  mac = HMAC-SHA256(hmac_key, nonce ‖ ciphertext)', got, mac.hex())
    padded = run(['enc', '-d', '-chacha20', '-K', keys[:32].hex(), '-iv', '00000000' + keys[32:44].hex(), '-in', path('c.bin', ct)])
    n = int.from_bytes(padded[:2], 'big')
    check('  plaintext', padded[2:2 + n], want_plain.hex())
    assert set(padded[2 + n:]) <= {0}

def hybrid(name, v, label, version, ct, sender_x, receiver_x, ecdh_scalar, ecdh_peer, context, payload, plain):
    print(name)
    run(['pkeyutl', '-decap', '-inkey', dk, '-in', path('ct.bin', ct), '-secret', path('ss.bin')])
    ss_m = open(path('ss.bin'), 'rb').read()
    check('  sha256(ct)', hashlib.sha256(ct).digest(), v['ct_sha256_hex'])
    check('  ss_m = ML-KEM-768.Decaps by OpenSSL', ss_m, v['ss_m_hex'])
    ss_x = ecdh(ecdh_scalar, ecdh_peer)
    check('  ss_x = ECDH by OpenSSL', ss_x, v['ss_x_hex'])
    info = bytes([version]) + ct + sender_x + ek + receiver_x + context
    k = hkdf(ss_m + ss_x, label, info, 32)
    check('  K = HKDF(salt = label, ikm = ss_m ‖ ss_x, info = version ‖ ct ‖ E ‖ ek ‖ P ‖ context)', k, v['k_hex'])
    open_body(k, payload, plain)

r = g['receiver']
nsec, npub = bytes.fromhex(r['nsec_hex']), bytes.fromhex(r['npub_hex'])

w = g['wrap']
raw = base64.b64decode(w['content'])
assert raw[0] == 0x50 and base64.b64encode(raw).decode() == w['content']
E = bytes.fromhex(w['wrapper_pk_hex'])
# The receiver's side: nsec · E; the sender's side must give the same x.
hybrid('wrap, opened as the receiver', w, b'veydan-pq-wrap/1', 0x50, raw[1:1089], E, npub, nsec, E, b'', raw[1089:], w['plaintext'].encode())
check('ss_x from the sender side', ecdh(bytes.fromhex(w['wrapper_sk_hex']), npub), w['ss_x_hex'])

e = g['envelope']
env = bytes.fromhex(e['envelope_hex'])
assert len(env) == 1220 and env[0] == 0x51
E = env[1089:1121]
check('the one-time key in the envelope', E, e['onetime_pk_hex'])
hybrid('envelope, opened as the receiver', e, b'veydan-pq-env/1', 0x51, env[1:1089], E, npub, nsec, E, bytes.fromhex(e['context_hex']), env[1121:], bytes.fromhex(e['payload_hex']))
check('ss_x from the sender side', ecdh(bytes.fromhex(e['onetime_sk_hex']), npub), e['ss_x_hex'])

# The wrap of a plaintext of 65536 bytes or more: the length the long way.
def padded_len(n):  # calc_padded_len of NIP-44, the same steps above 65535
    if n <= 32:
        return 32
    power = 1 << (n - 1).bit_length()
    chunk = 32 if power <= 256 else power // 8
    return chunk * ((n - 1) // chunk + 1)

l = g['wrap_long']
print('wrap_long, sealed as the sender')
plain = (l['plaintext_unit'] * l['plaintext_repeat']).encode()
assert len(plain) == l['plaintext_len'] and 65536 <= len(plain) < 2 ** 32
check('  sha256(plaintext)', hashlib.sha256(plain).digest(), l['plaintext_sha256_hex'])
ct = bytes.fromhex(l['ct_hex'])
E = bytes.fromhex(l['wrapper_pk_hex'])
run(['pkeyutl', '-decap', '-inkey', dk, '-in', path('ct.bin', ct), '-secret', path('ss.bin')])
ss_m = open(path('ss.bin'), 'rb').read()
check('  ss_m = ML-KEM-768.Decaps by OpenSSL', ss_m, l['ss_m_hex'])
ss_x = ecdh(bytes.fromhex(l['wrapper_sk_hex']), npub)
check('  ss_x = ECDH by OpenSSL, the sender side', ss_x, l['ss_x_hex'])
check('  ss_x from the receiver side', ecdh(nsec, E), l['ss_x_hex'])
k = hkdf(ss_m + ss_x, b'veydan-pq-wrap/1', bytes([0x50]) + ct + E + ek + npub, 32)
check('  K = HKDF(salt = label, ikm = ss_m ‖ ss_x, info = version ‖ ct ‖ E ‖ ek ‖ P)', k, l['k_hex'])
nonce = bytes.fromhex(l['nonce_hex'])
keys = hkdf(k, None, nonce, 76, 'EXPAND_ONLY')
head = bytes(2) + len(plain).to_bytes(4, 'big')
check('  the length: 0x0000 ‖ u32 big-endian', head, l['padded_head_hex'])
assert padded_len(len(plain)) == l['padded_len']
padded = head + plain + bytes(l['padded_len'] - len(plain))
ciphertext = run(['enc', '-e', '-chacha20', '-K', keys[:32].hex(), '-iv', '00000000' + keys[32:44].hex(), '-in', path('p.bin', padded)])
assert len(ciphertext) == 6 + l['padded_len']
mac = run(['mac', '-binary', '-digest', 'SHA256', '-macopt', 'hexkey:' + keys[44:].hex(), '-in', path('m.bin', nonce + ciphertext), 'HMAC'])
check('  mac = HMAC-SHA256(hmac_key, nonce ‖ ciphertext)', mac, l['mac_hex'])
content = base64.b64encode(bytes([0x50]) + ct + bytes([2]) + nonce + ciphertext + mac)
assert len(content) == l['content_len']
check('  sha256(content), content = base64(0x50 ‖ ct ‖ 0x02 ‖ nonce ‖ ciphertext ‖ mac)', hashlib.sha256(content).digest(), l['content_sha256_hex'])
print('all of golden/pq-v1.json recomputed with', run(['version']).decode().strip())

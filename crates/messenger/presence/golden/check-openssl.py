#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Veydan Project
# SPDX-License-Identifier: AGPL-3.0-only
# Additional terms of the licence (its section 7): NOTICE.md
#
# presence-v2.json recomputed by somebody else's code: every value of the
# golden file is made again with the command line of OpenSSL (3.0 or newer)
# and compared. OpenSSL does the HMAC, the HKDF and the public keys on
# secp256k1; Python moves the bytes between its commands and does no
# cryptography.
#
#   python3 -I crates/messenger/presence/golden/check-openssl.py [openssl] [presence-v2.json]
#
# Run by hand when the golden file is made (2026-12-05: OpenSSL 4.1.0); no
# test and no build depends on it.
import json, os, subprocess, sys, tempfile

OPENSSL = sys.argv[1] if len(sys.argv) > 1 else "openssl"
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
    if info is not None:
        args += ['-kdfopt', 'hexinfo:' + info.hex()]
    if mode:
        args += ['-kdfopt', 'mode:' + mode]
    return run(args + ['HKDF'])

def hmac(key, msg):
    return run(['mac', '-binary', '-digest', 'SHA256', '-macopt', 'hexkey:' + key.hex(), '-in', path('m.bin', msg), 'HMAC'])

def ec_private(scalar):
    return bytes.fromhex('302e0201010420') + scalar + bytes.fromhex('a00706052b8104000a')

def ec_public(x):
    return bytes.fromhex('3036301006072a8648ce3d020106052b8104000a03220002') + x

def x_only(scalar):
    der = run(['pkey', '-inform', 'DER', '-in', path('sk.der', ec_private(scalar)), '-pubout', '-outform', 'DER'])
    point = der[-65:]
    assert point[0] == 4
    return point[1:33]

def ecdh(scalar, x):
    return run(['pkeyutl', '-derive', '-inkey', path('sk.der', ec_private(scalar)), '-keyform', 'DER',
                '-peerkey', path('pk.der', ec_public(x)), '-peerform', 'DER'])

ORDER = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141

def is_scalar(b):
    v = int.from_bytes(b, 'big')
    return 0 < v < ORDER

def padded_len(n):
    if n <= 32:
        return 32
    power = 1 << (n - 1).bit_length()
    chunk = 32 if power <= 256 else power // 8
    return chunk * ((n - 1) // chunk + 1)

def nip44_payload(k, nonce, plain):
    keys = hkdf(k, None, nonce, 76, 'EXPAND_ONLY')
    padded = len(plain).to_bytes(2, 'big') + plain + bytes(padded_len(len(plain)) - len(plain))
    ct = run(['enc', '-e', '-chacha20', '-K', keys[:32].hex(), '-iv', '00000000' + keys[32:44].hex(), '-in', path('p.bin', padded)])
    mac = hmac(keys[44:], nonce + ct)
    return bytes([2]) + nonce + ct + mac

def nip44_open(k, payload):
    assert payload[0] == 2
    nonce, ct, mac = payload[1:33], payload[33:-32], payload[-32:]
    keys = hkdf(k, None, nonce, 76, 'EXPAND_ONLY')
    assert hmac(keys[44:], nonce + ct) == mac
    padded = run(['enc', '-d', '-chacha20', '-K', keys[:32].hex(), '-iv', '00000000' + keys[32:44].hex(), '-in', path('c.bin', ct)])
    n = int.from_bytes(padded[:2], 'big')
    assert set(padded[2 + n:]) <= {0} and len(padded) == padded_len(n) + 2
    return padded[2:2 + n]

GOLDEN = sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(os.path.abspath(__file__)), 'presence-v2.json')
g = json.load(open(GOLDEN))

def check(name, got, want_hex):
    ok = got.hex() == want_hex
    print(('ok   ' if ok else 'FAIL ') + name)
    if not ok:
        print('   got ', got.hex()); print('   want', want_hex); sys.exit(1)

i = g['inputs']
nsec, pqs, gen = bytes.fromhex(i['nsec_hex']), bytes.fromhex(i['pqs_hex']), i['generation']
npub = x_only(nsec)
check('npub of the nsec', npub, i['npub_hex'])
k_pq = hkdf(pqs, b'veydan-pq', b'presence/1', 32)
check('k_pq = HKDF(pqs, salt veydan-pq, info presence/1)', k_pq, g['k_pq_hex'])
PURPOSES = {'presence': (1, b'veydan-presence-v1'), 'focus': (2, b'veydan-focus-v1'), 'focus-content': (3, b'veydan-focus-content-v1')}
for v in g['vectors']:
    code, context = PURPOSES[v['purpose']]
    epoch = v['epoch']
    print(v['purpose'], 'epoch', epoch)
    k_cl = hmac(context, nsec + epoch.to_bytes(4, 'little'))
    check('  k_cl = HMAC-SHA256(context, nsec || epoch LE)', k_cl, v['k_cl_hex'])
    info = bytes([2, code]) + npub + gen.to_bytes(4, 'big') + epoch.to_bytes(4, 'big')
    check('  info = 0x02 || purpose || npub || generation BE || epoch BE', info, v['info_hex'])
    okm = hkdf(k_pq + k_cl, b'veydan-presence/2', info, 32)
    check('  okm = HKDF(salt veydan-presence/2, ikm k_pq || k_cl, info)', okm, v['okm_hex'])
    if 'public_hex' in v:
        assert is_scalar(okm)
        check('  the public key OpenSSL makes of it', x_only(okm), v['public_hex'])
print('all of', os.path.basename(GOLDEN), 'recomputed with', run(['version']).decode().strip())

#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Veydan Project
# SPDX-License-Identifier: AGPL-3.0-only
# Additional terms of the licence (its section 7): NOTICE.md
"""The safety code of golden/pq-safety.json computed a second time, by the standard library of
Python alone (internal/messenger-wire.md §3, «Код безопасности»): from the public keys and the
protection keys of the file, the digest, the twelve groups, the QR and the mark. Prints `ok`
or the first difference. `--write` fills the computed fields of the file instead."""
import base64, hashlib, json, os, sys

LABEL = b"veydan-pq-safety/1\0"
PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "pq-safety.json")


def side(person):
    return bytes.fromhex(person["pubkey_hex"]) + hashlib.sha256(base64.b64decode(person["kem_key_b64"])).digest()


def code(a, b):
    low, high = sorted([side(a), side(b)])
    d = hashlib.sha512(LABEL + low + high).digest()
    groups = ["%05d" % (int.from_bytes(d[i * 5:i * 5 + 5], "big") % 100000) for i in range(12)]
    return {"d_hex": d.hex(), "groups": groups, "qr": "veydan:safety:1:" + d.hex(), "mark": hashlib.sha256(d).hexdigest()}


def main():
    golden = json.load(open(PATH, encoding="utf-8"))
    people = golden["people"]
    for pair in golden["pairs"]:
        got = code(people[pair["a"]], people[pair["b"]])
        if "--write" in sys.argv:
            pair.update(got)
            continue
        for k, v in got.items():
            if pair.get(k) != v:
                print(f"{pair['a']}+{pair['b']}: {k} differs")
                sys.exit(1)
    if "--write" in sys.argv:
        with open(PATH, "w", encoding="utf-8") as f:
            json.dump(golden, f, ensure_ascii=False, indent=2)
            f.write("\n")
    print("ok")


main()

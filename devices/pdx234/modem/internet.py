# SPDX-License-Identifier: MIT
"""Extract a single supported MVNO profile locally from stock XML."""
import json
import sys
import xml.etree.ElementTree as ET


def profile(db):
    matches = set()
    for a in db.iter("apn"):
        if (a.get("mcc") == "440" and a.get("mnc") in ("51", "54")
                and a.get("mvno_type") == "gid" and a.get("mvno_match_data") == "20"
                and a.get("apn") == "uqmobile.jp" and a.get("authtype") == "2"
                and "default" in a.get("type", "").split(",")
                and a.get("protocol") == "IPV4V6"):
            matches.add((a.get("mnc"), a.get("user"), a.get("password")))
    if len(matches) != 2 or {n for n, _, _ in matches} != {"51", "54"}:
        raise ValueError("missing or ambiguous stock profile")
    auth = {(u, p) for _, u, p in matches}
    if len(auth) != 1:
        raise ValueError("inconsistent stock profiles")
    user, password = auth.pop()
    if not user or not password:
        raise ValueError("empty stock profile")
    return ('mcc = 440\nmnc = [51,54]\ngroup = 32\napn = "uqmobile.jp"\n'
            f'user = {json.dumps(user)}\npassword = {json.dumps(password)}\n')


if __name__ == "__main__":
    sys.stdout.write(profile(ET.parse(sys.stdin.buffer)))

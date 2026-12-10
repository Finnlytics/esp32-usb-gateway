"""Decode Minew advertisements from the ESP32 scanner's JSON lines.

Usage: python3 tools/decode_minew.py capture.log  (lines from tools/blescan or the gateway's adv lines)
Layouts come from reelyActive advlib (MIT) and our own tests; see docs/minew.md.
"""
import json, sys
from collections import defaultdict

def ad_structures(raw):
    b, i = bytes.fromhex(raw), 0
    while i < len(b):
        n = b[i]
        if n == 0 or i + 1 + n > len(b): break
        yield b[i + 1], b[i + 2:i + 1 + n]
        i += 1 + n

def s88(b, o):  # signed 8.8, high byte first
    return int.from_bytes(b[o:o + 2], 'big', signed=True) / 256

def mac_le(b, o):
    return ':'.join(f'{x:02x}' for x in reversed(b[o:o + 6]))

def decode_0639(d):
    """d = manufacturer data after the 0x0639 company id."""
    if len(d) < 2 or d[0] != 0xCA:
        return {'frame': f'0639 {d[:1].hex()} (not V3)'}
    t = d[1]
    if t == 0x00 and len(d) >= 11:
        fw = int.from_bytes(d[9:11], 'big')
        return {'frame': 'V3 info', 'mac': mac_le(d, 2), 'batt_pct': d[8],
                'fw': f'{(fw >> 13) & 3}.{(fw >> 7) & 0x3f}.{fw & 0x7f}'}
    if t == 0x02:
        return {'frame': 'V3 name', 'name': d[2:-4].decode('ascii', 'replace')}
    if t == 0x03:
        out, i, body = {'frame': 'V3 combination'}, 2, d[:-4]
        while i < len(body):
            k = body[i]
            if k == 0x20: out['temp_c'] = round(s88(body, i + 1), 2); i += 3
            elif k == 0x03:
                acc = [s88(body, i + 1 + 2 * j) for j in range(3)]
                out['acc_g'] = None if all(a == -128 for a in acc) else [round(a, 3) for a in acc]; i += 7
            elif k == 0x21: out['batt_pct'] = body[i + 1]; i += 2
            else: out[f'unknown_block_{k:02x}'] = body[i:].hex(); break
        return out
    if t == 0x1B and len(d) >= 18:
        sub, enc = d[2] & 0x7F, bool(d[2] & 0x80)
        out = {'frame': f'V3 asset tag 1b/{sub:02x}', 'encrypted': enc}
        if not enc and sub == 1:
            out.update(product=int.from_bytes(d[3:5], 'big'), mac=mac_le(d, 6),
                       batt_mv=int.from_bytes(d[12:14], 'big'), temp_c=round(s88(d, 14), 2),
                       tx_1m_dbm=int.from_bytes(d[17:18], 'big', signed=True))
        return out
    return {'frame': f'V3 type {t:02x}', 'hex': d.hex()}

def decode_ffe1(d):
    """d = service data after the 0xFFE1 uuid (BeaconPlus)."""
    if len(d) < 3 or d[0] != 0xA1: return {'frame': f'ffe1 {d.hex()}'}
    v = d[1]
    if v == 0x08: return {'frame': 'BeaconPlus info', 'batt_pct': d[2], 'mac': mac_le(d, 3),
                          'name': d[9:].decode('ascii', 'replace')}
    if v == 0x01: return {'frame': 'BeaconPlus T/H', 'batt_pct': d[2], 'temp_c': s88(d, 3), 'rh': s88(d, 5)}
    if v == 0x03: return {'frame': 'BeaconPlus acc', 'batt_pct': d[2], 'acc_g': [s88(d, 3 + 2 * j) for j in range(3)]}
    if v == 0x13: return {'frame': 'BeaconPlus temp', 'batt_pct': d[2], 'temp_c': s88(d, 3)}
    return {'frame': f'BeaconPlus a1 {v:02x}', 'hex': d.hex()}

def decode(raw):
    for t, v in ad_structures(raw):
        if t == 0xFF and v[:2] == b'\x39\x06': return decode_0639(v[2:])
        if t == 0x16 and v[:2] == b'\xe1\xff': return decode_ffe1(v[2:])
        if t == 0xFF and v[:4] == b'\x4c\x00\x02\x15':
            return {'frame': 'iBeacon', 'uuid': v[4:20].hex(), 'major': int.from_bytes(v[20:22], 'big'),
                    'minor': int.from_bytes(v[22:24], 'big'), 'tx_1m_dbm': int.from_bytes(v[24:25], 'big', signed=True)}
    return None

if __name__ == '__main__':
    seen = defaultdict(lambda: defaultdict(list))
    for line in open(sys.argv[1]):
        j = json.loads(line[line.index('{'):])
        if 'raw' not in j: continue
        r = decode(j['raw'])
        if r is None or (r['frame'] == 'iBeacon' and not r['uuid'].startswith('e2c56db5')
                         and not j['mac'].startswith(('c3:00:00', 'ac:23:3f'))):
            continue
        seen[j['mac']][r['frame']].append((line[:8], j['rssi'], r))
    for mac, frames in seen.items():
        print(mac)
        for f, xs in frames.items():
            rssi = [x[1] for x in xs]
            print(f'  {f}: {len(xs)} packets, rssi {min(rssi)}..{max(rssi)}, first {xs[0][0]} last {xs[-1][0]}')
            print(f'    latest: {xs[-1][2]}')

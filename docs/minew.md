# Decoding Minew tags

The gateway posts raw bytes. These are the Minew layouts we've checked against real tags, plus the
ones documented in reelyActive's open source decoders
([advlib-ble-manufacturers](https://github.com/reelyactive/advlib-ble-manufacturers) and
[advlib-ble-services](https://github.com/reelyactive/advlib-ble-services), MIT).
`tools/decode_minew.py` implements them.

Offsets count from the first byte after the company ID or service UUID. "8.8" is a signed 16-bit
value, high byte first, divided by 256. MAC addresses inside payloads are byte-reversed.

## Two families

- **V3 tags** (MST03, MTB02, MBT02, MTB08 and other newer tags) use manufacturer data under
  Minew's company ID `0x0639` (`ff 39 06` on air). Every frame starts `ca`, then the frame type.
- **BeaconPlus tags** (E8, E9, S1, P1 Plus and other older tags) use service data on UUID `0xFFE1`
  with frame type `a1`, alongside iBeacon and Eddystone frames in configurable slots.

## V3 frames

Most V3 frames end in 4 bytes that change on every packet: a salt and a signature on the MST03,
a counter on the MTB02. The data before them is in clear.

| Type | Seen on | Layout | Example |
|---|---|---|---|
| `00` info | MST03 | 2–7 MAC; 8 battery %; 9–10 firmware (bits 14–13 major, 12–7 minor, 6–0 patch) | `ca00 1e8468 0000c3 64 6106 …`: `c3:00:00:68:84:1e`, 100 %, 3.2.6 |
| `02` name | MST03 | ASCII name, then the 4 trailing bytes | `ca02 4d53543033 …`: "MST03" |
| `03` combination | MST03, MBT02 | blocks from byte 2: `20` temperature 8.8; `03` accelerometer, three 8.8 values in g (`8000` each when there's no accelerometer); `21` battery %; `1f` door; `22` tamper | `ca03 20 155b 03 8000 8000 8000 …`: 21.36 °C |
| `05` temperature and humidity | MTB08 | 5 temperature 8.8; 7 humidity 8.8; 9–16 name | |
| `1b` asset tag | MTB02, MTB06, MTB11 | byte 2: bit 7 set means encrypted, bits 6–0 sub-version. Sub `01`: 3–4 product ID (`0007` is MTB02); 6–11 MAC; 12–13 battery mV; 14–15 temperature 8.8; 17 TX power at 1 m | `ca1b 01 0007 00 3a8268 0000c3 056c 0ba6 00 c5 …` |

Notes from testing:

- The MTB02's temperature is the chip's own die temperature. Our decode matches Minew's app, but it
  reads several degrees low and doesn't follow the air. Don't present it as ambient temperature.
- The MST03 sends its identity (`00`, `02`) and its reading (`03`) in separate frames from the same
  address. Join them by address.
- Encrypted `1b` frames need a key from Minew. The scheme isn't published. MTB02s arrive
  unencrypted.
- The printed label can be wrong. One of our MTB02s says `…82:3b` and advertises as `…82:3a`.
  Register tags by scanning them, not by typing in the label.

## BeaconPlus frames

Not yet checked on hardware.

| Frame | Layout after `a1 xx` |
|---|---|
| `a1 08` info | 2 battery %; 3–8 MAC; 9 onwards name |
| `a1 01` temperature and humidity | 2 battery %; 3 temperature 8.8; 5 humidity 8.8 |
| `a1 03` accelerometer | 2 battery %; 3, 5, 7 X, Y, Z in g, 8.8 |
| `a1 13` temperature | 2 battery %; 3 temperature 8.8 |

Others (light, PIR, TVOC, pressure, vibration, tamper, leak) are in advlib's `lib/minew.js`.

## iBeacon defaults

Minew tags that send iBeacon ship with UUID `E2C56DB5-DFFB-48D2-B060-D0F5A71096E0`, major 0 and
minor 0. That's the same on every tag, so it doesn't identify one. On Android you can still tell
them apart by address. iOS hides addresses and strips iBeacon from Bluetooth scans, so there the
tags are indistinguishable unless each one is given its own major and minor, in Minew's BeaconSET
app or by Minew at the factory.

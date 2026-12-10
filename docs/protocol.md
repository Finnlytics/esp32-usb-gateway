# Protocol

## USB serial

921600 baud, 8N1. Both directions are JSON, one object per line, ending in `\n`. The ESP32's ROM
prints boot messages at reset that aren't JSON: skip any line that doesn't start with `{`.

### Commands to the dongle

| Command | Fields | What it does |
|---|---|---|
| `hello` | | Replies with `hello` |
| `get_config` | | Replies with `config` |
| `status` | | Replies with `status` (also sent every 5 s) |
| `scan_wifi` | | Scans for Wi-Fi networks (a few seconds), replies with `wifi_scan` |
| `add_wifi` | `ssid`, `password` | Saves a network, or replaces the password of a saved one. Up to 8 |
| `remove_wifi` | `ssid` | Forgets a network |
| `set_uplink` | `url`, `api_key`, `interval_s`, `enabled`, all optional | Changes only the fields given. An empty `api_key` clears it |
| `set_filter` | `min_rssi`, `company_ids`, `service_uuids`, `mac_prefixes` | Replaces the whole filter. IDs and UUIDs are hex strings (`"0639"`) or numbers. Up to 16 of each |
| `set_serial` | `stream` | Switches the `adv` lines on or off |
| `upload_now` | | Posts at the next loop instead of waiting for the interval |
| `reboot` | | Restarts the dongle |
| `factory_reset` | | Forgets every setting and restarts |

Commands that change something reply with `ack` (`{"type":"ack","cmd":"add_wifi","ok":true}`, or
`ok: false` with an `error`), then a fresh `config`.

```
{"cmd":"add_wifi","ssid":"Workshop","password":"…"}
{"cmd":"set_uplink","url":"https://example.com/ble","api_key":"…","interval_s":10}
{"cmd":"set_filter","min_rssi":-90,"company_ids":["0639"],"mac_prefixes":["c3:00:00"]}
```

### Messages from the dongle

`hello`, at boot and on request:

```json
{"type":"hello","fw":"0.1.0","id":"b4a64a2340b0","chip":"ESP32-PICO-D4"}
```

`config`. Passwords and the API key are never sent, only whether one is saved:

```json
{"type":"config","wifi":[{"ssid":"Workshop","has_password":true}],
 "uplink":{"url":"https://example.com/ble","has_api_key":true,"interval_s":10,"enabled":true},
 "filter":{"min_rssi":-90,"company_ids":["0639"],"service_uuids":[],"mac_prefixes":["c3:00:00"]},
 "serial_stream":true}
```

`status`, every 5 seconds:

```json
{"type":"status","uptime_ms":1050348,"heap_free":56632,"heap_min":31104,"time_synced":true,
 "wifi":{"state":"connected","ssid":"Workshop","rssi":-48,"ip":"192.168.1.40"},
 "uplink":{"configured":true,"enabled":true,"batches_sent":22,"sightings_sent":121,"failures":0,
           "last_http_code":200,"last_ok_ago_ms":278},
 "pending":0,"dropped_queue":0,"dropped_full":0}
```

`wifi.state` is `not_configured`, `connecting` or `connected`. `last_http_code` is negative for a
connection error, with `last_error` saying what happened. `dropped_queue` counts adverts lost
because the dongle couldn't keep up; `dropped_full` counts sightings lost because too many were
waiting to be posted.

`adv`, for every advert that passes the filter, while `serial_stream` is on:

```json
{"type":"adv","mac":"c3:00:00:68:84:1e","addr_type":"random","rssi":-61,
 "raw":"02010613ff3906ca0320155b0380008000800011921dff","ms":80950}
```

`wifi_scan`:

```json
{"type":"wifi_scan","networks":[{"ssid":"Workshop","rssi":-48,"channel":6,"secure":true,"enterprise":false}]}
```

`log`, for occasional diagnostics:

```json
{"type":"log","msg":"upload 200, heap 140532, largest block 20468, after restart 57276"}
```

## Upload

`POST` to the configured URL with `Content-Type: application/json`, `Authorization: Bearer <key>`
when a key is set, and `User-Agent: finnlytics-esp32-usb-gateway/<version>`.

| Field | Meaning |
|---|---|
| `gateway.id` | The ESP32's factory MAC address, as 12 hex digits |
| `gateway.fw` | Firmware version |
| `gateway.uptime_ms` | Milliseconds since the dongle started |
| `gateway.wifi_rssi` | Wi-Fi signal strength, dBm |
| `gateway.dropped` | Adverts and sightings dropped since start |
| `gateway.time` | UTC time of the post, once NTP has set the clock |
| `gateway.via` | `usb` when the desktop app forwarded it, missing when the dongle posted it |
| `sightings[].mac` | Advertising address, lower case |
| `sightings[].addr_type` | `public` or `random` |
| `sightings[].rssi` | Latest RSSI, dBm |
| `sightings[].rssi_max` | Strongest RSSI since the last post |
| `sightings[].count` | Adverts heard since the last post |
| `sightings[].first_ms`, `last_ms` | When first and last heard, in the dongle's uptime |
| `sightings[].first_seen`, `last_seen` | The same in UTC, once the clock is set |
| `sightings[].raw` | The latest advert bytes as hex: AD structures as sent, scan response appended |

Sightings are grouped by address, advert length and the first 10 bytes, which separates the frame
types of tags that take turns between frames. A 2xx reply clears the posted sightings. Anything
else leaves them to be sent next time.

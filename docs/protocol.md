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
| `upload_now` | | Posts at the next loop instead of waiting for the interval or a retry |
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
{"type":"hello","fw":"0.2.0","id":"b4a64a2340b0","chip":"ESP32-PICO-D4"}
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
 "uplink":{"configured":true,"enabled":true,"state":"ok","batches_sent":22,"sightings_sent":121,
           "failures":0,"fail_streak":0,"rejected":0,"last_http_code":200,"last_ok_ago_ms":278,
           "next_post_ms":9722},
 "pending":0,"dropped_queue":0,"dropped_full":0,"events_pending":0,"boot_count":14,
 "reset_reason":"power_on"}
```

`wifi.state` is `not_configured`, `connecting` or `connected`. `uplink.state` is `ok`, `retrying`
(backing off after a failed post) or `refused` (the server turned the URL or key down, see
[Retries](#retries)). `last_http_code` is negative for a connection error, with `last_error` saying
what happened. `next_post_ms` is how long until the next post, and `retry_after_s` is there while
the server is asking the dongle to wait. `rejected` counts sightings the server wouldn't take.
`dropped_queue` counts adverts lost because the dongle couldn't keep up; `dropped_full` counts
sightings dropped because too many were waiting to be posted (the oldest go first).

`adv`, for every advert that passes the filter, while `serial_stream` is on:

```json
{"type":"adv","mac":"c3:00:00:68:84:1e","addr_type":"random","rssi":-61,
 "raw":"02010613ff3906ca0320155b0380008000800011921dff","ms":80950}
```

`wifi_scan`:

```json
{"type":"wifi_scan","networks":[{"ssid":"Workshop","rssi":-48,"channel":6,"secure":true,"enterprise":false}]}
```

`event`, as each [audit event](#audit-events) happens:

```json
{"type":"event","event":{"boot":14,"seq":3,"type":"uplink_down","ms":61022,
 "at":"2026-12-11T14:40:00.123Z","data":{"code":-1,"error":"connection refused"}}}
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
| `gateway.boot` | How many times the dongle has started. Counts from 1, reset by `factory_reset` |
| `gateway.uptime_ms` | Milliseconds since the dongle started |
| `gateway.wifi_rssi` | Wi-Fi signal strength, dBm |
| `gateway.dropped` | Adverts and sightings dropped since start |
| `gateway.rejected` | Sightings the server rejected since start |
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

| `events` | [Audit events](#audit-events) since the last post, oldest first. Missing when there are none |
| `events_lost` | Events dropped because more than 32 were waiting (200 in the app) |

Sightings are grouped by address, advert length and the first 10 bytes, which separates the frame
types of tags that take turns between frames. The oldest go first, up to 100 in a post. A post can
hold only events, so the server hears about a reboot even when no tags are in range.

## Retries

The reply decides what happens next:

| Reply | What the dongle does |
|---|---|
| 2xx | Clears the posted sightings and events. If sightings older than one interval are still waiting, it posts again straight away to catch up; otherwise it waits the interval |
| No reply, 408, 429, 5xx | Keeps everything and retries with exponential backoff: the interval (at least 10 s), then doubling up to 5 minutes, with 20% jitter so many gateways don't retry in step |
| 400, 413, 422 | The server won't take this batch. The dongle halves the batch until it finds the sighting the server rejects, drops it and records a `rejected` event. If three single sightings in a row are rejected, it decides the server is rejecting everything, keeps them and treats it as the row below |
| Anything else (401, 403, 404, 3xx) | The URL or the key is wrong. Keeps everything and tries again every 5 minutes. Changing the uplink settings tries again at once |

**`Retry-After` lets the server set the pace.** On any reply, a `Retry-After` header in seconds holds
the next post off at least that long, up to an hour. A server under load can answer `503` or `429`
with `Retry-After: 120`, or slow a busy gateway down by adding the header to a `200`. HTTP dates
aren't supported, only seconds.

If the dongle is on Wi-Fi but every post has failed to connect for 30 minutes, or it hasn't joined
Wi-Fi for 30 minutes, it restarts. That clears a stuck radio or TLS stack. It loses the sightings
in memory, and the `boot` event after it says why it restarted.

The desktop app follows the same rules when it forwards, apart from restarting.

## Audit events

The dongle records what it does, so you can work out afterwards why data is missing. Each event is
printed over USB at once and posted with the next batch.

```json
{"boot":14,"seq":3,"type":"uplink_down","ms":61022,"at":"2026-12-11T14:40:00.123Z",
 "data":{"code":-1,"error":"connection refused"}}
```

| Field | Meaning |
|---|---|
| `boot`, `seq` | Boot count and a sequence number from 0 each boot. Together with `gateway.id` they identify an event, so a server can discard duplicates |
| `type` | What happened, from the table below |
| `ms` | When, in the dongle's uptime |
| `at` | The same in UTC, once the clock is set. Events from before then get it in a later post |
| `data` | Details, depending on `type` |

| `type` | When | `data` |
|---|---|---|
| `boot` | The dongle started | `fw`, `reset_reason` (`power_on`, `software`, `panic`, `task_watchdog`, `brownout`, …) and, after a restart the firmware chose, `reboot_reason` (`command`, `factory_reset`, `wifi_stuck`, `uplink_stuck`) |
| `wifi_up` | Joined a network | `ssid`, `rssi`, `down_ms` |
| `wifi_down` | Lost the network | |
| `wifi_none_in_range` | None of the saved networks can be seen. Once until one can | |
| `uplink_down` | A post failed after a working one | `code`, `error` |
| `uplink_up` | A post worked again | `failures`, `down_ms` |
| `uplink_refused` | The server turned the URL or key down | `code` |
| `server_retry_after` | The server's `Retry-After` changed. `0` means it stopped asking | `seconds`, `code` |
| `rejected` | The server rejected a sighting, which was dropped | `code`, `mac`, `raw` |
| `buffer_full` | Sightings started being dropped because 400 were waiting | |
| `buffer_recovered` | A post worked again after that | `dropped` |
| `config_changed` | A setting was changed over USB | `cmd`, `detail` (the SSID or URL, never a password or key) |

Up to 32 events wait in memory; past that the oldest go and `events_lost` counts them. Events from
the desktop app's forwarder have `"source":"app"` and `at` instead of `boot`, `seq` and `ms`. When
the app forwards, it posts the dongle's events as they came, so if the dongle is also posting over
Wi-Fi the server gets them twice: discard the duplicates by `boot` and `seq`.

# ESP32 USB Gateway

Turns a cheap ESP32 USB dongle into a Bluetooth Low Energy gateway. It scans all the time, groups
what it hears by tag, and posts it as JSON to your own HTTP(S) endpoint over Wi-Fi. A small desktop
app installs the firmware, sets up Wi-Fi networks and the endpoint, and shows what the dongle can
hear.

It forwards raw advertising bytes and leaves decoding to your server, so it works with any BLE tag,
beacon or sensor.

Part of Finnlytics' open source tools. MIT licence.

![The dongle's status: on Wi-Fi and posting](docs/screenshots/device.png)

| | |
|---|---|
| ![Live: the tags the dongle can hear, with raw bytes](docs/screenshots/live.png) | ![Wi-Fi: the networks saved on the dongle](docs/screenshots/wifi.png) |
| ![Uplink: where the dongle posts, or forwarding through the computer](docs/screenshots/uplink.png) | ![Filters: which adverts to keep](docs/screenshots/filters.png) |

The app has a Help screen too, covering setup, the status figures and what to try when something
doesn't work.

## Hardware

Any ESP32 with 4 MB of flash works. The cheapest option is a USB dongle from AliExpress, usually
under $5. Search for something like:

> ESP32 Development Board WIFI BT Module for USB Dongle Hardware Key 4MB Flash CH343P MINI USB Flash Disk Tools

Those have an ESP32-PICO-D4 and a CH343P USB serial chip, and they plug straight into a laptop or a
USB phone charger. For a lot of jobs they're perfectly good gateways: which tags are in a room, a
temperature tag in a cold store, a fixed point on a route. One plugged into a charger on a shelf is
a gateway.

ESP32-C3 and ESP32-S3 dongles cost about the same and have more memory free while scanning (see
Limits). The firmware builds for them, but so far it's only been tested on the classic ESP32.

## Using it

1. Build the app (see Building) and run it.
2. Plug in the dongle, pick its port and press **Install firmware**. The app flashes it for you, so
   you don't need Arduino or ESP-IDF.
3. **Wi-Fi**: scan for networks, pick one or more and enter their passwords. The dongle joins the
   strongest one it can see and moves to another if it drops.
4. **Uplink**: enter your endpoint URL and API key, and how often to post.
5. **Filters**: keep only the tags you care about, by signal strength, manufacturer ID, service
   UUID or address prefix. In a busy office an unfiltered dongle hears hundreds of phones and
   laptops.
6. **Live**: everything heard in the last minute, with signal strength and raw bytes.

Once it's set up, unplug it and plug it into any USB charger. Settings are kept on the dongle.

If the dongle can't use the Wi-Fi where it is (a hotel, a guest network with a sign-in page,
WPA2-Enterprise), leave it plugged into a laptop and switch on **Forward through this computer**.
The app then posts what the dongle hears over USB, in the same format.

## What gets posted

Every interval (10 seconds by default), one `POST` with `Content-Type: application/json` and
`Authorization: Bearer <api key>`:

```json
{
  "gateway": {
    "id": "b4a64a2340b0", "fw": "0.1.0", "uptime_ms": 81234,
    "wifi_rssi": -48, "dropped": 0, "time": "2026-12-10T13:20:00.000Z"
  },
  "sightings": [
    {
      "mac": "c3:00:00:68:84:1e", "addr_type": "random",
      "rssi": -61, "rssi_max": -58, "count": 4,
      "first_ms": 72110, "last_ms": 80950,
      "first_seen": "2026-12-10T13:19:51.000Z", "last_seen": "2026-12-10T13:19:59.840Z",
      "raw": "02010613ff3906ca0320155b0380008000800011921dff"
    }
  ]
}
```

- There's one sighting per address and frame type since the last post. Many tags take turns
  between frames (one for identity, one for a reading), so a tag can have several sightings, each
  with its latest bytes.
- `raw` is the advertisement (and scan response, if any) as hex, the same bytes a phone or any other
  gateway sees.
- `first_seen`, `last_seen` and `time` are only there once the dongle has set its clock over NTP.
  `first_ms` and `last_ms` are always there, in the dongle's uptime.
- Any 2xx reply counts as received. Anything else, and the sightings are kept and sent next time.
- Up to 100 sightings go in one post.

[docs/protocol.md](docs/protocol.md) has the full format and the USB serial commands, if you want
to drive the dongle without the app.

## Tags

It works with anything that advertises over BLE. It's been tested with Minew tags: the MST03
temperature logger, the MTB02 paper label and the i6 disposable tag. Minew make brilliant low-cost
tags, and you can buy small quantities from the [Minew store](https://www.minewstore.com) to try
them out. They make gateways too.

[docs/minew.md](docs/minew.md) explains how to decode Minew's frames on your server, and
`tools/decode_minew.py` decodes a capture.

## Limits

- **2.4 GHz Wi-Fi only.** The ESP32 can't join 5 GHz networks, networks with a sign-in page, or
  WPA2-Enterprise.
- **Short gaps in scanning.** On the classic ESP32 the Bluetooth stack leaves too little memory for
  an HTTPS handshake. So the firmware stops scanning for each HTTPS post (about a second), then
  starts again. A tag advertising every second or two might be missed once per post. ESP32-C3 and S3
  chips don't need the gap.
- **Memory, not storage.** If posts fail, the dongle keeps up to 400 sightings in memory and
  retries with backoff. Past 400 it drops the oldest. A power cut or a restart loses whatever hasn't
  been sent, but the dongle records what happened as audit events and posts them once it can.
  [docs/protocol.md](docs/protocol.md#retries) has the retry rules.
- **Serial throughput.** Over USB the dongle prints every advert it keeps, at 921600 baud. About 250
  adverts a second gets through without drops.

## Security

Read this before using it for anything that matters.

What it does:

- Posts over HTTPS, checking the server's certificate against the public CA bundle built into the
  firmware.
- Sends the API key as a Bearer token.
- Never sends Wi-Fi passwords or the API key back over USB. The app only sees that one is saved.

What it doesn't do:

- **It doesn't protect against replay or spoofing.** BLE advertisements aren't authenticated.
  Anyone nearby can copy a tag's advertisements, replay them later or somewhere else, or invent a
  tag. The gateway forwards what it hears, so if your application must know that a tag really was
  there, this isn't enough. Some tags sign their frames. Check that on your server, because the
  gateway doesn't.
- **It doesn't encrypt its flash.** Anyone holding the dongle can read the Wi-Fi passwords and the
  API key from it. Give each gateway its own key, let that key do nothing but post sightings, and
  make sure you can revoke it.
- **It doesn't authenticate the USB port.** Anyone who plugs it into a computer can change its
  settings.
- **Plain `http://` URLs are allowed** for testing. They send the key and the data unencrypted.

If you need signed tag data, protection against replay and managed gateways, System Loco's devices
are a better choice.

## Building

The firmware and the app are separate. Build the firmware first, because the app bundles it.

### Firmware

Needs [arduino-cli](https://arduino.github.io/arduino-cli/), the Arduino-ESP32 core 4.x and
ArduinoJson 7:

```bash
arduino-cli core install esp32:esp32
arduino-cli lib install ArduinoJson
./firmware/build.sh
```

That leaves a merged image (bootloader, partition table and app) at
`firmware/dist/esp32-usb-gateway.bin`. `./firmware/build.sh --upload <port>` also flashes it. It
uses the Huge APP partition scheme (3 MB app, no OTA).

### App

Needs Rust (stable) and, on Linux, the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/).

```bash
cd app/src-tauri
cargo run              # run from source
cargo install tauri-cli --version "^2"
cargo tauri build      # installers for this platform
```

The app is Tauri 2: Rust for the serial link, flashing (with
[espflash](https://github.com/esp-rs/espflash)) and forwarding, plain HTML and CSS for the
screens.

## Layout

```
firmware/esp32-usb-gateway/   the firmware (one Arduino sketch)
firmware/build.sh             builds it and copies the image to firmware/dist
app/src-tauri/                the desktop app's Rust side
app/ui/                       the desktop app's screens
docs/protocol.md              USB serial commands and the upload format
docs/minew.md                 decoding Minew tags
tools/                        a raw advert scanner sketch and a Minew decoder
```

## Licence

MIT. See [LICENSE](LICENSE).

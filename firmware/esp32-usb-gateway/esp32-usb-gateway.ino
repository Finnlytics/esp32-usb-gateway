// Finnlytics ESP32 USB gateway firmware.
//
// Scans for BLE advertisements all the time, groups them by address and frame,
// and posts them as JSON to an HTTP(S) endpoint over Wi-Fi. Everything it hears
// is also printed over USB serial as JSON lines, and it takes its settings as
// JSON commands over the same port. See docs/protocol.md.
//
// Built with Arduino-ESP32 4.x and ArduinoJson 7. MIT licence.

#include <Arduino.h>
#include <ArduinoJson.h>
#include <BLE.h>
#include <HTTPClient.h>
#include <Preferences.h>
#include <WiFi.h>
#include <WiFiMulti.h>
#include <esp_bt.h>
#include <map>
#include <time.h>

#define FW_VERSION "0.1.0"

static const size_t MAX_RAW = 64;          // legacy adverts are 31 bytes, plus scan response
static const size_t QUEUE_LEN = 128;       // adverts buffered between the radio task and loop()
static const size_t MAX_PENDING = 400;     // sightings held while the uplink is down
static const size_t MAX_BATCH = 100;       // sightings per POST
static const size_t MAX_NETWORKS = 8;
static const size_t MAX_FILTER = 16;
static const uint32_t STATUS_EVERY_MS = 5000;
static const uint32_t WIFI_RETRY_MS = 15000;

// ---------------------------------------------------------------------------
// Settings, kept in NVS as one JSON document.

struct SavedNetwork {
  String ssid;
  String password;
};

struct Filter {
  int minRssi = -127;
  uint16_t companyIds[MAX_FILTER];
  size_t companyCount = 0;
  uint16_t serviceUuids[MAX_FILTER];
  size_t serviceCount = 0;
  char macPrefixes[MAX_FILTER][18];
  size_t prefixCount = 0;
};

struct Settings {
  SavedNetwork networks[MAX_NETWORKS];
  size_t networkCount = 0;
  String url;
  String apiKey;
  uint32_t intervalS = 10;
  bool uplinkEnabled = true;
  bool serialStream = true;
};

static Settings settings;
static Filter filter;  // read by the radio task, guarded by filterLock
static portMUX_TYPE filterLock = portMUX_INITIALIZER_UNLOCKED;
static Preferences prefs;

// ---------------------------------------------------------------------------
// State

struct Adv {
  char mac[18];
  uint8_t addrType;
  int8_t rssi;
  uint8_t len;
  bool truncated;
  uint8_t data[MAX_RAW];
  uint32_t ms;
};

struct Sighting {
  String mac;
  uint8_t addrType;
  int8_t rssiLast;
  int8_t rssiMax;
  uint32_t count;
  uint32_t firstMs;
  uint32_t lastMs;
  String raw;
};

static QueueHandle_t advQueue;
static volatile uint32_t droppedQueue = 0;
static uint32_t droppedFull = 0;
static std::map<String, Sighting> pending;

static BLEScan scan;
static WiFiMulti wifiMulti;
static String gatewayId;

static uint32_t lastUploadMs = 0, lastStatusMs = 0, lastWifiTryMs = 0;
static uint32_t batchesSent = 0, sightingsSent = 0, uploadFailures = 0;
static int lastHttpCode = 0;
static String lastError;
static uint32_t lastOkMs = 0;
static bool ntpStarted = false;

// ---------------------------------------------------------------------------
// Helpers

static String hex(const uint8_t *p, size_t n) {
  static const char *digits = "0123456789abcdef";
  String s;
  s.reserve(n * 2);
  for (size_t i = 0; i < n; i++) {
    s += digits[p[i] >> 4];
    s += digits[p[i] & 0x0f];
  }
  return s;
}

static bool timeSynced() { return time(nullptr) > 1700000000; }

// Unix time in ms for a millis() timestamp, or 0 when the clock isn't set.
static uint64_t unixMs(uint32_t atMs) {
  if (!timeSynced()) return 0;
  struct timeval tv;
  gettimeofday(&tv, nullptr);
  uint64_t now = (uint64_t)tv.tv_sec * 1000 + tv.tv_usec / 1000;
  return now - (uint32_t)(millis() - atMs);
}

static String iso(uint64_t ms) {
  time_t s = ms / 1000;
  struct tm t;
  gmtime_r(&s, &t);
  char buf[32];
  snprintf(buf, sizeof buf, "%04d-%02d-%02dT%02d:%02d:%02d.%03uZ", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday,
           t.tm_hour, t.tm_min, t.tm_sec, (unsigned)(ms % 1000));
  return String(buf);
}

static uint16_t parseId(JsonVariant v) {
  if (v.is<int>()) return (uint16_t)v.as<int>();
  const char *s = v.as<const char *>();
  return s ? (uint16_t)strtoul(s, nullptr, 16) : 0;
}

// ---------------------------------------------------------------------------
// Filter, run in the radio task for every advert

static bool passesFilter(const char *mac, int rssi, const uint8_t *p, size_t n) {
  bool ok = false;
  portENTER_CRITICAL(&filterLock);
  if (rssi >= filter.minRssi) {
    bool anyList = filter.companyCount || filter.serviceCount || filter.prefixCount;
    if (!anyList) {
      ok = true;
    } else {
      for (size_t i = 0; i < filter.prefixCount && !ok; i++)
        if (strncmp(mac, filter.macPrefixes[i], strlen(filter.macPrefixes[i])) == 0) ok = true;
      size_t i = 0;
      while (!ok && i + 1 < n) {
        uint8_t len = p[i];
        if (len == 0 || i + 1 + len > n) break;
        uint8_t type = p[i + 1];
        const uint8_t *d = p + i + 2;
        size_t dl = len - 1;
        if (type == 0xFF && dl >= 2) {
          uint16_t id = d[0] | (d[1] << 8);
          for (size_t k = 0; k < filter.companyCount; k++)
            if (filter.companyIds[k] == id) ok = true;
        } else if (type == 0x16 && dl >= 2) {
          uint16_t u = d[0] | (d[1] << 8);
          for (size_t k = 0; k < filter.serviceCount; k++)
            if (filter.serviceUuids[k] == u) ok = true;
        } else if ((type == 0x02 || type == 0x03) && dl >= 2) {
          for (size_t j = 0; j + 1 < dl; j += 2) {
            uint16_t u = d[j] | (d[j + 1] << 8);
            for (size_t k = 0; k < filter.serviceCount; k++)
              if (filter.serviceUuids[k] == u) ok = true;
          }
        }
        i += 1 + len;
      }
    }
  }
  portEXIT_CRITICAL(&filterLock);
  return ok;
}

static void onAdvert(const BLEAdvertisedDevice &d) {
  Adv a;
  String mac = d.getAddress().toString();
  strncpy(a.mac, mac.c_str(), sizeof a.mac);
  a.mac[17] = 0;
  const uint8_t *p = d.getPayload();
  size_t n = d.getPayloadLength();
  a.rssi = d.getRSSI();
  if (!passesFilter(a.mac, a.rssi, p, n)) return;
  a.addrType = (uint8_t)d.getAddressType();
  a.truncated = n > MAX_RAW;
  a.len = a.truncated ? MAX_RAW : n;
  memcpy(a.data, p, a.len);
  a.ms = millis();
  if (xQueueSend(advQueue, &a, 0) != pdTRUE) droppedQueue++;
}

// ---------------------------------------------------------------------------
// Settings load and save

static void applyFilter(JsonVariant f) {
  Filter nf;
  nf.minRssi = f["min_rssi"] | -127;
  for (JsonVariant v : f["company_ids"].as<JsonArray>())
    if (nf.companyCount < MAX_FILTER) nf.companyIds[nf.companyCount++] = parseId(v);
  for (JsonVariant v : f["service_uuids"].as<JsonArray>())
    if (nf.serviceCount < MAX_FILTER) nf.serviceUuids[nf.serviceCount++] = parseId(v);
  for (JsonVariant v : f["mac_prefixes"].as<JsonArray>()) {
    const char *s = v.as<const char *>();
    if (!s || nf.prefixCount >= MAX_FILTER) continue;
    char *dst = nf.macPrefixes[nf.prefixCount++];
    strncpy(dst, s, 17);
    dst[17] = 0;
    for (char *c = dst; *c; c++) *c = tolower(*c);
  }
  portENTER_CRITICAL(&filterLock);
  filter = nf;
  portEXIT_CRITICAL(&filterLock);
}

static void filterToJson(JsonObject o) {
  o["min_rssi"] = filter.minRssi;
  JsonArray c = o["company_ids"].to<JsonArray>();
  for (size_t i = 0; i < filter.companyCount; i++) {
    char b[8];
    snprintf(b, sizeof b, "%04x", filter.companyIds[i]);
    c.add(b);
  }
  JsonArray s = o["service_uuids"].to<JsonArray>();
  for (size_t i = 0; i < filter.serviceCount; i++) {
    char b[8];
    snprintf(b, sizeof b, "%04x", filter.serviceUuids[i]);
    s.add(b);
  }
  JsonArray m = o["mac_prefixes"].to<JsonArray>();
  for (size_t i = 0; i < filter.prefixCount; i++) m.add(filter.macPrefixes[i]);
}

static void saveSettings() {
  JsonDocument doc;
  JsonArray nets = doc["wifi"].to<JsonArray>();
  for (size_t i = 0; i < settings.networkCount; i++) {
    JsonObject n = nets.add<JsonObject>();
    n["ssid"] = settings.networks[i].ssid;
    n["password"] = settings.networks[i].password;
  }
  doc["url"] = settings.url;
  doc["api_key"] = settings.apiKey;
  doc["interval_s"] = settings.intervalS;
  doc["uplink_enabled"] = settings.uplinkEnabled;
  doc["serial_stream"] = settings.serialStream;
  filterToJson(doc["filter"].to<JsonObject>());
  String out;
  serializeJson(doc, out);
  prefs.putString("cfg", out);
}

static void rebuildWifi() {
  wifiMulti.APlistClean();
  for (size_t i = 0; i < settings.networkCount; i++)
    wifiMulti.addAP(settings.networks[i].ssid.c_str(),
                    settings.networks[i].password.length() ? settings.networks[i].password.c_str() : nullptr);
  WiFi.disconnect();
  lastWifiTryMs = 0;
}

static void loadSettings() {
  String s = prefs.getString("cfg", "");
  JsonDocument doc;
  if (s.length() && deserializeJson(doc, s) == DeserializationError::Ok) {
    settings.networkCount = 0;
    for (JsonObject n : doc["wifi"].as<JsonArray>()) {
      if (settings.networkCount >= MAX_NETWORKS) break;
      settings.networks[settings.networkCount].ssid = n["ssid"] | "";
      settings.networks[settings.networkCount].password = n["password"] | "";
      settings.networkCount++;
    }
    settings.url = doc["url"] | "";
    settings.apiKey = doc["api_key"] | "";
    settings.intervalS = doc["interval_s"] | 10;
    settings.uplinkEnabled = doc["uplink_enabled"] | true;
    settings.serialStream = doc["serial_stream"] | true;
    applyFilter(doc["filter"]);
  }
}

// ---------------------------------------------------------------------------
// Serial output

static void send(JsonDocument &doc) {
  serializeJson(doc, Serial);
  Serial.print('\n');
}

static void sendHello() {
  JsonDocument doc;
  doc["type"] = "hello";
  doc["fw"] = FW_VERSION;
  doc["id"] = gatewayId;
  doc["chip"] = ESP.getChipModel();
  send(doc);
}

static void sendConfig() {
  JsonDocument doc;
  doc["type"] = "config";
  JsonArray nets = doc["wifi"].to<JsonArray>();
  for (size_t i = 0; i < settings.networkCount; i++) {
    JsonObject n = nets.add<JsonObject>();
    n["ssid"] = settings.networks[i].ssid;
    n["has_password"] = settings.networks[i].password.length() > 0;
  }
  JsonObject u = doc["uplink"].to<JsonObject>();
  u["url"] = settings.url;
  u["has_api_key"] = settings.apiKey.length() > 0;
  u["interval_s"] = settings.intervalS;
  u["enabled"] = settings.uplinkEnabled;
  filterToJson(doc["filter"].to<JsonObject>());
  doc["serial_stream"] = settings.serialStream;
  send(doc);
}

static void sendStatus() {
  JsonDocument doc;
  doc["type"] = "status";
  doc["uptime_ms"] = millis();
  doc["heap_free"] = ESP.getFreeHeap();
  doc["heap_min"] = ESP.getMinFreeHeap();
  doc["time_synced"] = timeSynced();
  JsonObject w = doc["wifi"].to<JsonObject>();
  if (settings.networkCount == 0) {
    w["state"] = "not_configured";
  } else if (WiFi.status() == WL_CONNECTED) {
    w["state"] = "connected";
    w["ssid"] = WiFi.SSID();
    w["rssi"] = WiFi.RSSI();
    w["ip"] = WiFi.localIP().toString();
  } else {
    w["state"] = "connecting";
  }
  JsonObject u = doc["uplink"].to<JsonObject>();
  u["configured"] = settings.url.length() > 0;
  u["enabled"] = settings.uplinkEnabled;
  u["batches_sent"] = batchesSent;
  u["sightings_sent"] = sightingsSent;
  u["failures"] = uploadFailures;
  u["last_http_code"] = lastHttpCode;
  if (lastError.length()) u["last_error"] = lastError;
  if (lastOkMs) u["last_ok_ago_ms"] = millis() - lastOkMs;
  doc["pending"] = pending.size();
  doc["dropped_queue"] = droppedQueue;
  doc["dropped_full"] = droppedFull;
  send(doc);
}

static void logf(const char *fmt, ...) {
  char buf[200];
  va_list ap;
  va_start(ap, fmt);
  vsnprintf(buf, sizeof buf, fmt, ap);
  va_end(ap);
  JsonDocument doc;
  doc["type"] = "log";
  doc["msg"] = buf;
  send(doc);
}

static void ack(const char *cmd, bool ok, const char *error = nullptr) {
  JsonDocument doc;
  doc["type"] = "ack";
  doc["cmd"] = cmd;
  doc["ok"] = ok;
  if (error) doc["error"] = error;
  send(doc);
}

// ---------------------------------------------------------------------------
// Commands

static void scanWifi() {
  int n = WiFi.scanNetworks();
  JsonDocument doc;
  doc["type"] = "wifi_scan";
  JsonArray arr = doc["networks"].to<JsonArray>();
  for (int i = 0; i < n; i++) {
    if (WiFi.SSID(i).length() == 0) continue;
    JsonObject o = arr.add<JsonObject>();
    o["ssid"] = WiFi.SSID(i);
    o["rssi"] = WiFi.RSSI(i);
    o["channel"] = WiFi.channel(i);
    o["secure"] = WiFi.encryptionType(i) != WIFI_AUTH_OPEN;
    o["enterprise"] = WiFi.encryptionType(i) == WIFI_AUTH_WPA2_ENTERPRISE;
  }
  WiFi.scanDelete();
  send(doc);
}

static void handleCommand(const String &line) {
  JsonDocument doc;
  if (deserializeJson(doc, line) != DeserializationError::Ok) {
    ack("?", false, "invalid JSON");
    return;
  }
  const char *cmd = doc["cmd"] | "";

  if (!strcmp(cmd, "hello")) {
    sendHello();
  } else if (!strcmp(cmd, "get_config")) {
    sendConfig();
  } else if (!strcmp(cmd, "status")) {
    sendStatus();
  } else if (!strcmp(cmd, "scan_wifi")) {
    scanWifi();
  } else if (!strcmp(cmd, "add_wifi")) {
    String ssid = doc["ssid"] | "";
    if (!ssid.length()) return ack(cmd, false, "ssid is required");
    String pass = doc["password"] | "";
    size_t i = 0;
    while (i < settings.networkCount && settings.networks[i].ssid != ssid) i++;
    if (i == settings.networkCount) {
      if (settings.networkCount >= MAX_NETWORKS) return ack(cmd, false, "too many networks");
      settings.networkCount++;
    }
    settings.networks[i] = {ssid, pass};
    saveSettings();
    rebuildWifi();
    ack(cmd, true);
    sendConfig();
  } else if (!strcmp(cmd, "remove_wifi")) {
    String ssid = doc["ssid"] | "";
    size_t j = 0;
    for (size_t i = 0; i < settings.networkCount; i++)
      if (settings.networks[i].ssid != ssid) settings.networks[j++] = settings.networks[i];
    settings.networkCount = j;
    saveSettings();
    rebuildWifi();
    ack(cmd, true);
    sendConfig();
  } else if (!strcmp(cmd, "set_uplink")) {
    if (doc["url"].is<const char *>()) {
      String url = doc["url"].as<const char *>();
      if (url.length() && !url.startsWith("http://") && !url.startsWith("https://"))
        return ack(cmd, false, "url must start with http:// or https://");
      settings.url = url;
    }
    if (doc["api_key"].is<const char *>()) settings.apiKey = doc["api_key"].as<const char *>();
    if (doc["interval_s"].is<int>()) settings.intervalS = constrain(doc["interval_s"].as<int>(), 1, 3600);
    if (doc["enabled"].is<bool>()) settings.uplinkEnabled = doc["enabled"];
    saveSettings();
    ack(cmd, true);
    sendConfig();
  } else if (!strcmp(cmd, "set_filter")) {
    applyFilter(doc.as<JsonVariant>());
    saveSettings();
    ack(cmd, true);
    sendConfig();
  } else if (!strcmp(cmd, "set_serial")) {
    settings.serialStream = doc["stream"] | true;
    saveSettings();
    ack(cmd, true);
  } else if (!strcmp(cmd, "upload_now")) {
    lastUploadMs = 0;
    ack(cmd, true);
  } else if (!strcmp(cmd, "reboot")) {
    ack(cmd, true);
    delay(100);
    ESP.restart();
  } else if (!strcmp(cmd, "factory_reset")) {
    prefs.clear();
    ack(cmd, true);
    delay(100);
    ESP.restart();
  } else {
    ack(cmd, false, "unknown command");
  }
}

static void readSerial() {
  static String line;
  while (Serial.available()) {
    char c = Serial.read();
    if (c == '\n' || c == '\r') {
      if (line.length()) handleCommand(line);
      line = "";
    } else if (line.length() < 1024) {
      line += c;
    }
  }
}

// ---------------------------------------------------------------------------
// Grouping adverts into sightings

// One sighting per address and frame: tags that take turns between frames keep
// one entry per frame, each with its latest bytes.
static String frameKey(const Adv &a) {
  size_t k = a.len < 10 ? a.len : 10;
  return String(a.mac) + "/" + String(a.len) + "/" + hex(a.data, k);
}

static void takeAdvert(const Adv &a) {
  String raw = hex(a.data, a.len);
  if (settings.serialStream) {
    JsonDocument doc;
    doc["type"] = "adv";
    doc["mac"] = a.mac;
    doc["addr_type"] = a.addrType == 1 ? "random" : "public";
    doc["rssi"] = a.rssi;
    doc["raw"] = raw;
    if (a.truncated) doc["truncated"] = true;
    doc["ms"] = a.ms;
    send(doc);
  }
  if (!settings.uplinkEnabled || !settings.url.length()) return;

  String key = frameKey(a);
  auto it = pending.find(key);
  if (it == pending.end()) {
    if (pending.size() >= MAX_PENDING) {
      droppedFull++;
      return;
    }
    pending[key] = {String(a.mac), a.addrType, a.rssi, a.rssi, 1, a.ms, a.ms, raw};
  } else {
    Sighting &s = it->second;
    s.rssiLast = a.rssi;
    if (a.rssi > s.rssiMax) s.rssiMax = a.rssi;
    s.count++;
    s.lastMs = a.ms;
    s.raw = raw;
  }
}

// ---------------------------------------------------------------------------
// Uplink

static void upload() {
  if (WiFi.status() != WL_CONNECTED) return;

  JsonDocument doc;
  JsonObject g = doc["gateway"].to<JsonObject>();
  g["id"] = gatewayId;
  g["fw"] = FW_VERSION;
  g["uptime_ms"] = millis();
  g["wifi_rssi"] = WiFi.RSSI();
  g["dropped"] = droppedQueue + droppedFull;
  if (timeSynced()) g["time"] = iso(unixMs(millis()));

  JsonArray arr = doc["sightings"].to<JsonArray>();
  std::vector<String> keys;
  for (auto &kv : pending) {
    if (keys.size() >= MAX_BATCH) break;
    const Sighting &s = kv.second;
    JsonObject o = arr.add<JsonObject>();
    o["mac"] = s.mac;
    o["addr_type"] = s.addrType == 1 ? "random" : "public";
    o["rssi"] = s.rssiLast;
    o["rssi_max"] = s.rssiMax;
    o["count"] = s.count;
    o["first_ms"] = s.firstMs;
    o["last_ms"] = s.lastMs;
    if (timeSynced()) {
      o["first_seen"] = iso(unixMs(s.firstMs));
      o["last_seen"] = iso(unixMs(s.lastMs));
    }
    o["raw"] = s.raw;
    keys.push_back(kv.first);
  }

  String body;
  serializeJson(doc, body);

  HTTPClient http;
  if (settings.url.startsWith("https://")) http.useBuiltinCACertBundle();
  http.setTimeout(8000);
  if (!http.begin(settings.url)) {
    lastError = "bad url";
    uploadFailures++;
    return;
  }
  http.addHeader("Content-Type", "application/json");
  http.addHeader("User-Agent", "finnlytics-esp32-usb-gateway/" FW_VERSION);
  if (settings.apiKey.length()) http.addHeader("Authorization", "Bearer " + settings.apiKey);
  int code = http.POST(body);
  http.end();
  lastHttpCode = code;
  if (code >= 200 && code < 300) {
    for (auto &k : keys) pending.erase(k);
    batchesSent++;
    sightingsSent += keys.size();
    lastOkMs = millis();
    lastError = "";
  } else {
    uploadFailures++;
    lastError = code < 0 ? HTTPClient::errorToString(code) : ("HTTP " + String(code));
  }
}

static void keepWifi() {
  if (settings.networkCount == 0) return;
  if (WiFi.status() == WL_CONNECTED) {
    if (!ntpStarted) {
      configTime(0, 0, "pool.ntp.org", "time.google.com");
      ntpStarted = true;
    }
    return;
  }
  if (millis() - lastWifiTryMs < WIFI_RETRY_MS && lastWifiTryMs != 0) return;
  lastWifiTryMs = millis();
  wifiMulti.run(8000);
}

// ---------------------------------------------------------------------------

// Chips with NimBLE (C3, S3 and later) have room for TLS while scanning.
static bool lowMemoryChipOk() {
#if CONFIG_BT_NIMBLE_ENABLED
  return true;
#else
  return false;
#endif
}

static void startBle() {
  BLE.begin("");
  scan = BLE.getScan();
  scan.setActiveScan(true);
  scan.setInterval(100);
  scan.setWindow(99);
  scan.setFilterDuplicates(false);
  scan.onResult(onAdvert);
}

void setup() {
  Serial.begin(921600);
  Serial.setRxBufferSize(2048);

  uint64_t efuse = ESP.getEfuseMac();
  uint8_t m[6];
  for (int i = 0; i < 6; i++) m[i] = (efuse >> (8 * i)) & 0xff;
  gatewayId = hex(m, 6);

  prefs.begin("gw", false);
  loadSettings();

  WiFi.mode(WIFI_STA);
  WiFi.setAutoReconnect(true);
  rebuildWifi();

  // BLE only: hand classic Bluetooth's controller memory back to the heap.
  esp_bt_mem_release(ESP_BT_MODE_CLASSIC_BT);
  advQueue = xQueueCreate(QUEUE_LEN, sizeof(Adv));
  startBle();

  sendHello();
  sendConfig();
}

void loop() {
  if (!scan.isScanning()) {
    scan.clearResults();
    scan.start(5000);
  }

  Adv a;
  int n = 0;
  while (n++ < 64 && xQueueReceive(advQueue, &a, 0) == pdTRUE) takeAdvert(a);

  readSerial();
  keepWifi();

  uint32_t now = millis();
  if (settings.uplinkEnabled && settings.url.length() && !pending.empty() &&
      (lastUploadMs == 0 || now - lastUploadMs >= settings.intervalS * 1000)) {
    lastUploadMs = now;
    // The radio is shared, so scanning slows during an upload anyway. Stopping it
    // also frees the scan's result list, which TLS needs on the classic ESP32.
    scan.stop();
    scan.clearResults();
    // On the classic ESP32, Bluedroid leaves too little heap for a TLS handshake,
    // so the BLE host is shut down for HTTPS uploads and started again after.
    bool restartBle = settings.url.startsWith("https://") && !lowMemoryChipOk();
    if (restartBle) BLE.end();
    uint32_t heapBefore = ESP.getFreeHeap(), blockBefore = ESP.getMaxAllocHeap();
    upload();
    if (restartBle) startBle();
    logf("upload %d, heap %u, largest block %u, after restart %u", lastHttpCode, heapBefore, blockBefore,
         ESP.getFreeHeap());
  }
  if (now - lastStatusMs >= STATUS_EVERY_MS) {
    lastStatusMs = now;
    sendStatus();
  }
  delay(5);
}

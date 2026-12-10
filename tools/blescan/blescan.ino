// Raw BLE advertisement dumper: one JSON line per advertisement or scan response.
#include <Arduino.h>
#include <BLE.h>

BLEScan scan;

void setup() {
  Serial.begin(115200);
  BLE.begin("");
  scan = BLE.getScan();
  scan.setActiveScan(true);
  scan.setInterval(100);
  scan.setWindow(99);
  scan.setFilterDuplicates(false);
  scan.onResult([](const BLEAdvertisedDevice &d) {
    const uint8_t *p = d.getPayload();
    size_t n = d.getPayloadLength();
    Serial.printf("{\"t\":%lu,\"mac\":\"%s\",\"at\":%d,\"ty\":%d,\"rssi\":%d,\"raw\":\"",
                  millis(), d.getAddress().toString().c_str(), (int)d.getAddressType(),
                  (int)d.getAdvType(), d.getRSSI());
    for (size_t i = 0; i < n; i++) Serial.printf("%02x", p[i]);
    Serial.print("\"}\n");
  });
  Serial.println("{\"ready\":true}");
}

void loop() {
  if (!scan.isScanning()) {
    scan.clearResults();
    scan.start(10000);
  }
  delay(50);
}

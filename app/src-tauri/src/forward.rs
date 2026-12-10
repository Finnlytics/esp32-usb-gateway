// Forwarding through this computer: the app groups what the dongle hears over
// USB and posts it to an HTTP(S) endpoint, in the same format the dongle uses.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter};

use crate::settings::Forwarding;

const MAX_PENDING: usize = 5000;
const MAX_BATCH: usize = 500;

struct Sighting {
    mac: String,
    addr_type: String,
    rssi: i64,
    rssi_max: i64,
    count: u64,
    first_ms: u64,
    last_ms: u64,
    raw: String,
}

#[derive(Serialize, Clone, Default)]
pub struct ForwardStatus {
    enabled: bool,
    batches_sent: u64,
    sightings_sent: u64,
    failures: u64,
    pending: usize,
    dropped: u64,
    last_http_code: Option<u16>,
    last_error: Option<String>,
    last_ok_ago_ms: Option<u64>,
}

#[derive(Default)]
struct Inner {
    config: Forwarding,
    pending: HashMap<String, Sighting>,
    gateway_id: String,
    gateway_fw: String,
    status: ForwardStatus,
    last_ok: Option<Instant>,
}

pub struct Forwarder {
    inner: Mutex<Inner>,
}

fn iso(ms: u64) -> String {
    // Civil date from Unix days (Howard Hinnant's algorithm), to avoid a date crate.
    let secs = ms / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        ms % 1000
    )
}

impl Forwarder {
    pub fn start(app: AppHandle) -> Arc<Self> {
        let f = Arc::new(Forwarder { inner: Mutex::new(Inner::default()) });
        let worker = f.clone();
        std::thread::spawn(move || worker.run(app));
        f
    }

    pub fn configure(&self, config: Forwarding) {
        let mut i = self.inner.lock().unwrap();
        i.status.enabled = config.enabled;
        if !config.enabled {
            i.pending.clear();
        }
        i.config = config;
    }

    pub fn set_gateway(&self, id: &str, fw: &str) {
        let mut i = self.inner.lock().unwrap();
        i.gateway_id = id.to_string();
        i.gateway_fw = fw.to_string();
    }

    pub fn ingest(&self, mac: &str, addr_type: &str, rssi: i64, raw: &str, now_ms: u64) {
        let mut i = self.inner.lock().unwrap();
        if !i.config.enabled || i.config.url.is_empty() {
            return;
        }
        // Same grouping as the firmware: address, length and the first 10 bytes.
        let key = format!("{mac}/{}/{}", raw.len() / 2, &raw[..raw.len().min(20)]);
        if let Some(s) = i.pending.get_mut(&key) {
            s.rssi = rssi;
            s.rssi_max = s.rssi_max.max(rssi);
            s.count += 1;
            s.last_ms = now_ms;
            s.raw = raw.to_string();
        } else if i.pending.len() < MAX_PENDING {
            i.pending.insert(
                key,
                Sighting {
                    mac: mac.into(),
                    addr_type: addr_type.into(),
                    rssi,
                    rssi_max: rssi,
                    count: 1,
                    first_ms: now_ms,
                    last_ms: now_ms,
                    raw: raw.into(),
                },
            );
        } else {
            i.status.dropped += 1;
        }
    }

    fn run(&self, app: AppHandle) {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("finnlytics-esp32-usb-gateway-app/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client");
        let mut last_send = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let (interval, enabled) = {
                let i = self.inner.lock().unwrap();
                (i.config.interval_s.max(1), i.config.enabled && !i.config.url.is_empty())
            };
            if enabled && last_send.elapsed() >= Duration::from_secs(interval) {
                last_send = Instant::now();
                self.send(&client);
            }
            let status = {
                let mut i = self.inner.lock().unwrap();
                i.status.pending = i.pending.len();
                i.status.last_ok_ago_ms = i.last_ok.map(|t| t.elapsed().as_millis() as u64);
                i.status.clone()
            };
            let _ = app.emit("forward-status", status);
        }
    }

    fn send(&self, client: &reqwest::blocking::Client) {
        let (url, key, body, keys) = {
            let i = self.inner.lock().unwrap();
            if i.pending.is_empty() {
                return;
            }
            let keys: Vec<String> = i.pending.keys().take(MAX_BATCH).cloned().collect();
            let sightings: Vec<_> = keys
                .iter()
                .map(|k| {
                    let s = &i.pending[k];
                    json!({
                        "mac": s.mac, "addr_type": s.addr_type, "rssi": s.rssi, "rssi_max": s.rssi_max,
                        "count": s.count, "first_seen": iso(s.first_ms), "last_seen": iso(s.last_ms), "raw": s.raw,
                    })
                })
                .collect();
            let body = json!({
                "gateway": {
                    "id": i.gateway_id, "fw": i.gateway_fw, "via": "usb",
                    "time": iso(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64),
                },
                "sightings": sightings,
            });
            (i.config.url.clone(), i.config.api_key.clone(), body, keys)
        };
        let mut req = client.post(&url).json(&body);
        if !key.is_empty() {
            req = req.bearer_auth(key);
        }
        let result = req.send();
        let mut i = self.inner.lock().unwrap();
        match result {
            Ok(r) if r.status().is_success() => {
                for k in &keys {
                    i.pending.remove(k);
                }
                i.status.batches_sent += 1;
                i.status.sightings_sent += keys.len() as u64;
                i.status.last_http_code = Some(r.status().as_u16());
                i.status.last_error = None;
                i.last_ok = Some(Instant::now());
            }
            Ok(r) => {
                i.status.failures += 1;
                i.status.last_http_code = Some(r.status().as_u16());
                i.status.last_error = Some(format!("HTTP {}", r.status()));
            }
            Err(e) => {
                i.status.failures += 1;
                i.status.last_http_code = None;
                i.status.last_error = Some(e.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn iso_formats_unix_ms() {
        assert_eq!(super::iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(super::iso(1_797_000_000_123), "2026-12-11T14:40:00.123Z");
    }
}

// The serial link to the dongle: JSON lines both ways, at 921600 baud.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter};

use crate::adv;
use crate::forward::Forwarder;

pub const BAUD: u32 = 921_600;
const LIVE_EVERY: Duration = Duration::from_millis(700);
const LIVE_MAX_AGE: Duration = Duration::from_secs(60);

pub struct Connection {
    writer: Box<dyn serialport::SerialPort>,
    stop: Arc<AtomicBool>,
}

#[derive(Serialize, Clone)]
struct LiveDevice {
    mac: String,
    addr_type: String,
    rssi: i64,
    rssi_max: i64,
    count: u64,
    age_ms: u64,
    raw: String,
    kind: String,
    name: Option<String>,
}

struct Seen {
    dev: LiveDevice,
    last: Instant,
}

impl Connection {
    pub fn open(app: AppHandle, port: &str, forward: Arc<Forwarder>) -> Result<Self, String> {
        let serial = serialport::new(port, BAUD)
            .timeout(Duration::from_millis(100))
            .open()
            .map_err(|e| format!("Couldn't open {port}: {e}"))?;
        let writer = serial.try_clone().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_reader = stop.clone();
        std::thread::spawn(move || read_loop(app, serial, stop_reader, forward));
        let mut conn = Connection { writer, stop };
        // Ask for everything the UI shows straight away.
        for cmd in ["hello", "get_config", "status"] {
            let _ = conn.send(&serde_json::json!({ "cmd": cmd }));
        }
        Ok(conn)
    }

    pub fn send(&mut self, command: &Value) -> Result<(), String> {
        let mut line = serde_json::to_vec(command).map_err(|e| e.to_string())?;
        line.push(b'\n');
        self.writer.write_all(&line).map_err(|e| e.to_string())
    }

    pub fn close(self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn read_loop(app: AppHandle, serial: Box<dyn serialport::SerialPort>, stop: Arc<AtomicBool>, forward: Arc<Forwarder>) {
    let mut reader = BufReader::new(serial);
    let mut line = Vec::new();
    let mut live: HashMap<String, Seen> = HashMap::new();
    let mut last_emit = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => {}
            Ok(_) if line.ends_with(b"\n") => {
                handle_line(&app, &line, &mut live, &forward);
                line.clear();
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => {
                let _ = app.emit("device-closed", e.to_string());
                return;
            }
        }
        if last_emit.elapsed() >= LIVE_EVERY {
            last_emit = Instant::now();
            live.retain(|_, s| s.last.elapsed() < LIVE_MAX_AGE);
            let mut list: Vec<LiveDevice> = live
                .values()
                .map(|s| LiveDevice { age_ms: s.last.elapsed().as_millis() as u64, ..s.dev.clone() })
                .collect();
            list.sort_by(|a, b| b.rssi.cmp(&a.rssi));
            let _ = app.emit("live", list);
        }
    }
    let _ = app.emit("device-closed", "disconnected");
}

fn handle_line(app: &AppHandle, line: &[u8], live: &mut HashMap<String, Seen>, forward: &Forwarder) {
    let text = String::from_utf8_lossy(line);
    let text = text.trim();
    if !text.starts_with('{') {
        return; // boot messages from the ROM
    }
    let Ok(msg) = serde_json::from_str::<Value>(text) else { return };
    match msg["type"].as_str() {
        Some("adv") => {
            let mac = msg["mac"].as_str().unwrap_or_default().to_string();
            let raw = msg["raw"].as_str().unwrap_or_default().to_string();
            let rssi = msg["rssi"].as_i64().unwrap_or(-127);
            let addr_type = msg["addr_type"].as_str().unwrap_or("public").to_string();
            forward.ingest(&mac, &addr_type, rssi, &raw, now_ms());
            let summary = adv::summarise(&adv::from_hex(&raw));
            let seen = live.entry(mac.clone()).or_insert_with(|| Seen {
                dev: LiveDevice {
                    mac,
                    addr_type,
                    rssi,
                    rssi_max: rssi,
                    count: 0,
                    age_ms: 0,
                    raw: String::new(),
                    kind: String::new(),
                    name: None,
                },
                last: Instant::now(),
            });
            seen.dev.rssi = rssi;
            seen.dev.rssi_max = seen.dev.rssi_max.max(rssi);
            seen.dev.count += 1;
            seen.dev.raw = raw;
            seen.dev.kind = summary.kind;
            if summary.name.is_some() {
                seen.dev.name = summary.name;
            }
            seen.last = Instant::now();
        }
        Some("hello") => {
            forward.set_gateway(
                msg["id"].as_str().unwrap_or_default(),
                msg["fw"].as_str().unwrap_or_default(),
            );
            let _ = app.emit("device", msg);
        }
        Some("event") => {
            forward.device_event(msg["event"].clone());
            let _ = app.emit("device", msg);
        }
        _ => {
            let _ = app.emit("device", msg);
        }
    }
}

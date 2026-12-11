// Forwarding through this computer: the app groups what the dongle hears over
// USB and posts it to an HTTP(S) endpoint, in the same format the dongle uses.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};

use crate::settings::Forwarding;

const MAX_PENDING: usize = 5000;
const MAX_BATCH: usize = 500;
const MAX_EVENTS: usize = 200;
const BACKOFF_MIN: Duration = Duration::from_secs(10);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
const RETRY_AFTER_MAX_S: u64 = 3600;
const DRAIN_GAP: Duration = Duration::from_millis(250);
const REJECTS_BEFORE_REFUSED: u32 = 3;

#[derive(Clone)]
struct Sighting {
    mac: String,
    addr_type: String,
    rssi: i64,
    rssi_max: i64,
    count: u64,
    first_ms: u64,
    last_ms: u64,
    raw: String,
    seq: u64, // arrival order: posted oldest first, and the oldest is dropped when full
}

#[derive(Serialize, Clone, Copy, Default, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum UplinkState {
    #[default]
    Ok,
    Retrying,
    Refused,
}

#[derive(Serialize, Clone, Default)]
pub struct ForwardStatus {
    enabled: bool,
    state: UplinkState,
    batches_sent: u64,
    sightings_sent: u64,
    failures: u64,
    fail_streak: u32,
    rejected: u64,
    pending: usize,
    dropped: u64,
    events_pending: usize,
    last_http_code: Option<u16>,
    last_error: Option<String>,
    last_ok_ago_ms: Option<u64>,
    next_post_ms: Option<u64>,
    retry_after_s: Option<u64>,
}

/// How a reply decides what happens next.
#[derive(Debug, PartialEq)]
enum Outcome {
    Sent,
    Retry,  // no reply, 408, 429 or 5xx: back off and try again
    Reject, // 400, 413 or 422: the server won't take this batch
    Refuse, // anything else: the URL or the key is wrong
}

fn classify(code: Option<u16>) -> Outcome {
    match code {
        Some(200..=299) => Outcome::Sent,
        None | Some(408) | Some(429) | Some(500..) => Outcome::Retry,
        Some(400) | Some(413) | Some(422) => Outcome::Reject,
        Some(_) => Outcome::Refuse,
    }
}

/// Exponential backoff from the interval (at least 10 s) to 5 minutes, with 20% jitter.
fn backoff(interval: Duration, streak: u32, jitter: f64) -> Duration {
    let base = interval.max(BACKOFF_MIN);
    let cap = interval.max(BACKOFF_MAX);
    let wait = base.saturating_mul(1u32 << streak.saturating_sub(1).min(16)).min(cap);
    wait.mul_f64(0.8 + 0.4 * jitter.clamp(0.0, 1.0))
}

fn now_unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

#[derive(Default)]
struct Inner {
    config: Forwarding,
    pending: HashMap<String, Sighting>,
    arrivals: BTreeMap<u64, String>,
    next_seq: u64,
    buffer_full: bool,
    dropped_at_full: u64,
    events: VecDeque<Value>,
    events_lost: u64,
    gateway_id: String,
    gateway_fw: String,
    status: ForwardStatus,
    last_ok: Option<Instant>,
    last_attempt: Option<Instant>,
    wait: Duration,
    streak_start: Option<Instant>,
    batch_limit: usize,
    reject_streak: u32,
}

impl Inner {
    fn add_event(&mut self, event: Value) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
            self.events_lost += 1;
        }
        self.events.push_back(event);
    }

    /// The app's own events, marked so they can be told from the dongle's.
    fn app_event(&mut self, kind: &str, data: Value) {
        let at = iso(now_unix_ms());
        self.add_event(json!({ "source": "app", "type": kind, "at": at, "data": data }));
    }

    fn insert(&mut self, key: String, s: Sighting) {
        if self.pending.len() >= MAX_PENDING {
            self.drop_oldest();
        }
        self.arrivals.insert(s.seq, key.clone());
        self.pending.insert(key, s);
    }

    /// The buffer is first in, first out: when it's full, the oldest sighting goes.
    fn drop_oldest(&mut self) {
        let Some((_, key)) = self.arrivals.pop_first() else { return };
        self.pending.remove(&key);
        if !self.buffer_full {
            self.buffer_full = true;
            self.dropped_at_full = self.status.dropped;
            self.app_event("buffer_full", json!({}));
        }
        self.status.dropped += 1;
    }

    /// Takes the oldest sightings out to post. They go back with `restore` if the post fails,
    /// so adverts that arrive during the post are kept either way.
    fn take_batch(&mut self) -> Vec<(String, Sighting)> {
        let seqs: Vec<u64> = self.arrivals.keys().take(self.batch_limit).copied().collect();
        seqs.into_iter()
            .filter_map(|seq| {
                let key = self.arrivals.remove(&seq)?;
                let s = self.pending.remove(&key)?;
                Some((key, s))
            })
            .collect()
    }

    fn restore(&mut self, batch: Vec<(String, Sighting)>) {
        for (key, mut s) in batch {
            if let Some(newer) = self.pending.remove(&key) {
                self.arrivals.remove(&newer.seq);
                s.rssi = newer.rssi;
                s.rssi_max = s.rssi_max.max(newer.rssi_max);
                s.count += newer.count;
                s.last_ms = newer.last_ms;
                s.raw = newer.raw;
            }
            self.insert(key, s);
        }
    }

    /// Puts events back in front after a failed post, keeping the newest MAX_EVENTS.
    fn restore_events(&mut self, sent: Vec<Value>) {
        for e in sent.into_iter().rev() {
            self.events.push_front(e);
        }
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
            self.events_lost += 1;
        }
    }

    fn behind(&self, interval: Duration) -> bool {
        let Some(key) = self.arrivals.values().next() else { return false };
        now_unix_ms().saturating_sub(self.pending[key].first_ms) >= interval.as_millis() as u64
    }

    fn failed(&mut self, code: Option<u16>, error: String, state: UplinkState, interval: Duration) {
        self.status.failures += 1;
        self.status.last_error = Some(error.clone());
        if self.status.fail_streak == 0 {
            self.streak_start = Some(Instant::now());
            self.app_event("uplink_down", json!({ "code": code, "error": error }));
        }
        self.status.fail_streak += 1;
        if state == UplinkState::Refused && self.status.state != UplinkState::Refused {
            self.app_event("uplink_refused", json!({ "code": code }));
        }
        self.status.state = state;
        let jitter = (now_unix_ms() % 1000) as f64 / 1000.0;
        self.wait = if state == UplinkState::Refused {
            BACKOFF_MAX
        } else {
            backoff(interval, self.status.fail_streak, jitter)
        };
    }

    fn reset_uplink(&mut self) {
        self.status.state = UplinkState::Ok;
        self.status.fail_streak = 0;
        self.status.retry_after_s = None;
        self.reject_streak = 0;
        self.batch_limit = MAX_BATCH;
        self.wait = Duration::ZERO;
    }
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
        let f = Arc::new(Forwarder { inner: Mutex::new(Inner { batch_limit: MAX_BATCH, ..Inner::default() }) });
        let worker = f.clone();
        std::thread::spawn(move || worker.run(app));
        f
    }

    pub fn configure(&self, config: Forwarding) {
        let mut i = self.inner.lock().unwrap();
        i.status.enabled = config.enabled;
        if !config.enabled {
            i.pending.clear();
            i.arrivals.clear();
            i.events.clear();
        }
        i.config = config;
        i.reset_uplink();
    }

    pub fn set_gateway(&self, id: &str, fw: &str) {
        let mut i = self.inner.lock().unwrap();
        i.gateway_id = id.to_string();
        i.gateway_fw = fw.to_string();
    }

    /// An audit event from the dongle, posted as it came.
    pub fn device_event(&self, event: Value) {
        let mut i = self.inner.lock().unwrap();
        if i.config.enabled && !i.config.url.is_empty() {
            i.add_event(event);
        }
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
        } else {
            let seq = i.next_seq;
            i.next_seq += 1;
            let s = Sighting {
                mac: mac.into(),
                addr_type: addr_type.into(),
                rssi,
                rssi_max: rssi,
                count: 1,
                first_ms: now_ms,
                last_ms: now_ms,
                raw: raw.into(),
                seq,
            };
            i.insert(key, s);
        }
    }

    fn run(&self, app: AppHandle) {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("finnlytics-esp32-usb-gateway-app/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client");
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let due = {
                let mut i = self.inner.lock().unwrap();
                let enabled = i.config.enabled && !i.config.url.is_empty();
                let work = !i.pending.is_empty() || !i.events.is_empty();
                let ready = i.last_attempt.is_none_or(|t| t.elapsed() >= i.wait);
                if enabled && work && ready {
                    i.last_attempt = Some(Instant::now());
                }
                enabled && work && ready
            };
            if due {
                self.send(&client);
            }
            let status = {
                let mut i = self.inner.lock().unwrap();
                i.status.pending = i.pending.len();
                i.status.events_pending = i.events.len();
                i.status.last_ok_ago_ms = i.last_ok.map(|t| t.elapsed().as_millis() as u64);
                i.status.next_post_ms =
                    i.last_attempt.map(|t| i.wait.saturating_sub(t.elapsed()).as_millis() as u64);
                i.status.clone()
            };
            let _ = app.emit("forward-status", status);
        }
    }

    /// Posts the oldest sightings and decides when to post next from the reply. See `classify`.
    /// A Retry-After header (seconds) on any reply holds the next post off at least that long.
    fn send(&self, client: &reqwest::blocking::Client) {
        let (url, key, body, batch, events, interval) = {
            let mut i = self.inner.lock().unwrap();
            let interval = Duration::from_secs(i.config.interval_s.max(1));
            let batch = i.take_batch();
            // Events ride along with full batches, so a rejected batch is narrowed down to sightings.
            let with_events = i.batch_limit == MAX_BATCH || batch.is_empty();
            let events: Vec<Value> = if with_events { i.events.drain(..).collect() } else { vec![] };
            if batch.is_empty() && events.is_empty() {
                return;
            }
            let sightings: Vec<_> = batch
                .iter()
                .map(|(_, s)| {
                    json!({
                        "mac": s.mac, "addr_type": s.addr_type, "rssi": s.rssi, "rssi_max": s.rssi_max,
                        "count": s.count, "first_seen": iso(s.first_ms), "last_seen": iso(s.last_ms), "raw": s.raw,
                    })
                })
                .collect();
            let mut body = json!({
                "gateway": {
                    "id": i.gateway_id, "fw": i.gateway_fw, "via": "usb", "time": iso(now_unix_ms()),
                    "dropped": i.status.dropped, "rejected": i.status.rejected,
                },
                "sightings": sightings,
            });
            if !events.is_empty() {
                body["events"] = Value::Array(events.clone());
                if i.events_lost > 0 {
                    body["events_lost"] = json!(i.events_lost);
                }
            }
            (i.config.url.clone(), i.config.api_key.clone(), body, batch, events, interval)
        };

        let mut req = client.post(&url).json(&body);
        if !key.is_empty() {
            req = req.bearer_auth(key);
        }
        let (code, retry_after, error) = match req.send() {
            Ok(r) => {
                let retry_after = r
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(|s| s.min(RETRY_AFTER_MAX_S));
                (Some(r.status().as_u16()), retry_after, format!("HTTP {}", r.status()))
            }
            Err(e) => (None, None, e.to_string()),
        };

        let mut i = self.inner.lock().unwrap();
        i.status.last_http_code = code;
        match classify(code) {
            Outcome::Sent => {
                if !events.is_empty() {
                    i.events_lost = 0;
                }
                i.status.batches_sent += 1;
                i.status.sightings_sent += batch.len() as u64;
                i.status.last_error = None;
                i.last_ok = Some(Instant::now());
                i.reject_streak = 0;
                if i.status.fail_streak > 0 {
                    let down_ms = i.streak_start.map(|t| t.elapsed().as_millis() as u64);
                    let failures = i.status.fail_streak;
                    i.app_event("uplink_up", json!({ "failures": failures, "down_ms": down_ms }));
                }
                if i.buffer_full && i.pending.len() < MAX_PENDING {
                    let dropped = i.status.dropped - i.dropped_at_full;
                    i.app_event("buffer_recovered", json!({ "dropped": dropped }));
                    i.buffer_full = false;
                }
                i.status.fail_streak = 0;
                i.status.state = UplinkState::Ok;
                i.batch_limit = (i.batch_limit * 2).min(MAX_BATCH);
                i.wait = if i.behind(interval) { DRAIN_GAP } else { interval };
            }
            Outcome::Retry => {
                i.restore(batch);
                i.restore_events(events);
                i.failed(code, error, UplinkState::Retrying, interval);
            }
            Outcome::Refuse => {
                i.restore(batch);
                i.restore_events(events);
                i.failed(code, error, UplinkState::Refused, interval);
            }
            Outcome::Reject => {
                i.status.failures += 1;
                i.status.last_error = Some(error.clone());
                if batch.len() > 1 {
                    i.batch_limit = (batch.len() / 2).max(1);
                    i.restore(batch);
                    i.restore_events(events);
                    i.wait = DRAIN_GAP;
                } else if i.reject_streak + 1 > REJECTS_BEFORE_REFUSED {
                    // It turns every sighting away, so the fault is the server's: keep them.
                    i.restore(batch);
                    i.restore_events(events);
                    i.failed(code, error, UplinkState::Refused, interval);
                } else {
                    i.reject_streak += 1;
                    let data = match batch.first() {
                        Some((_, s)) => {
                            i.status.rejected += 1;
                            i.restore_events(events);
                            json!({ "code": code, "mac": s.mac, "raw": s.raw })
                        }
                        None => json!({ "code": code, "events": events.len() }),
                    };
                    i.app_event("rejected", data);
                    i.wait = DRAIN_GAP;
                }
            }
        }

        if retry_after != i.status.retry_after_s {
            i.app_event("server_retry_after", json!({ "seconds": retry_after.unwrap_or(0), "code": code }));
            i.status.retry_after_s = retry_after;
        }
        if let Some(s) = retry_after {
            i.wait = i.wait.max(Duration::from_secs(s));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn iso_formats_unix_ms() {
        assert_eq!(super::iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(super::iso(1_797_000_000_123), "2026-12-11T14:40:00.123Z");
    }

    #[test]
    fn classifies_replies() {
        assert_eq!(classify(Some(204)), Outcome::Sent);
        assert_eq!(classify(None), Outcome::Retry);
        assert_eq!(classify(Some(429)), Outcome::Retry);
        assert_eq!(classify(Some(503)), Outcome::Retry);
        assert_eq!(classify(Some(413)), Outcome::Reject);
        assert_eq!(classify(Some(401)), Outcome::Refuse);
        assert_eq!(classify(Some(404)), Outcome::Refuse);
    }

    #[test]
    fn backs_off_exponentially_to_the_cap() {
        let ten = Duration::from_secs(10);
        assert_eq!(backoff(ten, 1, 0.5), Duration::from_secs(10));
        assert_eq!(backoff(ten, 3, 0.5), Duration::from_secs(40));
        assert_eq!(backoff(ten, 30, 0.5), BACKOFF_MAX);
        assert_eq!(backoff(ten, 1, 0.0), Duration::from_secs(8));
        assert_eq!(backoff(Duration::from_secs(600), 4, 0.5), Duration::from_secs(600));
    }

    fn sighting(seq: u64, count: u64) -> Sighting {
        Sighting {
            mac: format!("m{seq}"),
            addr_type: "random".into(),
            rssi: -60,
            rssi_max: -60,
            count,
            first_ms: seq,
            last_ms: seq,
            raw: String::new(),
            seq,
        }
    }

    fn inner() -> Inner {
        Inner { batch_limit: MAX_BATCH, ..Inner::default() }
    }

    #[test]
    fn drops_the_oldest_when_full() {
        let mut i = inner();
        for seq in 0..MAX_PENDING as u64 + 3 {
            i.insert(format!("k{seq}"), sighting(seq, 1));
        }
        assert_eq!(i.pending.len(), MAX_PENDING);
        assert!(!i.pending.contains_key("k0") && !i.pending.contains_key("k2"));
        assert!(i.pending.contains_key("k3"));
        assert_eq!(i.status.dropped, 3);
        assert_eq!(i.events.len(), 1, "one buffer_full event per episode");
    }

    #[test]
    fn failed_batch_keeps_adverts_heard_during_the_post() {
        let mut i = inner();
        i.insert("a".into(), sighting(0, 5));
        i.insert("b".into(), sighting(1, 1));
        i.batch_limit = 1;
        let batch = i.take_batch();
        assert_eq!(batch[0].0, "a");
        // "a" is heard again while the post is in flight.
        i.insert("a".into(), sighting(7, 2));
        i.restore(batch);
        let a = &i.pending["a"];
        assert_eq!((a.count, a.seq), (7, 0), "counts merged, place in the queue kept");
        assert_eq!(i.arrivals.len(), 2);
        assert_eq!(i.arrivals.values().next().unwrap(), "a");
    }
}

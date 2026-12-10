// Light decoding of advertisements, only to label them in the live view.
// The gateway itself never decodes: it forwards raw bytes.

pub struct Summary {
    pub kind: String,
    pub name: Option<String>,
}

fn company(id: u16) -> Option<&'static str> {
    Some(match id {
        0x004c => "Apple",
        0x0006 => "Microsoft",
        0x0075 => "Samsung",
        0x00e0 => "Google",
        0x0059 => "Nordic",
        0x0499 => "Ruuvi",
        0x0639 => "Minew",
        0x0157 => "Huami",
        0x038f => "Xiaomi",
        _ => return None,
    })
}

pub fn summarise(raw: &[u8]) -> Summary {
    let mut kind: Option<String> = None;
    let mut name = None;
    let mut i = 0;
    while i < raw.len() {
        let len = raw[i] as usize;
        if len == 0 || i + 1 + len > raw.len() {
            break;
        }
        let t = raw[i + 1];
        let d = &raw[i + 2..i + 1 + len];
        match t {
            0x08 | 0x09 => name = Some(String::from_utf8_lossy(d).trim().to_string()),
            0xff if d.len() >= 2 => {
                let id = u16::from_le_bytes([d[0], d[1]]);
                let k = if id == 0x004c && d.len() >= 4 && d[2] == 0x02 && d[3] == 0x15 {
                    "iBeacon".to_string()
                } else if id == 0x0639 && d.len() >= 4 && d[2] == 0xca {
                    match d[3] {
                        0x00 => "Minew, info".to_string(),
                        0x02 => "Minew, name".to_string(),
                        0x03 => "Minew, sensor".to_string(),
                        0x05 => "Minew, temperature and humidity".to_string(),
                        0x1b => "Minew, asset tag".to_string(),
                        t => format!("Minew, frame {t:02x}"),
                    }
                } else if let Some(c) = company(id) {
                    c.to_string()
                } else {
                    format!("Company 0x{id:04x}")
                };
                kind.get_or_insert(k);
            }
            0x16 if d.len() >= 2 => {
                let uuid = u16::from_le_bytes([d[0], d[1]]);
                let k = match uuid {
                    0xfeaa => "Eddystone".to_string(),
                    0xffe1 => "Minew BeaconPlus".to_string(),
                    0xfe2c => "Google Fast Pair".to_string(),
                    0xfd6f => "Exposure Notification".to_string(),
                    _ => format!("Service data {uuid:04x}"),
                };
                kind = Some(k);
            }
            _ => {}
        }
        i += 1 + len;
    }
    Summary {
        kind: kind.unwrap_or_else(|| "Unknown".into()),
        name,
    }
}

pub fn from_hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

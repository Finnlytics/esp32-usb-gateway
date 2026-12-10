// Finnlytics ESP32 USB Gateway: desktop app for setting up and watching the dongle.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adv;
mod device;
mod flash;
mod forward;
mod settings;

use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, State};

pub struct AppState {
    conn: Mutex<Option<device::Connection>>,
    forward: Arc<forward::Forwarder>,
    settings: Mutex<settings::Settings>,
}

#[derive(Serialize)]
struct PortInfo {
    name: String,
    description: String,
    likely_esp32: bool,
}

// USB serial chips used on ESP32 boards: WCH CH34x, Silicon Labs CP210x,
// Espressif native USB, FTDI.
const ESP32_VIDS: [u16; 4] = [0x1a86, 0x10c4, 0x303a, 0x0403];

#[tauri::command]
fn list_ports() -> Result<Vec<PortInfo>, String> {
    let ports = serialport::available_ports().map_err(|e| e.to_string())?;
    let mut out: Vec<PortInfo> = ports
        .into_iter()
        .filter_map(|p| match p.port_type {
            serialport::SerialPortType::UsbPort(info) => {
                // macOS lists each port twice; the cu. one is the one to open.
                if p.port_name.starts_with("/dev/tty.") {
                    return None;
                }
                let description = [info.manufacturer, info.product]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                Some(PortInfo {
                    name: p.port_name,
                    description: if description.is_empty() {
                        format!("USB {:04x}:{:04x}", info.vid, info.pid)
                    } else {
                        description
                    },
                    likely_esp32: ESP32_VIDS.contains(&info.vid),
                })
            }
            _ => None,
        })
        .collect();
    out.sort_by_key(|p| !p.likely_esp32);
    Ok(out)
}

#[tauri::command]
fn connect(app: AppHandle, state: State<AppState>, port: String) -> Result<(), String> {
    let mut conn = state.conn.lock().unwrap();
    if let Some(c) = conn.take() {
        c.close();
    }
    *conn = Some(device::Connection::open(app, &port, state.forward.clone())?);
    let mut s = state.settings.lock().unwrap();
    s.last_port = Some(port);
    s.save();
    Ok(())
}

#[tauri::command]
fn disconnect(state: State<AppState>) {
    if let Some(c) = state.conn.lock().unwrap().take() {
        c.close();
    }
}

#[tauri::command]
fn send_command(state: State<AppState>, command: Value) -> Result<(), String> {
    match state.conn.lock().unwrap().as_mut() {
        Some(c) => c.send(&command),
        None => Err("No dongle connected".into()),
    }
}

#[tauri::command]
fn get_settings(state: State<AppState>) -> settings::Settings {
    state.settings.lock().unwrap().clone()
}

#[tauri::command]
fn set_forwarding(state: State<AppState>, forwarding: settings::Forwarding) {
    state.forward.configure(forwarding.clone());
    let mut s = state.settings.lock().unwrap();
    s.forwarding = forwarding;
    s.save();
}

#[derive(Serialize)]
struct Startup {
    view: Option<String>,
}

/// GATEWAY_UI_VIEW=live (or any screen) opens on that screen and connects to the
/// last port straight away. Used to take the README screenshots.
#[tauri::command]
fn startup() -> Startup {
    Startup { view: std::env::var("GATEWAY_UI_VIEW").ok() }
}

#[tauri::command]
fn flash_firmware(app: AppHandle, state: State<AppState>, port: String) -> Result<(), String> {
    // The flasher needs the port to itself.
    if let Some(c) = state.conn.lock().unwrap().take() {
        c.close();
    }
    let image = flash::firmware_image(&app)?;
    std::thread::spawn(move || flash::flash(app, port, image));
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let settings = settings::Settings::load(app.handle());
            let forward = forward::Forwarder::start(app.handle().clone());
            forward.configure(settings.forwarding.clone());
            app.manage(AppState {
                conn: Mutex::new(None),
                forward,
                settings: Mutex::new(settings),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_ports,
            connect,
            disconnect,
            send_command,
            get_settings,
            set_forwarding,
            flash_firmware,
            startup
        ])
        .run(tauri::generate_context!())
        .expect("error while running the app");
}

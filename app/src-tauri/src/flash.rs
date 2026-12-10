// Flashing the gateway firmware with espflash, so nobody needs Arduino installed.
use std::path::PathBuf;

use espflash::connection::{Connection, ResetAfterOperation, ResetBeforeOperation};
use espflash::flasher::Flasher;
use espflash::target::ProgressCallbacks;
use serde::Serialize;
use serialport::{FlowControl, SerialPortType, UsbPortInfo};
use tauri::{AppHandle, Emitter, Manager, path::BaseDirectory};

const IMAGE: &str = "firmware/esp32-usb-gateway.bin";

#[derive(Serialize, Clone)]
struct Progress {
    stage: &'static str,
    current: usize,
    total: usize,
    message: Option<String>,
}

struct Reporter {
    app: AppHandle,
    total: usize,
}

impl Reporter {
    fn emit(&self, stage: &'static str, current: usize, message: Option<String>) {
        let _ = self.app.emit("flash-progress", Progress { stage, current, total: self.total, message });
    }
}

impl ProgressCallbacks for Reporter {
    fn init(&mut self, _addr: u32, total: usize) {
        self.total = total;
        self.emit("writing", 0, None);
    }
    fn update(&mut self, current: usize) {
        self.emit("writing", current, None);
    }
    fn verifying(&mut self) {
        self.emit("verifying", self.total, None);
    }
    fn finish(&mut self, _skipped: bool) {
        self.emit("written", self.total, None);
    }
}

/// The merged image (bootloader, partition table and app) bundled with the app,
/// or the one in firmware/dist when running from source.
pub fn firmware_image(app: &AppHandle) -> Result<Vec<u8>, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(p) = app.path().resolve(IMAGE, BaseDirectory::Resource) {
        candidates.push(p);
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../firmware/dist/esp32-usb-gateway.bin"));
    for p in &candidates {
        if let Ok(bytes) = std::fs::read(p) {
            return Ok(bytes);
        }
    }
    Err("No firmware image found. Build it with firmware/build.sh first.".into())
}

pub fn flash(app: AppHandle, port: String, image: Vec<u8>) {
    let mut reporter = Reporter { app: app.clone(), total: image.len() };
    reporter.emit("connecting", 0, None);
    match run(&port, &image, &mut reporter) {
        Ok(()) => reporter.emit("done", image.len(), None),
        Err(e) => reporter.emit("error", 0, Some(e)),
    }
}

fn run(port: &str, image: &[u8], reporter: &mut Reporter) -> Result<(), String> {
    let usb = serialport::available_ports()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|p| p.port_name == port)
        .and_then(|p| match p.port_type {
            SerialPortType::UsbPort(info) => Some(info),
            _ => None,
        })
        .unwrap_or(UsbPortInfo { vid: 0, pid: 0, serial_number: None, manufacturer: None, product: None });

    let serial = serialport::new(port, 115_200)
        .flow_control(FlowControl::None)
        .open_native()
        .map_err(|e| format!("Couldn't open {port}: {e}"))?;
    let connection = Connection::new(
        serial,
        usb,
        ResetAfterOperation::HardReset,
        ResetBeforeOperation::DefaultReset,
        115_200,
    );
    let mut flasher = Flasher::connect(connection, true, true, true, None, Some(460_800))
        .map_err(|e| format!("Couldn't talk to the ESP32's bootloader: {e}"))?;
    reporter.emit("connected", 0, Some(format!("{}", flasher.chip())));
    // The merged image starts at the beginning of flash.
    flasher.write_bin_to_flash(0, image, reporter).map_err(|e| format!("Flashing failed: {e}"))?;
    let chip = flasher.chip();
    let mut conn = flasher.into_connection();
    conn.reset_after(true, chip).map_err(|e| e.to_string())?;
    Ok(())
}

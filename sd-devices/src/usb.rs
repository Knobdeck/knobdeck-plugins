//! The USB side for real: finds the vendor's decks on the HID bus and speaks their documented
//! reports (Elgato's public HID documentation, docs.elgato.com/streamdeck/hid): JPEG images in
//! chunked output reports, brightness as a feature report, buttons / encoders / touch as input
//! reports. Anything that needs the device is behind `hidapi`; the byte layouts are plain functions
//! with tests, so they are checked without hardware.
//!
//! Not documented there, so assumed (to verify on a real device): that key indexes run row-major
//! (left to right, top to bottom), and that a touch's x, y are strip coordinates.

use std::collections::VecDeque;
use std::time::Duration;

use hidapi::{HidApi, HidDevice};

use crate::device::{Device, Gone, Input};
use crate::manager::Bus;
use crate::spec::{Spec, MODELS};

const VENDOR: u16 = 0x0FD9;
/// (vendor, product, index into `MODELS`): add a row per supported device.
const IDS: &[(u16, u16, usize)] = &[(VENDOR, 0x0084, 0)];

/// An output report is 1024 bytes, zero padded.
const OUT_LEN: usize = 1024;
/// An input report is up to 512 bytes.
const IN_LEN: usize = 512;

/// A key image as output reports: header `[2, 0x07, key, done, size u16, chunk index u16]` + data.
pub fn key_reports(key: u8, jpeg: &[u8]) -> Vec<Vec<u8>> {
    chunked(jpeg, OUT_LEN - 8, |done, size, idx| {
        let mut h = vec![0x02, 0x07, key, done];
        h.extend((size as u16).to_le_bytes());
        h.extend(idx.to_le_bytes());
        h
    })
}

/// The whole screen's image: header `[2, 0x08, 0, done, size u16, chunk index u16]` + data.
pub fn screen_reports(jpeg: &[u8]) -> Vec<Vec<u8>> {
    chunked(jpeg, OUT_LEN - 8, |done, size, idx| {
        let mut h = vec![0x02, 0x08, 0, done];
        h.extend((size as u16).to_le_bytes());
        h.extend(idx.to_le_bytes());
        h
    })
}

/// An image on a rectangle of the window (strip): `[2, 0x0C, x, y, w, h (u16 each), done, chunk index u16, size u16, 0]` + data.
pub fn window_reports(x: u16, y: u16, w: u16, h: u16, jpeg: &[u8]) -> Vec<Vec<u8>> {
    chunked(jpeg, OUT_LEN - 16, |done, size, idx| {
        let mut r = vec![0x02, 0x0C];
        for v in [x, y, w, h] {
            r.extend(v.to_le_bytes());
        }
        r.push(done);
        r.extend(idx.to_le_bytes());
        r.extend((size as u16).to_le_bytes());
        r.push(0);
        r
    })
}

fn chunked(data: &[u8], room: usize, header: impl Fn(u8, usize, u16) -> Vec<u8>) -> Vec<Vec<u8>> {
    let n = data.len().div_ceil(room).max(1);
    (0..n)
        .map(|i| {
            let chunk = &data[(i * room).min(data.len())..((i + 1) * room).min(data.len())];
            let mut r = header(u8::from(i + 1 == n), chunk.len(), i as u16);
            r.extend_from_slice(chunk);
            r.resize(OUT_LEN, 0);
            r
        })
        .collect()
}

/// A backlight brightness feature report (0..=100), zero padded to 32 bytes.
pub fn brightness_report(percent: u8) -> Vec<u8> {
    let mut r = vec![0u8; 32];
    r[0] = 0x03;
    r[1] = 0x08;
    r[2] = percent.min(100);
    r
}

/// What changed between input reports, so the next report can be compared with the last.
#[derive(Default)]
struct InputState {
    keys: Vec<bool>,
    encoders: Vec<bool>,
}

/// Input events from one input report (`[1, command, payload length u16, payload...]`).
fn parse_input(report: &[u8], spec: &Spec, st: &mut InputState) -> Vec<Input> {
    let mut out = Vec::new();
    if report.len() < 4 || report[0] != 0x01 {
        return out;
    }
    let len = u16::from_le_bytes([report[2], report[3]]) as usize;
    let payload = &report[4..report.len().min(4 + len.max(0))];
    match report[1] {
        // Buttons: one byte each, 1 = pressed.
        0x00 => {
            let now: Vec<bool> = payload.iter().take(spec.keys()).map(|b| *b != 0).collect();
            st.keys.resize(now.len(), false);
            for (i, (a, b)) in st.keys.iter().zip(&now).enumerate() {
                if a != b {
                    out.push(if *b { Input::KeyDown(i) } else { Input::KeyUp(i) });
                }
            }
            st.keys = now;
        }
        // Touch: tap = type 1 at (x, y). The strip sections are the dials' sections.
        0x02 if payload.len() >= 6 && payload[0] == 0x01 && spec.dials > 0 => {
            let x = u16::from_le_bytes([payload[2], payload[3]]) as u32;
            let section = (x / spec.section_px.0.max(1)) as usize;
            if section < spec.dials {
                out.push(Input::StripTap(section));
            }
        }
        // Encoders: type 0 = press state per encoder, type 1 = signed ticks per encoder.
        0x03 if !payload.is_empty() => {
            let rest = &payload[1..payload.len().min(1 + spec.dials)];
            match payload[0] {
                0x00 => {
                    let now: Vec<bool> = rest.iter().map(|b| *b != 0).collect();
                    st.encoders.resize(now.len(), false);
                    for (i, (a, b)) in st.encoders.iter().zip(&now).enumerate() {
                        if !a && *b {
                            out.push(Input::DialPress(i));
                        }
                    }
                    st.encoders = now;
                }
                0x01 => {
                    for (i, t) in rest.iter().enumerate() {
                        let ticks = i32::from(*t as i8);
                        if ticks != 0 {
                            out.push(Input::DialTurn(i, ticks));
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
    out
}

/// One opened deck.
pub struct UsbDeck {
    dev: HidDevice,
    spec: Spec,
    serial: String,
    state: InputState,
    queue: VecDeque<Input>,
}

impl UsbDeck {
    fn write(&self, reports: Vec<Vec<u8>>) -> Result<(), Gone> {
        for (n, r) in reports.into_iter().enumerate() {
            // A long image is many reports: a short breath every few of them keeps a slow receiver
            // (or a virtual device) from being flooded.
            if n > 0 && n % 8 == 0 {
                std::thread::sleep(Duration::from_micros(400));
            }
            // A full queue (the device is busy) is not an unplugged device: wait a little and try again.
            let mut tries = 0;
            loop {
                match self.dev.write(&r) {
                    Ok(_) => break,
                    Err(_) if tries < 40 => {
                        tries += 1;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return Err(Gone),
                }
            }
        }
        Ok(())
    }
}

impl Device for UsbDeck {
    fn spec(&self) -> Spec {
        self.spec
    }

    fn serial(&self) -> String {
        self.serial.clone()
    }

    fn set_key(&mut self, index: usize, jpeg: &[u8]) -> Result<(), Gone> {
        self.write(key_reports(index as u8, jpeg))
    }

    fn set_section(&mut self, index: usize, jpeg: &[u8]) -> Result<(), Gone> {
        let (w, h) = self.spec.section_px;
        self.write(window_reports((index as u32 * w) as u16, 0, w as u16, h as u16, jpeg))
    }

    fn set_screen(&mut self, jpeg: &[u8]) -> Result<(), Gone> {
        self.write(screen_reports(jpeg))
    }

    fn set_brightness(&mut self, percent: u8) -> Result<(), Gone> {
        self.dev.send_feature_report(&brightness_report(percent)).map_err(|_| Gone)
    }

    fn next_input(&mut self, timeout: Duration) -> Result<Option<Input>, Gone> {
        if let Some(i) = self.queue.pop_front() {
            return Ok(Some(i));
        }
        let mut buf = [0u8; IN_LEN];
        let n = self.dev.read_timeout(&mut buf, timeout.as_millis() as i32).map_err(|_| Gone)?;
        if n > 0 {
            self.queue.extend(parse_input(&buf[..n], &self.spec, &mut self.state));
        }
        Ok(self.queue.pop_front())
    }
}

/// The HID bus: decks found by their vendor and product ids.
pub struct UsbBus {
    api: HidApi,
}

impl UsbBus {
    pub fn new() -> Result<UsbBus, String> {
        HidApi::new().map(|api| UsbBus { api }).map_err(|e| e.to_string())
    }
}

impl Bus for UsbBus {
    fn scan(&mut self, known: &dyn Fn(&str) -> bool) -> Vec<Box<dyn Device>> {
        if self.api.refresh_devices().is_err() {
            return Vec::new();
        }
        let mut found: Vec<Box<dyn Device>> = Vec::new();
        for info in self.api.device_list() {
            let Some(&(_, _, model)) = IDS.iter().find(|(v, p, _)| info.vendor_id() == *v && info.product_id() == *p) else { continue };
            let serial = info.serial_number().map(str::to_owned).filter(|s| !s.is_empty()).unwrap_or_else(|| info.path().to_string_lossy().into_owned());
            if known(&serial) || found.iter().any(|d| d.serial() == serial) {
                continue;
            }
            match info.open_device(&self.api) {
                Ok(dev) => found.push(Box::new(UsbDeck { dev, spec: MODELS[model], serial, state: InputState::default(), queue: VecDeque::new() })),
                Err(e) => knobdeck_sdk::log(format!("usb: cannot open {serial}: {e}")),
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rebuild(reports: &[Vec<u8>], header: usize, size_at: usize) -> Vec<u8> {
        reports.iter().flat_map(|r| r[header..header + u16::from_le_bytes([r[size_at], r[size_at + 1]]) as usize].to_vec()).collect()
    }

    #[test]
    fn a_key_image_is_cut_into_1024_byte_reports_that_put_it_back_together() {
        let jpeg: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
        let r = key_reports(5, &jpeg);
        assert_eq!(r.len(), 3);
        assert!(r.iter().all(|x| x.len() == 1024 && x[0] == 0x02 && x[1] == 0x07 && x[2] == 5));
        assert_eq!(r.iter().map(|x| x[3]).collect::<Vec<_>>(), [0, 0, 1], "only the last has the done flag");
        assert_eq!(r.iter().map(|x| u16::from_le_bytes([x[6], x[7]])).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(rebuild(&r, 8, 4), jpeg);
        assert_eq!(key_reports(0, &[1, 2, 3]).len(), 1);
    }

    #[test]
    fn a_screen_image_is_cut_like_a_key_image_with_its_own_command() {
        let jpeg = vec![9u8; 2100];
        let r = screen_reports(&jpeg);
        assert_eq!(r.len(), 3);
        assert!(r.iter().all(|x| x.len() == 1024 && x[0] == 0x02 && x[1] == 0x08));
        assert_eq!(r.iter().map(|x| x[3]).collect::<Vec<_>>(), [0, 0, 1]);
        assert_eq!(rebuild(&r, 8, 4), jpeg);
    }

    #[test]
    fn a_strip_image_names_its_rectangle() {
        let jpeg = vec![7u8; 2000];
        let r = window_reports(400, 0, 200, 100, &jpeg);
        assert_eq!(r.len(), 2);
        assert_eq!((u16::from_le_bytes([r[0][2], r[0][3]]), u16::from_le_bytes([r[0][6], r[0][7]]), u16::from_le_bytes([r[0][8], r[0][9]])), (400, 200, 100));
        assert_eq!((r[0][10], r[1][10]), (0, 1));
        assert_eq!(rebuild(&r, 16, 13), jpeg);
    }

    fn input(cmd: u8, payload: &[u8]) -> Vec<u8> {
        let mut r = vec![0x01, cmd];
        r.extend((payload.len() as u16).to_le_bytes());
        r.extend(payload);
        r.resize(IN_LEN, 0);
        r
    }

    #[test]
    fn keys_encoders_and_touch_become_inputs() {
        let spec = MODELS[0];
        let mut st = InputState::default();
        assert_eq!(parse_input(&input(0x00, &[0, 1, 0, 0, 0, 0, 0, 0]), &spec, &mut st), [Input::KeyDown(1)]);
        assert_eq!(parse_input(&input(0x00, &[0, 1, 0, 0, 0, 0, 0, 1]), &spec, &mut st), [Input::KeyDown(7)], "only what changed");
        assert_eq!(parse_input(&input(0x00, &[0; 8]), &spec, &mut st), [Input::KeyUp(1), Input::KeyUp(7)]);
        assert_eq!(parse_input(&input(0x03, &[0, 0, 0, 1, 0]), &spec, &mut st), [Input::DialPress(2)]);
        assert!(parse_input(&input(0x03, &[0, 0, 0, 0, 0]), &spec, &mut st).is_empty(), "a release is nothing");
        assert_eq!(parse_input(&input(0x03, &[1, 0, 0xFF, 0, 3]), &spec, &mut st), [Input::DialTurn(1, -1), Input::DialTurn(3, 3)]);
        // A tap at x = 450 is over the third section (200 px each).
        let mut touch = vec![0x01, 0x00];
        touch.extend(450u16.to_le_bytes());
        touch.extend(50u16.to_le_bytes());
        touch.extend([0; 4]);
        assert_eq!(parse_input(&input(0x02, &touch), &spec, &mut st), [Input::StripTap(2)]);
        assert!(parse_input(&[0x05, 0, 0, 0], &spec, &mut st).is_empty());
    }

    #[test]
    fn brightness_is_a_32_byte_feature_report() {
        let r = brightness_report(150);
        assert_eq!((r.len(), r[0], r[1], r[2]), (32, 0x03, 0x08, 100));
    }
}

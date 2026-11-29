//! A fake Stream Deck + that is a real (virtual) USB HID device: Linux `uhid` creates a HID device
//! with the vendor's documented ids (0FD9:0084), so anything that opens it like the real one (the
//! plugin's USB module, OpenDeck) sees a device. This program is the DEVICE side: it answers feature
//! reports, takes the image and brightness reports, and sends key / encoder / touch input reports.
//! Its screens and controls are the simulator web page (http://127.0.0.1:<port>/).
//!
//!   cargo run -p sd-devices --example fake_usb            (port 7892; needs /dev/uhid access)
//!
//! What is from Elgato's public HID documentation (docs.elgato.com/streamdeck/hid): ids, report ids
//! and layouts, chunked image reports, the input events. What is NOT documented there and is
//! chosen here (so it is a guess): the HID report descriptor bytes, product strings, the firmware
//! version text and the unit-information fields the page leaves open.
//! Not a measured model of the hardware: it proves the plumbing, not the hardware.

#[path = "../src/canvas.rs"]
#[allow(dead_code)]
mod canvas;
#[path = "../src/mockup.rs"]
#[allow(dead_code)]
mod mockup;
#[path = "../src/spec.rs"]
#[allow(dead_code)]
mod spec;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use knobdeck_sdk::render::image::{self, imageops, ImageFormat, Rgba, RgbaImage};

const VID: u32 = 0x0FD9;
const PID: u32 = 0x0084;
const SERIAL: &str = "FAKE0000SDP0001";
const EVENT: usize = 4380;
const KEYS: usize = 8;
const ENCODERS: usize = 4;

// uhid event types (linux/uhid.h)
const UHID_DESTROY: u32 = 1;
const UHID_OUTPUT: u32 = 6;
const UHID_GET_REPORT: u32 = 9;
const UHID_GET_REPORT_REPLY: u32 = 10;
const UHID_CREATE2: u32 = 11;
const UHID_INPUT2: u32 = 12;
const UHID_SET_REPORT: u32 = 13;
const UHID_SET_REPORT_REPLY: u32 = 14;

/// The report descriptor: ours (the documentation does not give one). A vendor-defined collection
/// with the report ids and sizes the documentation names: input 0x01 (512 bytes with the id),
/// output 0x02 (1024), and feature reports 0x03..=0x08 and 0x0A (32).
fn descriptor() -> Vec<u8> {
    let mut d: Vec<u8> = vec![0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01];
    // Input 0x01: 511 bytes.
    d.extend([0x85, 0x01, 0x09, 0x02, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x96, 0xFF, 0x01, 0x81, 0x02]);
    // Output 0x02: 1023 bytes.
    d.extend([0x85, 0x02, 0x09, 0x03, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x96, 0xFF, 0x03, 0x91, 0x02]);
    // Feature reports: 31 bytes each.
    for id in [0x03u8, 0x04, 0x05, 0x06, 0x07, 0x08, 0x0A] {
        d.extend([0x85, id, 0x09, 0x04, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x1F, 0xB1, 0x02]);
    }
    d.push(0xC0);
    d
}

struct State {
    keys: Vec<Option<Vec<u8>>>,
    key_chunks: HashMap<u8, Vec<u8>>,
    window: RgbaImage,
    window_written: bool,
    window_chunks: Vec<u8>,
    partial: Option<((u16, u16, u16, u16), Vec<u8>)>,
    brightness: u8,
    key_state: [bool; KEYS],
    plugged: bool,
    version: u64,
}

type Shared = Arc<Mutex<State>>;
type Uhid = Arc<Mutex<std::fs::File>>;

fn u16le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn event(kind: u32, body: &[u8]) -> Vec<u8> {
    let mut e = vec![0u8; EVENT];
    e[..4].copy_from_slice(&kind.to_le_bytes());
    e[4..4 + body.len()].copy_from_slice(body);
    e
}

fn create(uhid: &Uhid) -> std::io::Result<()> {
    let rd = descriptor();
    let mut b = vec![0u8; 4372];
    let name = b"Fake Stream Deck +";
    b[..name.len()].copy_from_slice(name);
    b[128..128 + 8].copy_from_slice(b"fake-usb");
    b[192..192 + SERIAL.len()].copy_from_slice(SERIAL.as_bytes());
    b[256..258].copy_from_slice(&(rd.len() as u16).to_le_bytes());
    b[258..260].copy_from_slice(&3u16.to_le_bytes()); // BUS_USB
    b[260..264].copy_from_slice(&VID.to_le_bytes());
    b[264..268].copy_from_slice(&PID.to_le_bytes());
    b[268..272].copy_from_slice(&0x0100u32.to_le_bytes());
    b[276..276 + rd.len()].copy_from_slice(&rd);
    uhid.lock().unwrap().write_all(&event(UHID_CREATE2, &b))
}

fn input(uhid: &Uhid, report: &[u8]) {
    let mut b = vec![0u8; 6 + 512];
    let n = report.len().min(512);
    b[..2].copy_from_slice(&(512u16).to_le_bytes());
    b[2..2 + n].copy_from_slice(&report[..n]);
    let _ = uhid.lock().unwrap().write_all(&event(UHID_INPUT2, &b[..2 + 512]));
}

fn report(cmd: u8, payload: &[u8]) -> Vec<u8> {
    let mut r = vec![0x01, cmd];
    r.extend((payload.len() as u16).to_le_bytes());
    r.extend(payload);
    r
}

/// Feature report asked for by the host (`GET_REPORT`).
fn get_feature(num: u8) -> Vec<u8> {
    let mut r = vec![0u8; 32];
    r[0] = num;
    match num {
        0x04 | 0x05 | 0x07 => {
            r[1] = 0x0C;
            r[6..14].copy_from_slice(b"FAKE1.00"); // the checksum (2..6) is not documented: left 0
        }
        0x06 => {
            r[1] = SERIAL.len() as u8;
            r[2..2 + SERIAL.len()].copy_from_slice(SERIAL.as_bytes());
        }
        0x08 => {
            // Unit information. Documented: rows, columns, key size, LCD size. The rest is
            // not defined for this model on the page: left 0.
            r[1] = 2;
            r[2] = 4;
            r[3..5].copy_from_slice(&120u16.to_le_bytes());
            r[5..7].copy_from_slice(&120u16.to_le_bytes());
            r[7..9].copy_from_slice(&800u16.to_le_bytes());
            r[9..11].copy_from_slice(&480u16.to_le_bytes());
        }
        0x0A => r[1] = 4, // sleep duration 0 (disabled)
        _ => {}
    }
    r
}

fn log(m: &str) {
    eprintln!("[fake_usb] {m}");
}

/// A host's output report (id 0x02): the image commands.
fn output(st: &Shared, b: &[u8]) {
    if b.len() < 8 || b[0] != 0x02 {
        return;
    }
    let mut s = st.lock().unwrap();
    match b[1] {
        0x07 => {
            let (btn, done, size, idx) = (b[2], b[3], u16le(b, 4) as usize, u16le(b, 6));
            let chunk = &b[8..(8 + size).min(b.len())];
            let buf = s.key_chunks.entry(btn).or_default();
            if idx == 0 {
                buf.clear();
            }
            buf.extend_from_slice(chunk);
            if done == 1 {
                let jpeg = s.key_chunks.remove(&btn).unwrap_or_default();
                if let Some(slot) = s.keys.get_mut(btn as usize) {
                    *slot = Some(jpeg);
                    s.version += 1;
                }
            }
        }
        0x0B => {
            let (done, size, idx) = (b[3], u16le(b, 4) as usize, u16le(b, 6));
            if idx == 0 {
                s.window_chunks.clear();
            }
            s.window_chunks.extend_from_slice(&b[8..(8 + size).min(b.len())]);
            if done == 1 {
                let jpeg = std::mem::take(&mut s.window_chunks);
                blit_window(&mut s, &jpeg, 0, 0);
            }
        }
        0x0C if b.len() >= 16 => {
            let rect = (u16le(b, 2), u16le(b, 4), u16le(b, 6), u16le(b, 8));
            let (done, idx, size) = (b[10], u16le(b, 11), u16le(b, 13) as usize);
            let chunk = b[16..(16 + size).min(b.len())].to_vec();
            if idx == 0 || s.partial.is_none() {
                s.partial = Some((rect, Vec::new()));
            }
            if let Some((_, buf)) = s.partial.as_mut() {
                buf.extend_from_slice(&chunk);
            }
            if done == 1 {
                if let Some(((x, y, _, _), jpeg)) = s.partial.take() {
                    blit_window(&mut s, &jpeg, x as i64, y as i64);
                }
            }
        }
        0x08 => log("full-screen image received (not shown by this fake)"),
        c => log(&format!("output command {c:#x} not handled")),
    }
}

fn blit_window(s: &mut State, jpeg: &[u8], x: i64, y: i64) {
    match image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg) {
        Ok(img) => {
            imageops::overlay(&mut s.window, &img.to_rgba8(), x, y);
            s.window_written = true;
            s.version += 1;
        }
        Err(e) => log(&format!("window image is not a JPEG: {e}")),
    }
}

/// A host's feature SET (report id 0x03).
fn set_feature(st: &Shared, b: &[u8]) {
    if b.len() < 2 || b[0] != 0x03 {
        return;
    }
    let mut s = st.lock().unwrap();
    match b[1] {
        0x08 if b.len() > 2 => {
            s.brightness = b[2].min(100);
            s.version += 1;
        }
        0x02 => log("show logo"),
        c => log(&format!("feature command {c:#x}: {:?}", &b[2..b.len().min(8)])),
    }
}

fn device_loop(mut read: std::fs::File, uhid: Uhid, st: Shared) {
    let mut buf = vec![0u8; EVENT];
    loop {
        match read.read(&mut buf) {
            Ok(n) if n >= 4 => {}
            _ => return,
        }
        let kind = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let p = &buf[4..];
        match kind {
            UHID_OUTPUT => {
                let size = u16le(p, 4096) as usize;
                output(&st, &p[..size.min(4096)]);
            }
            UHID_GET_REPORT => {
                let id = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                let data = get_feature(p[4]);
                let mut b = vec![0u8; 8 + data.len()];
                b[..4].copy_from_slice(&id.to_le_bytes());
                b[6..8].copy_from_slice(&(data.len() as u16).to_le_bytes());
                b[8..].copy_from_slice(&data);
                let _ = uhid.lock().unwrap().write_all(&event(UHID_GET_REPORT_REPLY, &b));
            }
            UHID_SET_REPORT => {
                let id = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                let size = u16le(p, 6) as usize;
                set_feature(&st, &p[8..8 + size.min(4096)]);
                let mut b = vec![0u8; 6];
                b[..4].copy_from_slice(&id.to_le_bytes());
                let _ = uhid.lock().unwrap().write_all(&event(UHID_SET_REPORT_REPLY, &b));
            }
            _ => {}
        }
    }
}

fn press_report(states: &[bool; KEYS]) -> Vec<u8> {
    report(0x00, &states.iter().map(|b| u8::from(*b)).collect::<Vec<_>>())
}

fn serve(mut stream: TcpStream, st: &Shared, uhid: &Uhid) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf)?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let mut first = req.lines().next().unwrap_or("").split_whitespace();
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or("/"));
    let parts: Vec<&str> = path.split('?').next().unwrap_or("/").trim_matches('/').split('/').collect();
    let spec = spec::MODELS[0];
    let (code, ctype, body): (&str, &str, Vec<u8>) = match (method, parts.as_slice()) {
        ("GET", [""]) => ("200 OK", "text/html; charset=utf-8", include_str!("../assets/sim.html").as_bytes().to_vec()),
        ("GET", ["layout"]) => ("200 OK", "application/json", mockup::layout(&spec).to_string().into_bytes()),
        ("GET", ["mockup.svg"]) => ("200 OK", "image/svg+xml", mockup::svg(&spec).into_bytes()),
        ("GET", ["state"]) => {
            let s = st.lock().unwrap();
            let j = serde_json::json!({
                "v": s.version, "plugged": s.plugged, "model": "Stream Deck + (fake USB device)", "brightness": s.brightness,
                "keys": s.keys.iter().map(Option::is_some).collect::<Vec<_>>(),
                "sections": vec![s.window_written; spec.dials],
            });
            ("200 OK", "application/json", j.to_string().into_bytes())
        }
        ("GET", ["key", n]) => {
            let s = st.lock().unwrap();
            match n.parse::<usize>().ok().and_then(|i| s.keys.get(i)).and_then(|o| o.clone()) {
                Some(j) => ("200 OK", "image/jpeg", j),
                None => ("404 Not Found", "text/plain", Vec::new()),
            }
        }
        ("GET", ["section", n]) => {
            let s = st.lock().unwrap();
            match n.parse::<u32>() {
                Ok(i) if s.window_written && i < spec.dials as u32 => {
                    let (w, h) = spec.section_px;
                    let crop = imageops::crop_imm(&s.window, i * w, 0, w, h).to_image();
                    let mut out = std::io::Cursor::new(Vec::new());
                    let _ = crop.write_to(&mut out, ImageFormat::Png);
                    ("200 OK", "image/png", out.into_inner())
                }
                _ => ("404 Not Found", "text/plain", Vec::new()),
            }
        }
        ("POST", ["in", what, rest @ ..]) => {
            let nums: Vec<i32> = rest.iter().filter_map(|p| p.parse().ok()).collect();
            let mut s = st.lock().unwrap();
            let r = match (*what, nums.as_slice()) {
                ("keydown", [i]) | ("keyup", [i]) if (*i as usize) < KEYS => {
                    s.key_state[*i as usize] = *what == "keydown";
                    Some(press_report(&s.key_state))
                }
                ("turn", [i, d]) if (*i as usize) < ENCODERS => {
                    let mut p = vec![0x01u8, 0, 0, 0, 0];
                    p[1 + *i as usize] = (*d).clamp(-127, 127) as i8 as u8;
                    Some(report(0x03, &p))
                }
                ("press", [i]) if (*i as usize) < ENCODERS => {
                    let mut down = vec![0x00u8, 0, 0, 0, 0];
                    down[1 + *i as usize] = 1;
                    input(uhid, &report(0x03, &down));
                    Some(report(0x03, &[0x00, 0, 0, 0, 0]))
                }
                ("tap", [i]) if (*i as usize) < spec.dials => {
                    // A tap in the middle of the section, in strip coordinates.
                    let (x, y) = (*i as u16 * spec.section_px.0 as u16 + spec.section_px.0 as u16 / 2, spec.section_px.1 as u16 / 2);
                    let mut p = vec![0x01u8, 0];
                    p.extend(x.to_le_bytes());
                    p.extend(y.to_le_bytes());
                    p.extend([0u8; 4]);
                    Some(report(0x02, &p))
                }
                _ => None,
            };
            drop(s);
            match r {
                Some(r) => {
                    input(uhid, &r);
                    ("200 OK", "text/plain", b"ok".to_vec())
                }
                None => ("400 Bad Request", "text/plain", Vec::new()),
            }
        }
        ("POST", ["plug", on]) => {
            let on = *on == "1";
            let mut s = st.lock().unwrap();
            if on != s.plugged {
                s.plugged = on;
                s.version += 1;
                drop(s);
                if on {
                    let _ = create(uhid);
                } else {
                    let _ = uhid.lock().unwrap().write_all(&event(UHID_DESTROY, &[]));
                }
            }
            ("200 OK", "text/plain", b"ok".to_vec())
        }
        _ => ("404 Not Found", "text/plain", Vec::new()),
    };
    write!(stream, "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(&body)
}

fn main() {
    let port: u16 = std::env::args().nth(1).and_then(|p| p.parse().ok()).unwrap_or(7892);
    let file = match std::fs::OpenOptions::new().read(true).write(true).open("/dev/uhid") {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cannot open /dev/uhid: {e}\nGive your user access first (see the udev rule in the plugin's README / the chat).");
            std::process::exit(1);
        }
    };
    let read = file.try_clone().expect("clone /dev/uhid");
    let uhid: Uhid = Arc::new(Mutex::new(file));
    let st: Shared = Arc::new(Mutex::new(State {
        keys: vec![None; KEYS],
        key_chunks: HashMap::new(),
        window: RgbaImage::from_pixel(800, 100, Rgba([0, 0, 0, 255])),
        window_written: false,
        window_chunks: Vec::new(),
        partial: None,
        brightness: 100,
        key_state: [false; KEYS],
        plugged: true,
        version: 1,
    }));
    create(&uhid).expect("create the virtual device");
    log(&format!("virtual Stream Deck + created ({VID:04x}:{PID:04x}, serial {SERIAL}); page: http://127.0.0.1:{port}/"));
    {
        let (u, s) = (uhid.clone(), st.clone());
        std::thread::spawn(move || device_loop(read, u, s));
    }
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("listen");
    for stream in listener.incoming().flatten() {
        let (s, u) = (st.clone(), uhid.clone());
        std::thread::spawn(move || {
            let _ = serve(stream, &s, &u);
        });
    }
}

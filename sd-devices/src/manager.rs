//! Finds devices, gives each its session and input loop, and forgets them when they go.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use knobdeck_sdk::protocol::device::DeviceEvent;

use crate::device::Device;
use crate::session::{Host, Session};

/// Where devices come from: the USB bus (or a fake).
pub trait Bus: Send {
    /// Devices found since the last call that are not yet known (by serial).
    fn scan(&mut self, known: &dyn Fn(&str) -> bool) -> Vec<Box<dyn Device>>;
}

struct Live {
    session: Session<'static>,
    dev: Box<dyn Device>,
}

/// The host's id for a device: its serial, as the plugin tells it (the host prefixes the plugin id).
type Id = String;

#[derive(Default)]
pub struct Manager {
    live: Mutex<HashMap<Id, Arc<Mutex<Live>>>>,
}

const POLL: Duration = Duration::from_millis(20);
/// How often a device the host has not opened yet is asked for again.
const REOPEN: Duration = Duration::from_secs(2);

impl Manager {
    pub fn is_known(&self, id: &str) -> bool {
        self.live.lock().unwrap().contains_key(id)
    }

    pub fn count(&self) -> usize {
        self.live.lock().unwrap().len()
    }

    /// A device was found: tell the host, ask for its deck and start listening to it.
    /// Returns the thread that runs its input loop (it ends when the device is gone).
    pub fn add(self: &Arc<Self>, dev: Box<dyn Device>, host: Arc<dyn Host + Send + Sync>, font: Option<knobdeck_sdk::render::FontRef<'static>>) -> std::thread::JoinHandle<()> {
        let id = dev.serial();
        let spec = dev.spec();
        let (layout, label) = (spec.layout_id(), spec.model);
        // The id the host knows it by is `<plugin id>:<serial>`; commands are sent with the serial.
        let live = Arc::new(Mutex::new(Live { session: Session::new(&id, spec, font), dev }));
        self.live.lock().unwrap().insert(id.clone(), live.clone());
        let me = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = host.attach(&id, &layout, label) {
                knobdeck_sdk::log(format!("device {id}: attach refused: {e}"));
                me.live.lock().unwrap().remove(&id);
                return;
            }
            {
                let mut l = live.lock().unwrap();
                let Live { session, dev } = &mut *l;
                if session.open(host.as_ref(), dev.as_mut()).is_err() {
                    drop(l);
                    me.gone(&id, host.as_ref());
                    return;
                }
            }
            let mut next_try = std::time::Instant::now() + REOPEN;
            let began = std::time::Instant::now();
            loop {
                let mut l = live.lock().unwrap();
                let Live { session, dev } = &mut *l;
                // The host has not given this device its deck yet (switched off, or not ready): ask again.
                if !session.is_open() && std::time::Instant::now() >= next_try {
                    next_try = std::time::Instant::now() + REOPEN;
                    if session.open(host.as_ref(), dev.as_mut()).is_err() {
                        break;
                    }
                }
                if session.animates() && session.tick(began.elapsed().as_millis() as u64, dev.as_mut()).is_err() {
                    break;
                }
                match dev.next_input(POLL) {
                    Err(_) => break,
                    Ok(None) => {}
                    Ok(Some(input)) => {
                        if session.on_input(input, host.as_ref(), dev.as_mut()).is_err() {
                            break;
                        }
                    }
                }
                drop(l);
                std::thread::sleep(Duration::from_millis(1));
            }
            me.gone(&id, host.as_ref());
        })
    }

    fn gone(&self, id: &str, host: &dyn Host) {
        self.live.lock().unwrap().remove(id);
        let _ = host.detach(id);
        knobdeck_sdk::log(format!("device {id}: gone"));
    }

    /// An event from the host for device `ev.device_id`.
    pub fn on_event(&self, ev: &DeviceEvent, host: &dyn Host) {
        let Some(live) = self.live.lock().unwrap().get(&ev.device_id).cloned() else { return };
        let mut l = live.lock().unwrap();
        let Live { session, dev } = &mut *l;
        let _ = session.on_event(ev, host, dev.as_mut());
    }
}

/// A bus with nothing on it: until the USB side exists.
pub struct NoBus;

impl Bus for NoBus {
    fn scan(&mut self, _known: &dyn Fn(&str) -> bool) -> Vec<Box<dyn Device>> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{fake::Fake, Input};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<(String, Value)>>,
        attached: Mutex<Vec<String>>,
        detached: AtomicUsize,
    }

    impl Host for Recorder {
        fn command(&self, _id: &str, cmd: &str, params: Value) -> Result<Value, String> {
            self.calls.lock().unwrap().push((cmd.to_owned(), params));
            Ok(json!({ "rev": 1, "tiles": [{ "id": "k0", "region": "keys", "col": 0, "row": 0, "kind": "button", "title": "k0" }] }))
        }
        fn attach(&self, id: &str, _layout: &str, _label: &str) -> Result<(), String> {
            self.attached.lock().unwrap().push(id.to_owned());
            Ok(())
        }
        fn detach(&self, _id: &str) -> Result<(), String> {
            self.detached.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn wait(f: impl Fn() -> bool) -> bool {
        for _ in 0..200 {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_device_attaches_opens_its_deck_runs_input_and_detaches_when_unplugged() {
        let host = Arc::new(Recorder::default());
        let m = Arc::new(Manager::default());
        let mut dev = Fake::new("SER1");
        dev.inputs.push_back(Input::KeyDown(0));
        let h = m.add(Box::new(dev), host.clone(), None);
        assert!(wait(|| host.calls.lock().unwrap().iter().any(|(c, p)| c == "deck_view_intent" && p["tile"] == "k0")));
        assert_eq!(host.attached.lock().unwrap().as_slice(), ["SER1"]);
        assert!(m.is_known("SER1"));
        // Unplug it: the loop ends, the host is told.
        {
            let live = m.live.lock().unwrap().get("SER1").cloned().unwrap();
            let mut l = live.lock().unwrap();
            // Reach the fake through its public field by replacing the device with an unplugged one.
            let mut gone = Fake::new("SER1");
            gone.unplugged = true;
            l.dev = Box::new(gone);
        }
        h.join().unwrap();
        assert_eq!(host.detached.load(Ordering::SeqCst), 1);
        assert!(!m.is_known("SER1") && m.count() == 0);
    }

    #[test]
    fn an_event_for_an_unknown_device_is_ignored() {
        let m = Manager::default();
        m.on_event(&DeviceEvent { device_id: "nope".into(), event: "deck-view".into(), payload: Value::Null, assets: vec![] }, &Recorder::default());
    }
}

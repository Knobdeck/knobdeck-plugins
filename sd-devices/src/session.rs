//! One device's conversation with KnobDeck: its deck in, bitmaps to the device; its input in,
//! intents to KnobDeck. The host and the device are traits, so the whole loop runs in a test.

use base64::Engine as _;
use knobdeck_sdk::protocol::device::DeviceEvent;
use knobdeck_sdk::render::{self, FontRef, Look};
use serde_json::{json, Value};

use crate::device::{Device, Gone, Input};
use crate::model::{Applied, Deck, Draw, Turn};
use crate::spec::Spec;

/// KnobDeck, as far as a device needs it.
pub trait Host {
    fn command(&self, device_id: &str, cmd: &str, params: Value) -> Result<Value, String>;
    /// A device is plugged in.
    fn attach(&self, _device_id: &str, _layout: &str, _label: &str) -> Result<(), String> {
        Ok(())
    }
    /// A device is gone.
    fn detach(&self, _device_id: &str) -> Result<(), String> {
        Ok(())
    }
}

/// The real host: the SDK's `device_command`.
pub struct SdkHost;

impl Host for SdkHost {
    fn command(&self, device_id: &str, cmd: &str, params: Value) -> Result<Value, String> {
        knobdeck_sdk::device_command(device_id, cmd, params).map_err(|e| e.message().to_string())
    }

    fn attach(&self, device_id: &str, layout: &str, label: &str) -> Result<(), String> {
        use knobdeck_sdk::protocol::device::DeviceAttach;
        knobdeck_sdk::device_attach(&DeviceAttach { device_id: device_id.to_owned(), layout: layout.to_owned(), label: Some(label.to_owned()), model: Some(label.to_owned()) })
            .map_err(|e| e.message().to_string())
    }

    fn detach(&self, device_id: &str) -> Result<(), String> {
        knobdeck_sdk::device_detach(device_id).map_err(|e| e.message().to_string())
    }
}

const JPEG_QUALITY: u8 = 90;
/// A whole-screen picture is big (a photo): a little more compression keeps its report count down.
const SCREEN_QUALITY: u8 = 78;
/// The shortest time between two whole-screen pictures.
const SCREEN_GAP: std::time::Duration = std::time::Duration::from_millis(250);

pub struct Session<'f> {
    pub id: String,
    deck: Deck<'f>,
    /// The grid the device shows: its keys, and the row of dials.
    open: (u64, u64),
    /// The host has given this device its deck. Until it has (the device is switched off in
    /// KnobDeck, or KnobDeck was not ready) the device is asked again.
    opened: bool,
    last_refusal: Option<String>,
    /// The last full-screen picture sent, and one held back because the last went too recently.
    screen_sent: Option<std::time::Instant>,
    screen_held: Option<render::RgbaImage>,
    /// The animation clock starts here.
    epoch: std::time::Instant,
}

impl<'f> Session<'f> {
    pub fn new(id: &str, spec: Spec, font: Option<FontRef<'f>>) -> Self {
        Session { id: id.to_owned(), deck: Deck::new(spec, Look::dark(), font), open: (spec.key_cols as u64, spec.grid_rows() as u64), opened: false, last_refusal: None, screen_sent: None, screen_held: None, epoch: std::time::Instant::now() }
    }

    /// Ask for the deck. The host answers with the view and then keeps the device up to date.
    pub fn open(&mut self, host: &dyn Host, dev: &mut dyn Device) -> Result<(), Gone> {
        match host.command(&self.id, "deck_view_open", json!({ "cols": self.open.0, "rows": self.open.1 })) {
            Ok(v) => {
                self.opened = true;
                self.last_refusal = None;
                self.apply_answer(&v, host, dev)
            }
            Err(e) => {
                self.opened = false;
                // Said once per reason, then retried quietly.
                if self.last_refusal.as_deref() != Some(e.as_str()) {
                    knobdeck_sdk::log(format!("deck_view_open: {e} (asking again until KnobDeck gives this device its deck)"));
                    self.last_refusal = Some(e);
                }
                Ok(())
            }
        }
    }

    /// Whether anything on the deck is animated (it needs `tick`).
    pub fn animates(&self) -> bool {
        self.deck.animates() || self.screen_held.is_some()
    }

    /// The animation clock: `ms` since the device was found. Redraws the frames that changed.
    pub fn tick(&mut self, dev: &mut dyn Device) -> Result<(), Gone> {
        let draws = self.deck.tick(self.epoch.elapsed().as_millis() as u64);
        self.write(draws, dev)?;
        // A screen held back is sent once its time is up.
        if self.screen_held.is_some() && self.screen_sent.is_none_or(|t| t.elapsed() >= SCREEN_GAP) {
            if let Some(image) = self.screen_held.take() {
                self.send_screen(image, dev)?;
            }
        }
        Ok(())
    }

    /// Whether a screen is waiting to be sent (the clock has to keep running).
    pub fn has_held(&self) -> bool {
        self.screen_held.is_some()
    }

    /// Whether the host has given this device its deck.
    pub fn is_open(&self) -> bool {
        self.opened
    }

    /// An event from the host (`assets`, `deck-view`, `deck-tiles`, ...).
    pub fn on_event(&mut self, ev: &DeviceEvent, host: &dyn Host, dev: &mut dyn Device) -> Result<(), Gone> {
        if ev.event == "assets" {
            let b64 = base64::engine::general_purpose::STANDARD;
            let assets: Vec<(String, Vec<u8>)> = ev.assets.iter().filter_map(|a| Some((a.id.clone(), b64.decode(&a.data).ok()?))).collect();
            self.deck.add_assets(&assets);
            // A view drawn before its images came shows them now.
            let ids: Vec<String> = assets.into_iter().map(|(id, _)| id).collect();
            return self.write(self.deck.redraw_for(&ids), dev);
        }
        // Images that came with the event itself.
        if !ev.assets.is_empty() {
            let b64 = base64::engine::general_purpose::STANDARD;
            let assets: Vec<(String, Vec<u8>)> = ev.assets.iter().filter_map(|a| Some((a.id.clone(), b64.decode(&a.data).ok()?))).collect();
            self.deck.add_assets(&assets);
        }
        self.show(&ev.event, &ev.payload, host, dev)
    }

    fn show(&mut self, event: &str, payload: &Value, host: &dyn Host, dev: &mut dyn Device) -> Result<(), Gone> {
        self.deck.set_clock(self.epoch.elapsed().as_millis() as u64);
        let (applied, draws) = self.deck.apply(event, payload);
        self.write(draws, dev)?;
        if applied == Applied::Resync {
            self.deck.forget_view();
            return self.open(host, dev);
        }
        Ok(())
    }

    /// A whole-screen picture is tens of KB (dozens of reports): at most one every `SCREEN_GAP`.
    /// One that comes sooner is held and sent (the newest) when the time is up.
    fn send_screen(&mut self, image: render::RgbaImage, dev: &mut dyn Device) -> Result<(), Gone> {
        let due = self.screen_sent.is_none_or(|t| t.elapsed() >= SCREEN_GAP);
        if !due {
            self.screen_held = Some(image);
            return Ok(());
        }
        self.screen_held = None;
        self.screen_sent = Some(std::time::Instant::now());
        dev.set_screen(&render::encode_jpeg(&image, SCREEN_QUALITY).unwrap_or_default())
    }

    /// Send the bitmaps to the device (JPEG, as it takes them).
    fn write(&mut self, draws: Vec<Draw>, dev: &mut dyn Device) -> Result<(), Gone> {
        for d in draws {
            match d {
                Draw::Key { index, image } => dev.set_key(index, &render::encode_jpeg(&image, JPEG_QUALITY).unwrap_or_default())?,
                Draw::Section { index, image } => dev.set_section(index, &render::encode_jpeg(&image, JPEG_QUALITY).unwrap_or_default())?,
                Draw::Screen { image } => self.send_screen(image, dev)?,
            }
        }
        Ok(())
    }

    /// What an intent's answer carries: the view the user is on now.
    fn apply_answer(&mut self, answer: &Value, host: &dyn Host, dev: &mut dyn Device) -> Result<(), Gone> {
        let view = if answer["view"].is_object() { &answer["view"] } else { answer };
        if view["tiles"].is_array() {
            self.show("deck-view", view, host, dev)?;
        }
        Ok(())
    }

    fn send(&mut self, intent: Option<Value>, host: &dyn Host, dev: &mut dyn Device) -> Result<(), Gone> {
        let Some(intent) = intent else { return Ok(()) };
        match host.command(&self.id, "deck_view_intent", intent) {
            Ok(answer) => self.apply_answer(&answer, host, dev),
            Err(e) => {
                knobdeck_sdk::log(format!("deck_view_intent: {e}"));
                Ok(())
            }
        }
    }

    /// The user did something on the device.
    pub fn on_input(&mut self, input: Input, host: &dyn Host, dev: &mut dyn Device) -> Result<(), Gone> {
        self.deck.set_clock(self.epoch.elapsed().as_millis() as u64);
        let turn = match input {
            Input::KeyDown(i) => self.deck.key_down(i).map_or(Turn::Nothing, Turn::Ask),
            Input::KeyUp(i) => self.deck.key_up(i).map_or(Turn::Nothing, Turn::Ask),
            Input::DialTurn(i, t) => self.deck.dial_turn(i, t),
            Input::DialPress(i) | Input::StripTap(i) => self.deck.dial_press(i),
        };
        match turn {
            Turn::Ask(intent) => self.send(Some(intent), host, dev),
            // What is in front on a wheel or a stack is this device's own: nothing goes to the host.
            Turn::Redraw(draws) => self.write(draws, dev),
            Turn::Nothing => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::fake::Fake;
    use knobdeck_sdk::protocol::device::DeviceAsset;
    use std::cell::RefCell;

    /// A scripted KnobDeck: answers each command from a queue and records what it was asked.
    struct Script {
        asked: RefCell<Vec<(String, Value)>>,
        answers: RefCell<Vec<Result<Value, String>>>,
    }

    impl Script {
        fn new(answers: Vec<Result<Value, String>>) -> Script {
            Script { asked: RefCell::new(vec![]), answers: RefCell::new(answers) }
        }
    }

    impl Host for Script {
        fn command(&self, _id: &str, cmd: &str, params: Value) -> Result<Value, String> {
            self.asked.borrow_mut().push((cmd.to_owned(), params));
            let mut a = self.answers.borrow_mut();
            if a.is_empty() { Ok(Value::Null) } else { a.remove(0) }
        }
    }

    fn tile(id: &str, region: &str, col: usize, row: usize, kind: &str) -> Value {
        json!({ "id": id, "region": region, "col": col, "row": row, "kind": kind, "title": id })
    }

    fn view(rev: u64, tiles: Vec<Value>) -> Value {
        json!({ "rev": rev, "tiles": tiles })
    }

    fn event(name: &str, payload: Value) -> DeviceEvent {
        DeviceEvent { device_id: "d".into(), event: name.into(), payload, assets: vec![] }
    }

    #[test]
    fn opening_draws_the_answer_and_a_press_runs_the_intent() {
        let host = Script::new(vec![
            Ok(view(1, vec![tile("k0", "keys", 0, 0, "button"), tile("s0", "dials", 0, 0, "dial_slot")])),
            Ok(json!({ "view": view(2, vec![tile("k0", "keys", 0, 0, "button"), tile("s0", "dials", 0, 0, "dial_slot")]) })),
        ]);
        let mut dev = Fake::new("S1");
        let mut s = Session::new("p:S1", crate::spec::MODELS[0], None);
        s.open(&host, &mut dev).unwrap();
        assert_eq!(host.asked.borrow()[0], ("deck_view_open".to_owned(), json!({ "cols": 4, "rows": 3 })));
        assert!(dev.keys[0].is_some() && dev.sections[0].is_some() && dev.keys[1].is_none());
        assert_eq!(&dev.keys[0].as_ref().unwrap()[..2], &[0xFF, 0xD8], "a JPEG");

        s.on_input(Input::KeyDown(0), &host, &mut dev).unwrap();
        assert_eq!(host.asked.borrow()[1], ("deck_view_intent".to_owned(), json!({ "intent": "press", "tile": "k0" })));
        s.on_input(Input::DialTurn(0, 2), &host, &mut dev).unwrap();
        s.on_input(Input::StripTap(0), &host, &mut dev).unwrap();
        let asked = host.asked.borrow();
        assert_eq!(asked[2].1, json!({ "intent": "dial_turn", "tile": "s0", "ticks": 2 }));
        assert_eq!(asked[3].1, json!({ "intent": "press", "tile": "s0" }));
    }

    #[test]
    fn turning_a_wheel_never_reaches_the_host_and_a_press_runs_the_action_in_front() {
        let mut t = tile("w", "dials", 0, 0, "dial_slot");
        let item = |id: &str| json!({ "id": id, "title": id });
        t["dial"] = json!({ "layout": "wheel", "all": [item("a"), item("b"), item("c")] });
        let host = Script::new(vec![Ok(view(1, vec![t])), Ok(json!({ "ok": true }))]);
        let mut dev = Fake::new("S1");
        let mut s = Session::new("p:S1", crate::spec::MODELS[0], None);
        s.open(&host, &mut dev).unwrap();
        s.on_input(Input::DialTurn(0, 1), &host, &mut dev).unwrap();
        s.on_input(Input::DialTurn(0, 1), &host, &mut dev).unwrap();
        assert_eq!(host.asked.borrow().len(), 1, "only the open: two turns, nothing asked");
        assert!(dev.sections[0].is_some(), "but the device drew them");
        s.on_input(Input::DialPress(0), &host, &mut dev).unwrap();
        assert_eq!(host.asked.borrow()[1].1, json!({ "intent": "dial_item", "tile": "w", "item": "c", "trigger": "press", "ticks": 1 }));
    }

    #[test]
    fn whole_screen_pictures_are_spaced_and_only_the_newest_waiting_one_is_sent() {
        let mut dev = Fake::new("S1");
        let mut s = Session::new("p:S1", crate::spec::MODELS[0], None);
        let pic = |c: u8| render::image::ImageBuffer::from_pixel(8, 8, render::image::Rgba([c, c, c, 255]));
        s.send_screen(pic(10), &mut dev).unwrap();
        let first = dev.screen.clone().unwrap();
        // Two more at once: held, the device sees nothing new yet.
        s.send_screen(pic(100), &mut dev).unwrap();
        s.send_screen(pic(200), &mut dev).unwrap();
        assert_eq!(dev.screen.as_ref().unwrap(), &first);
        assert!(s.has_held() && s.animates(), "the clock must keep running to send it");
        std::thread::sleep(SCREEN_GAP + std::time::Duration::from_millis(20));
        s.tick(&mut dev).unwrap();
        assert_ne!(dev.screen.as_ref().unwrap(), &first, "the newest went");
        assert!(!s.has_held());
    }

    #[test]
    fn a_device_the_host_refused_is_asked_again_and_then_gets_its_deck() {
        let host = Script::new(vec![Err("this device is switched off".into()), Ok(view(1, vec![tile("k0", "keys", 0, 0, "button")]))]);
        let mut dev = Fake::new("S1");
        let mut s = Session::new("p:S1", crate::spec::MODELS[0], None);
        s.open(&host, &mut dev).unwrap();
        assert!(!s.is_open() && dev.keys[0].is_none());
        s.open(&host, &mut dev).unwrap();
        assert!(s.is_open() && dev.keys[0].is_some());
    }

    #[test]
    fn pushed_patches_redraw_only_their_keys_and_a_stale_one_reopens() {
        let host = Script::new(vec![Ok(view(1, vec![tile("k0", "keys", 0, 0, "button"), tile("k1", "keys", 1, 0, "button")])), Ok(view(7, vec![tile("k0", "keys", 0, 0, "button")]))]);
        let mut dev = Fake::new("S1");
        let mut s = Session::new("p:S1", crate::spec::MODELS[0], None);
        s.open(&host, &mut dev).unwrap();
        dev.keys = vec![None; 8];
        s.on_event(&event("deck-tiles", json!({ "rev": 2, "base": 1, "tiles": [tile("k1", "keys", 1, 0, "toggle")] })), &host, &mut dev).unwrap();
        assert!(dev.keys[1].is_some() && dev.keys[0].is_none());
        // A patch made against a view this device doesn't have: the deck is asked for again.
        s.on_event(&event("deck-tiles", json!({ "rev": 9, "base": 5, "tiles": [] })), &host, &mut dev).unwrap();
        assert_eq!(host.asked.borrow().iter().filter(|(c, _)| c == "deck_view_open").count(), 2);
        assert!(dev.keys[0].is_some());
    }

    #[test]
    fn assets_arrive_first_and_a_failing_host_leaves_the_device_alone() {
        let host = Script::new(vec![Err("this device is switched off in KnobDeck's Devices".into())]);
        let mut dev = Fake::new("S1");
        let mut s = Session::new("p:S1", crate::spec::MODELS[0], None);
        let png = render::encode_png(&render::RgbaImage::from_pixel(8, 8, render::image::Rgba([255, 0, 0, 255]))).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(png);
        let mut ev = event("assets", Value::Null);
        ev.assets = vec![DeviceAsset { id: "img".into(), mime: "image/png".into(), data: b64 }];
        s.on_event(&ev, &host, &mut dev).unwrap();
        s.open(&host, &mut dev).unwrap(); // refused: nothing drawn, no panic
        assert!(dev.keys.iter().all(Option::is_none));
    }

    #[test]
    fn an_unplugged_device_reports_gone() {
        let host = Script::new(vec![Ok(view(1, vec![tile("k0", "keys", 0, 0, "button")]))]);
        let mut dev = Fake::new("S1");
        dev.unplugged = true;
        let mut s = Session::new("p:S1", crate::spec::MODELS[0], None);
        assert_eq!(s.open(&host, &mut dev), Err(Gone));
    }
}

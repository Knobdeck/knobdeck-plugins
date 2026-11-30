//! sd-devices for KnobDeck: a device plugin for one vendor's decks, every model. No actions: it
//! brings the hardware (keys, display strips, dials), speaks USB to it, and turns what KnobDeck
//! shows into pictures. The models are a table (`spec.rs`); the logic is the same for all.
mod device;
mod manager;
mod model;
mod session;
mod spec;
mod usb;

use std::sync::Arc;

use knobdeck_sdk::Plugin;

use manager::{Bus, Manager, NoBus};
use session::SdkHost;

/// The plugin's name (its id adds the OS: one package per OS): the vendor's devices, all models.
const ID: &str = "sd-devices";

/// The title font: DejaVu Sans (free licence, see assets/DejaVuSans-LICENSE.txt).
static FONT: &[u8] = include_bytes!("../assets/DejaVuSans.ttf");

fn plugin(manager: Arc<Manager>) -> Plugin {
    let mut p = Plugin::new(&format!("{ID}-{}", std::env::consts::OS), ID).version(env!("CARGO_PKG_VERSION")).platforms(&[std::env::consts::OS]).icon("app-icon.svg").description("Use this vendor's deck devices with KnobDeck: their keys, display strips and dials.");
    for layout in spec::layouts() {
        p = p.device_layout(layout);
    }
    p.on_device_event(move |ev| manager.on_event(&ev, &session::SdkHost))
}

fn main() {
    let manager = Arc::new(Manager::default());
    // The USB bus comes with the real device module; until then nothing is found.
    // The HID bus; a machine without HID support finds nothing.
    let mut bus: Box<dyn Bus> = match usb::UsbBus::new() {
        Ok(b) => Box::new(b),
        Err(e) => {
            knobdeck_sdk::log(format!("usb: {e}"));
            Box::new(NoBus)
        }
    };
    let scanner = manager.clone();
    std::thread::spawn(move || loop {
        let m = scanner.clone();
        for dev in bus.scan(&|id| m.is_known(id)) {
            scanner.add(dev, Arc::new(SdkHost), knobdeck_sdk::render::FontRef::try_from_slice(FONT).ok());
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
    plugin(manager).run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_declares_every_models_layout_and_no_actions() {
        let p = plugin(Arc::new(Manager::default()));
        let (m, actions) = p.to_json(knobdeck_sdk::Stage::Build).unwrap();
        assert_eq!(m["id"], format!("sd-devices-{}", std::env::consts::OS));
        assert_eq!(m["name"], "sd-devices");
        let ids: Vec<_> = m["device"]["profile_types"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(ids, spec::layouts().iter().map(|l| l.id.clone()).collect::<Vec<_>>());
        assert!(!m["device"]["profile_types"].to_string().contains("\"slider\""));
        assert_eq!(actions["actions"], serde_json::json!([]));
    }

    #[test]
    fn the_font_loads() {
        assert!(knobdeck_sdk::render::FontRef::try_from_slice(FONT).is_ok());
    }
}

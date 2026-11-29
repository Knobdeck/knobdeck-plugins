//! Stream Deck + for KnobDeck: a device plugin. No actions: it brings the hardware (its keys,
//! display strip and dials), speaks USB to it, and turns what KnobDeck shows into pictures.
mod device;
mod manager;
mod model;
mod session;

use std::sync::Arc;

use knobdeck_sdk::protocol::device::{LayoutDecl, Region, RegionKind};
use knobdeck_sdk::Plugin;

use manager::{Bus, Manager, NoBus};
use session::SdkHost;

/// The layout's id: what the device has, no brand (another maker's device with the same layout
/// reuses it). KnobDeck's profile type is `<this plugin's id>:keys4x2-dials4`.
pub const LAYOUT: &str = "keys4x2-dials4";

fn layout() -> LayoutDecl {
    let keys = ["button", "toggle", "multi", "hold", "folder", "link", "dynamic_wheel"].iter().map(|k| (*k).to_owned()).collect();
    LayoutDecl {
        id: LAYOUT.into(),
        label: "8 keys, 4 dials".into(),
        regions: vec![
            Region { id: "keys".into(), kind: RegionKind::Keys, cols: 4, rows: 2, count: 0, display: None, kinds: keys },
            Region { id: "dials".into(), kind: RegionKind::Dials, cols: 0, rows: 0, count: 4, display: Some("strip".into()), kinds: vec!["dial_slot".into()] },
        ],
    }
}

fn plugin(manager: Arc<Manager>) -> Plugin {
    Plugin::new("streamdeck-plus", "Stream Deck +")
        .description("Use a Stream Deck + with KnobDeck: its keys, display strip and dials.")
        .device_layout(layout())
        .on_device_event(move |ev| manager.on_event(&ev, &session::SdkHost))
}

fn main() {
    let manager = Arc::new(Manager::default());
    // The USB bus comes with the real device module; until then nothing is found.
    let mut bus: Box<dyn Bus> = Box::new(NoBus);
    let scanner = manager.clone();
    std::thread::spawn(move || loop {
        let m = scanner.clone();
        for dev in bus.scan(&|id| m.is_known(id)) {
            scanner.add(dev, Arc::new(SdkHost), None);
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
    plugin(manager).run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_declares_the_layout_and_no_actions() {
        let p = plugin(Arc::new(Manager::default()));
        let (m, _) = p.to_json(knobdeck_sdk::Stage::Build).unwrap();
        let t = &m["device"]["profile_types"][0];
        assert_eq!(t["id"], LAYOUT);
        assert_eq!(t["regions"][0]["cols"], 4);
        assert_eq!(t["regions"][1]["count"], 4);
        assert!(!t["regions"][0]["kinds"].as_array().unwrap().iter().any(|k| k == "slider"), "no slider on this device");
    }
}

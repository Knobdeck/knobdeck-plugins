//! The devices this plugin knows, one row each. Everything that differs between models is here:
//! the keys, the dials (and the strip over them), the pixel sizes. How a model is spoken to over
//! USB is the device module's job; how a deck is drawn and its input understood is the same for
//! all of them, so a new model is a row below (and its USB ids in `device`), nothing more.

use knobdeck_sdk::protocol::device::{LayoutDecl, Region, RegionKind};

/// What one model has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// What the user sees: the model's name.
    pub model: &'static str,
    /// Keys across and down.
    pub key_cols: usize,
    pub key_rows: usize,
    /// Dials, each with a section of the display strip above it. 0 = none.
    pub dials: usize,
    /// A key's image is this many px square.
    pub key_px: u32,
    /// One strip section's image.
    pub section_px: (u32, u32),
    /// The whole screen the keys and the strip are on (one panel): the keys sit in its upper part
    /// (an equal cell each), the strip along its bottom.
    pub screen_px: (u32, u32),
}

/// Every model supported. Add a row to support another.
pub const MODELS: &[Spec] = &[Spec { model: "Stream Deck +", key_cols: 4, key_rows: 2, dials: 4, key_px: 120, section_px: (200, 100), screen_px: (800, 480) }];

impl Spec {
    pub fn keys(&self) -> usize {
        self.key_cols * self.key_rows
    }

    /// The layout's id: what the device has and nothing else, so another maker's device with the
    /// same layout can share it (`keys4x2-dials4`, `keys5x3`).
    pub fn layout_id(&self) -> String {
        if self.dials > 0 {
            format!("keys{}x{}-dials{}", self.key_cols, self.key_rows, self.dials)
        } else {
            format!("keys{}x{}", self.key_cols, self.key_rows)
        }
    }

    /// Rows of the profile grid the layout covers: the keys, then one row for the dials.
    pub fn grid_rows(&self) -> usize {
        self.key_rows + usize::from(self.dials > 0)
    }

    /// The layout as the manifest declares it.
    pub fn layout(&self) -> LayoutDecl {
        let keys = ["button", "toggle", "multi", "hold", "folder", "link", "dynamic_wheel"].iter().map(|k| (*k).to_owned()).collect();
        let mut regions = vec![Region { id: "keys".into(), kind: RegionKind::Keys, cols: self.key_cols as u8, rows: self.key_rows as u8, count: 0, display: None, kinds: keys }];
        if self.dials > 0 {
            regions.push(Region { id: "dials".into(), kind: RegionKind::Dials, cols: 0, rows: 0, count: self.dials as u8, display: Some("strip".into()), kinds: vec!["dial_slot".into()] });
        }
        let label = if self.dials > 0 { format!("{} keys, {} dials", self.keys(), self.dials) } else { format!("{} keys", self.keys()) };
        LayoutDecl { id: self.layout_id(), label, regions, canvas: Some(crate::canvas::html(self)) }
    }
}

/// The layouts of every model, once each (models can share one).
pub fn layouts() -> Vec<LayoutDecl> {
    let mut out: Vec<LayoutDecl> = Vec::new();
    for m in MODELS {
        let l = m.layout();
        if !out.iter().any(|x| x.id == l.id) {
            out.push(l);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layout_is_named_by_what_the_device_has() {
        let plus = &MODELS[0];
        assert_eq!(plus.layout_id(), "keys4x2-dials4");
        assert_eq!(plus.grid_rows(), 3);
        let l = plus.layout();
        assert_eq!(l.regions.iter().map(|r| r.slots()).collect::<Vec<_>>(), vec![8, 4]);
        assert!(!l.regions.iter().flat_map(|r| &r.kinds).any(|k| k == "slider"));
        let plain = Spec { model: "x", key_cols: 5, key_rows: 3, dials: 0, key_px: 72, section_px: (0, 0), screen_px: (0, 0) };
        assert_eq!(plain.layout_id(), "keys5x3");
        assert_eq!(plain.layout().regions.len(), 1);
        assert_eq!(plain.grid_rows(), 3);
    }

    #[test]
    fn models_with_the_same_layout_share_it_and_ids_are_unique() {
        assert!(layouts().len() <= MODELS.len());
        let ids: Vec<_> = layouts().iter().map(|l| l.id.clone()).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(ids.len(), sorted.len());
    }
}

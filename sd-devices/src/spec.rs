//! The devices this plugin knows, one row each. Everything that differs between models is here:
//! the keys, the dials (and the strip over them), the pixel sizes. How a model is spoken to over
//! USB is the device module's job; how a deck is drawn and its input understood is the same for
//! all of them, so a new model is a row below (and its USB ids in `device`), nothing more.

use knobdeck_sdk::protocol::device::{LayoutDecl, Region, RegionKind, Size};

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
    /// The whole screen the keys and the strip are on, when they are one panel (0 = each key is its own display).
    pub screen_px: (u32, u32),
}

/// Every model supported. Add a row to support another.
pub const MODELS: &[Spec] = &[Spec { model: "Stream Deck +", key_cols: 4, key_rows: 2, dials: 4, key_px: 120, section_px: (200, 100), screen_px: (800, 480) }];

/// A rectangle on the screen in px: x, y, width, height.
pub type Rect = (u32, u32, u32, u32);

impl Spec {
    /// The strip: the area under the dials' display, along the screen's bottom (None: no strip).
    pub fn strip_rect(&self) -> Option<Rect> {
        if self.dials == 0 || self.screen_px.0 == 0 {
            return None;
        }
        Some((0, self.screen_px.1 - self.section_px.1, self.section_px.0 * self.dials as u32, self.section_px.1))
    }

    /// Where strip section `i` is on the screen.
    pub fn section_rect(&self, i: usize) -> Option<Rect> {
        let (_, y, _, h) = self.strip_rect()?;
        Some((self.section_px.0 * i as u32, y, self.section_px.0, h))
    }

    /// Where key `i` (row-major) is on the screen. NOT in the vendor's public documentation: the
    /// keys are assumed to run flush across the screen with the same gap between them, the rows
    /// 30 px apart and centred above the strip. A background under the keys is cut at these
    /// places, so verify them on a real device.
    pub fn key_rect(&self, i: usize) -> Option<Rect> {
        if self.screen_px.0 == 0 {
            return None;
        }
        let (cols, rows, k) = (self.key_cols as u32, self.key_rows as u32, self.key_px);
        let above = self.screen_px.1 - self.strip_rect().map_or(0, |r| r.3);
        let block = rows * k + rows.saturating_sub(1) * 30;
        let top = above.saturating_sub(block) / 2;
        let (c, r) = (i as u32 % cols, i as u32 / cols);
        let x = if cols > 1 { c * (self.screen_px.0 - k) / (cols - 1) } else { 0 };
        Some((x, top + r * (k + 30), k, k))
    }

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
        let screen = (self.screen_px.0 > 0).then(|| Size { w: self.screen_px.0, h: self.screen_px.1 });
        let strip = self.strip_rect().map(|r| Size { w: r.2, h: r.3 });
        LayoutDecl { id: self.layout_id(), label, regions, screen, strip }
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
    fn the_strip_and_the_keys_are_placed_on_the_screen_and_the_layout_declares_its_sizes() {
        let m = &MODELS[0];
        assert_eq!(m.strip_rect(), Some((0, 380, 800, 100)));
        assert_eq!(m.section_rect(2), Some((400, 380, 200, 100)));
        let k0 = m.key_rect(0).unwrap();
        let k3 = m.key_rect(3).unwrap();
        assert_eq!((k0.0, k0.2, k0.3), (0, 120, 120), "the first key is flush left");
        assert_eq!(k3.0 + k3.2, 800, "the last is flush right");
        assert!(m.key_rect(7).unwrap().1 + 120 <= 380, "above the strip");
        let l = m.layout();
        assert_eq!((l.screen.unwrap().w, l.screen.unwrap().h), (800, 480));
        assert_eq!((l.strip.unwrap().w, l.strip.unwrap().h), (800, 100));
        let own = Spec { model: "x", key_cols: 3, key_rows: 2, dials: 0, key_px: 72, section_px: (0, 0), screen_px: (0, 0) };
        assert!(own.key_rect(0).is_none() && own.strip_rect().is_none() && own.layout().screen.is_none());
    }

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

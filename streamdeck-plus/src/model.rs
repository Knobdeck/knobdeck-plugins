//! What a Stream Deck + shows and does, as plain data (no USB, no process): the host's deck view
//! in, bitmaps for the device out; the device's input in, host intents out.
//!
//! Layout `keys4x2-dials4`: keys are a 4 × 2 grid (index = row * 4 + col), the 4 dials sit under
//! them, and each dial has one section of the display strip above it. Tiles carry their `region`
//! (`keys` / `dials`) and their position inside it, as `knobdeck_core::deck_view::region_tiles` makes them.

use std::collections::HashMap;

use knobdeck_sdk::render::{self, DialArt, KeyArt, Look};
use serde_json::{json, Value};

pub const KEYS: usize = 8;
pub const KEY_COLS: usize = 4;
pub const DIALS: usize = 4;

/// One tile of the host's deck view, as much as the device needs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tile {
    pub id: String,
    pub region: String,
    pub col: usize,
    pub row: usize,
    pub kind: String,
    pub title: String,
    /// The icon's image id and size of one frame, when it has one.
    pub icon: Option<(String, u32, u32)>,
    pub error: bool,
    /// A slider-like value 0..=1, from the tile's bar.
    pub value: Option<f32>,
    /// A dial slot's `(index, count)`.
    pub position: Option<(usize, usize)>,
}

impl Tile {
    fn from_json(v: &Value) -> Option<Tile> {
        let icon = v["icon"].as_object().and_then(|i| Some((i.get("id")?.as_str()?.to_owned(), i.get("w")?.as_u64()? as u32, i.get("h")?.as_u64()? as u32)));
        let slider = &v["slider"];
        let value = slider["value"].as_f64().map(|x| {
            let (min, max) = (slider["min"].as_f64().unwrap_or(0.0), slider["max"].as_f64().unwrap_or(100.0));
            if max > min { ((x - min) / (max - min)).clamp(0.0, 1.0) as f32 } else { 0.0 }
        });
        Some(Tile {
            id: v["id"].as_str()?.to_owned(),
            region: v["region"].as_str().unwrap_or("").to_owned(),
            col: v["col"].as_u64().unwrap_or(0) as usize,
            row: v["row"].as_u64().unwrap_or(0) as usize,
            kind: v["kind"].as_str().unwrap_or("empty").to_owned(),
            title: v["title"].as_str().unwrap_or("").to_owned(),
            icon,
            error: v["error"].is_string(),
            value,
            position: v["dial"].as_object().map(|d| (d.get("index").and_then(Value::as_u64).unwrap_or(0) as usize, d.get("count").and_then(Value::as_u64).unwrap_or(0) as usize)),
        })
    }
}

/// A bitmap to put on the device.
#[derive(Debug, Clone, PartialEq)]
pub enum Draw {
    Key { index: usize, image: render::RgbaImage },
    /// The strip section above dial `index`.
    Section { index: usize, image: render::RgbaImage },
}

/// Pixel sizes of the device's screens.
#[derive(Debug, Clone, Copy)]
pub struct Sizes {
    pub key: u32,
    pub section: (u32, u32),
}

impl Default for Sizes {
    fn default() -> Self {
        Sizes { key: 120, section: (200, 100) }
    }
}

/// One device's deck.
pub struct Deck<'f> {
    tiles: HashMap<String, Tile>,
    images: HashMap<String, render::RgbaImage>,
    rev: u64,
    held: Option<String>,
    sizes: Sizes,
    look: Look,
    font: Option<render::FontRef<'f>>,
}

/// What the plugin should do about an event.
#[derive(Debug, PartialEq)]
pub enum Applied {
    /// Put these on the device.
    Draw(usize),
    /// The patch was made against another view than this one: ask for the deck again.
    Resync,
    Nothing,
}

impl<'f> Deck<'f> {
    pub fn new(sizes: Sizes, look: Look, font: Option<render::FontRef<'f>>) -> Self {
        Deck { tiles: HashMap::new(), images: HashMap::new(), rev: 0, held: None, sizes, look, font }
    }

    /// `assets` event: images the tiles name.
    pub fn add_assets(&mut self, assets: &[(String, Vec<u8>)]) {
        for (id, bytes) in assets {
            if let Ok(img) = render::decode_png(bytes) {
                self.images.insert(id.clone(), img);
            }
        }
    }

    /// `deck-view` (the whole view) or `deck-tiles` (what changed). Returns what to draw.
    pub fn apply(&mut self, event: &str, payload: &Value) -> (Applied, Vec<Draw>) {
        let list = || payload["tiles"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let changed: Vec<Tile> = match event {
            "deck-view" => {
                self.tiles.clear();
                self.rev = payload["rev"].as_u64().unwrap_or(0);
                list().iter().filter_map(Tile::from_json).collect()
            }
            "deck-tiles" => {
                if payload["base"].as_u64() != Some(self.rev) {
                    return (Applied::Resync, Vec::new());
                }
                self.rev = payload["rev"].as_u64().unwrap_or(self.rev);
                list().iter().filter_map(Tile::from_json).collect()
            }
            _ => return (Applied::Nothing, Vec::new()),
        };
        let draws: Vec<Draw> = changed.iter().filter_map(|t| self.draw(t)).collect();
        for t in changed {
            self.tiles.insert(t.id.clone(), t);
        }
        (Applied::Draw(draws.len()), draws)
    }

    /// The icon of a tile: its first frame (frames sit side by side in the image).
    fn icon_of(&self, t: &Tile) -> Option<render::RgbaImage> {
        let (id, w, h) = t.icon.as_ref()?;
        let atlas = self.images.get(id)?;
        let (w, h) = ((*w).min(atlas.width()).max(1), (*h).min(atlas.height()).max(1));
        Some(render::image::imageops::crop_imm(atlas, 0, 0, w, h).to_image())
    }

    fn draw(&self, t: &Tile) -> Option<Draw> {
        let icon = self.icon_of(t);
        match t.region.as_str() {
            "keys" if t.col < KEY_COLS && t.row < KEYS / KEY_COLS => {
                let art = KeyArt { title: &t.title, icon: icon.as_ref(), empty: t.kind == "empty", error: t.error, active: false };
                Some(Draw::Key { index: t.row * KEY_COLS + t.col, image: render::render_key(&art, self.sizes.key, &self.look, self.font.as_ref()) })
            }
            "dials" if t.col < DIALS => {
                let art = DialArt { title: &t.title, icon: icon.as_ref(), value: t.value, position: t.position, error: t.error };
                let (w, h) = self.sizes.section;
                Some(Draw::Section { index: t.col, image: render::render_dial(&art, w, h, &self.look, self.font.as_ref()) })
            }
            _ => None,
        }
    }

    fn key_tile(&self, index: usize) -> Option<&Tile> {
        self.tiles.values().find(|t| t.region == "keys" && t.row * KEY_COLS + t.col == index)
    }

    fn dial_tile(&self, index: usize) -> Option<&Tile> {
        self.tiles.values().find(|t| t.region == "dials" && t.col == index)
    }

    /// A key went down. A hold item starts holding; anything else presses. None: nothing there.
    pub fn key_down(&mut self, index: usize) -> Option<Value> {
        let t = self.key_tile(index)?;
        if t.kind == "empty" {
            return None;
        }
        let (id, hold) = (t.id.clone(), t.kind == "hold");
        if hold {
            self.held = Some(id.clone());
            return Some(json!({ "intent": "hold_start", "tile": id }));
        }
        Some(json!({ "intent": "press", "tile": id }))
    }

    /// A key came up: ends a hold started by [`key_down`](Self::key_down).
    pub fn key_up(&mut self, index: usize) -> Option<Value> {
        let t = self.key_tile(index)?;
        if self.held.as_deref() == Some(t.id.as_str()) {
            let id = self.held.take()?;
            return Some(json!({ "intent": "hold_end", "tile": id }));
        }
        None
    }

    /// Dial `index` turned `ticks` (positive = clockwise).
    pub fn dial_turn(&self, index: usize, ticks: i32) -> Option<Value> {
        let t = self.dial_tile(index).filter(|t| t.kind != "empty")?;
        (ticks != 0).then(|| json!({ "intent": "dial_turn", "tile": t.id, "ticks": ticks }))
    }

    /// Dial `index` pressed, or its strip section tapped (the same thing).
    pub fn dial_press(&self, index: usize) -> Option<Value> {
        let t = self.dial_tile(index).filter(|t| t.kind != "empty")?;
        Some(json!({ "intent": "press", "tile": t.id }))
    }

    /// Everything on the device is gone (unplugged / the host re-sent the deck).
    pub fn forget_view(&mut self) {
        self.tiles.clear();
        self.rev = 0;
        self.held = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use knobdeck_sdk::render::image::{ImageBuffer, Rgba};

    fn tile(id: &str, region: &str, col: usize, row: usize, kind: &str) -> Value {
        json!({ "id": id, "region": region, "col": col, "row": row, "kind": kind, "title": id })
    }

    fn view(rev: u64, tiles: Vec<Value>) -> Value {
        json!({ "rev": rev, "tiles": tiles })
    }

    fn deck() -> Deck<'static> {
        Deck::new(Sizes::default(), Look::dark(), None)
    }

    fn png(c: [u8; 4]) -> Vec<u8> {
        render::encode_png(&ImageBuffer::from_pixel(8, 8, Rgba(c))).unwrap()
    }

    #[test]
    fn a_view_draws_every_tile_to_its_key_or_section() {
        let mut d = deck();
        let (applied, draws) = d.apply("deck-view", &view(1, vec![
            tile("k0", "keys", 0, 0, "button"),
            tile("k5", "keys", 1, 1, "button"),
            tile("e", "keys", 3, 1, "empty"),
            tile("d2", "dials", 2, 0, "dial_slot"),
        ]));
        assert_eq!(applied, Applied::Draw(4));
        let keys: Vec<usize> = draws.iter().filter_map(|x| if let Draw::Key { index, .. } = x { Some(*index) } else { None }).collect();
        assert_eq!(keys, vec![0, 5, 7]);
        assert!(draws.iter().any(|x| matches!(x, Draw::Section { index: 2, image } if image.dimensions() == (200, 100))));
        assert!(draws.iter().all(|x| match x { Draw::Key { image, .. } => image.dimensions() == (120, 120), _ => true }));
    }

    #[test]
    fn a_patch_draws_only_what_changed_and_a_stale_one_asks_for_the_deck_again() {
        let mut d = deck();
        d.apply("deck-view", &view(1, vec![tile("k0", "keys", 0, 0, "button"), tile("k1", "keys", 1, 0, "button")]));
        let (a, draws) = d.apply("deck-tiles", &json!({ "rev": 2, "base": 1, "tiles": [tile("k1", "keys", 1, 0, "toggle")] }));
        assert_eq!((a, draws.len()), (Applied::Draw(1), 1));
        assert!(matches!(draws[0], Draw::Key { index: 1, .. }));
        let (a, draws) = d.apply("deck-tiles", &json!({ "rev": 9, "base": 5, "tiles": [] }));
        assert_eq!((a, draws.len()), (Applied::Resync, 0));
        assert_eq!(d.apply("theme", &json!({})).0, Applied::Nothing);
    }

    #[test]
    fn an_icon_names_an_image_that_arrives_as_an_asset() {
        let mut d = deck();
        d.add_assets(&[("img1".into(), png([255, 0, 0, 255]))]);
        let mut t = tile("k0", "keys", 0, 0, "button");
        t["icon"] = json!({ "id": "img1", "w": 8, "h": 8, "frames": 1 });
        let (_, draws) = d.apply("deck-view", &view(1, vec![t]));
        let Draw::Key { image, .. } = &draws[0] else { panic!() };
        assert_eq!(image.get_pixel(60, 60).0, [255, 0, 0, 255], "the icon is in the middle of the key");
        // An icon whose image has not arrived leaves the key plain.
        let mut t = tile("k1", "keys", 1, 0, "button");
        t["icon"] = json!({ "id": "missing", "w": 8, "h": 8, "frames": 1 });
        let (_, draws) = d.apply("deck-view", &view(2, vec![t]));
        let Draw::Key { image, .. } = &draws[0] else { panic!() };
        assert_eq!(image.get_pixel(60, 60).0, Look::dark().key);
    }

    #[test]
    fn keys_press_hold_items_hold_and_empty_keys_do_nothing() {
        let mut d = deck();
        d.apply("deck-view", &view(1, vec![
            tile("b", "keys", 0, 0, "button"),
            tile("h", "keys", 1, 0, "hold"),
            tile("e", "keys", 2, 0, "empty"),
        ]));
        assert_eq!(d.key_down(0), Some(json!({ "intent": "press", "tile": "b" })));
        assert_eq!(d.key_up(0), None);
        assert_eq!(d.key_down(1), Some(json!({ "intent": "hold_start", "tile": "h" })));
        assert_eq!(d.key_up(1), Some(json!({ "intent": "hold_end", "tile": "h" })));
        assert_eq!(d.key_up(1), None, "released once");
        assert_eq!(d.key_down(2), None);
        assert_eq!(d.key_down(7), None, "no tile there");
    }

    #[test]
    fn dials_turn_and_press_and_a_strip_tap_is_the_dial_press() {
        let mut d = deck();
        d.apply("deck-view", &view(1, vec![tile("s0", "dials", 0, 0, "dial_slot"), tile("s1", "dials", 1, 0, "empty")]));
        assert_eq!(d.dial_turn(0, -3), Some(json!({ "intent": "dial_turn", "tile": "s0", "ticks": -3 })));
        assert_eq!(d.dial_turn(0, 0), None);
        assert_eq!(d.dial_press(0), Some(json!({ "intent": "press", "tile": "s0" })));
        assert_eq!(d.dial_turn(1, 1), None, "an empty dial");
        assert_eq!(d.dial_press(3), None);
    }

    #[test]
    fn a_dial_shows_its_value_and_position() {
        let mut d = deck();
        let mut t = tile("s0", "dials", 0, 0, "dial_slot");
        t["slider"] = json!({ "value": 50.0, "min": 0.0, "max": 100.0 });
        t["dial"] = json!({ "layout": "stack", "index": 1, "count": 3, "item": "x" });
        let (_, with) = d.apply("deck-view", &view(1, vec![t]));
        let (_, without) = d.apply("deck-view", &view(2, vec![tile("s0", "dials", 0, 0, "dial_slot")]));
        assert_ne!(with, without);
    }
}

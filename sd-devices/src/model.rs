//! What a deck device shows and does, as plain data (no USB, no process): the host's deck view
//! in, bitmaps for the device out; the device's input in, host intents out.
//!
//! Keys are a grid (index = row * cols + col), the dials sit under them, and each dial has one
//! section of the display strip above it; how many of each is the model's [`Spec`]. Tiles carry their `region`
//! (`keys` / `dials`) and their position inside it, as `knobdeck_core::deck_view::region_tiles` makes them.

use std::collections::HashMap;

use knobdeck_sdk::render::{self, DialArt, KeyArt, Look};

use crate::spec::Spec;
use serde_json::{json, Value};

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
    /// The icon is a picture of its own, not a glyph (the host's `image` flag).
    pub picture: bool,
    pub error: bool,
    /// A slider-like value 0..=1, from the tile's bar.
    pub value: Option<f32>,
    /// A dial slot's `(index, count)`.
    pub position: Option<(usize, usize)>,
}

impl Tile {
    fn from_json(v: &Value) -> Option<Tile> {
        let icon = v["icon"].as_object().and_then(|i| Some((i.get("id")?.as_str()?.to_owned(), i.get("w")?.as_u64()? as u32, i.get("h")?.as_u64()? as u32)));
        let picture = v["icon"]["image"].as_bool().unwrap_or(false);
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
            picture,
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
    /// The whole screen (the background, with the strip's on it): sent before the keys and sections.
    Screen { image: render::RgbaImage },
}

/// `img` scaled up or down to cover `w x h`, centred, the overflow cut.
fn cover(img: &render::RgbaImage, w: u32, h: u32) -> render::RgbaImage {
    use render::image::imageops;
    let scale = (w as f32 / img.width() as f32).max(h as f32 / img.height() as f32);
    let (tw, th) = (((img.width() as f32 * scale).round() as u32).max(w), ((img.height() as f32 * scale).round() as u32).max(h));
    let big = imageops::resize(img, tw, th, imageops::FilterType::Triangle);
    imageops::crop_imm(&big, (tw - w) / 2, (th - h) / 2, w, h).to_image()
}

/// One device's deck.
pub struct Deck<'f> {
    tiles: HashMap<String, Tile>,
    images: HashMap<String, render::RgbaImage>,
    rev: u64,
    held: Option<String>,
    spec: Spec,
    look: Look,
    font: Option<render::FontRef<'f>>,
    /// The backgrounds the host gave (cut to the screen's and the strip's size) and the screen they
    /// make together, that every key and section is drawn on.
    bg_full: Option<render::RgbaImage>,
    bg_strip: Option<render::RgbaImage>,
    screen: Option<render::RgbaImage>,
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
    pub fn new(spec: Spec, look: Look, font: Option<render::FontRef<'f>>) -> Self {
        Deck { tiles: HashMap::new(), images: HashMap::new(), rev: 0, held: None, spec, look, font, bg_full: None, bg_strip: None, screen: None }
    }

    /// `assets` event: images the tiles name.
    pub fn add_assets(&mut self, assets: &[(String, Vec<u8>)]) {
        for (id, bytes) in assets {
            // PNG (icons) or JPEG (backgrounds).
            if let Ok(img) = render::image::load_from_memory(bytes) {
                self.images.insert(id.clone(), img.to_rgba8());
            }
        }
    }

    /// Redraw the tiles whose icon is one of `ids`: images can arrive after the view that names
    /// them was drawn (the host sends them first, but the device is busy opening its view).
    pub fn redraw_for(&self, ids: &[String]) -> Vec<Draw> {
        self.tiles.values().filter(|t| t.icon.as_ref().is_some_and(|(id, _, _)| ids.contains(id))).filter_map(|t| self.draw(t)).collect()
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
            "background" => return self.set_backgrounds(payload),
            _ => return (Applied::Nothing, Vec::new()),
        };
        // Only tiles this model has (a view made for a bigger layout is cut to it).
        let changed: Vec<Tile> = changed.into_iter().filter(|t| self.fits(t)).collect();
        let draws: Vec<Draw> = changed.iter().filter_map(|t| self.draw(t)).collect();
        for t in changed {
            self.tiles.insert(t.id.clone(), t);
        }
        (Applied::Draw(draws.len()), draws)
    }

    /// `background` event: `{ full: { id } | null, strip: { id } | null }`, the images already added
    /// as assets. Scales them to the screen and the strip, makes the screen they form, and redraws
    /// everything on it (the screen first).
    fn set_backgrounds(&mut self, payload: &Value) -> (Applied, Vec<Draw>) {
        let get = |k: &str| payload[k]["id"].as_str().and_then(|id| self.images.get(id)).cloned();
        let (full, strip) = (get("full"), get("strip"));
        let before = self.screen.is_some();
        let Some(strip_rect) = self.spec.strip_rect().filter(|_| self.spec.screen_px.0 > 0) else { return (Applied::Nothing, Vec::new()) };
        let (sw, sh) = self.spec.screen_px;
        self.bg_full = full.map(|i| cover(&i, sw, sh));
        self.bg_strip = strip.map(|i| cover(&i, strip_rect.2, strip_rect.3));
        self.screen = if self.bg_full.is_some() || self.bg_strip.is_some() {
            let mut s = self.bg_full.clone().unwrap_or_else(|| render::image::ImageBuffer::from_pixel(sw, sh, render::image::Rgba(self.look.empty)));
            if let Some(b) = &self.bg_strip {
                render::image::imageops::replace(&mut s, b, i64::from(strip_rect.0), i64::from(strip_rect.1));
            }
            Some(s)
        } else {
            None
        };
        if !before && self.screen.is_none() {
            return (Applied::Nothing, Vec::new());
        }
        // No background any more: the screen goes back to black.
        let screen = self.screen.clone().unwrap_or_else(|| render::image::ImageBuffer::from_pixel(sw, sh, render::image::Rgba(self.look.empty)));
        let mut draws = vec![Draw::Screen { image: screen }];
        draws.extend(self.tiles.values().filter_map(|t| self.draw(t)));
        (Applied::Draw(draws.len()), draws)
    }

    /// The part of the screen under `rect`, to draw on.
    fn under(&self, rect: Option<crate::spec::Rect>) -> Option<render::RgbaImage> {
        let (x, y, w, h) = rect?;
        let s = self.screen.as_ref()?;
        Some(render::image::imageops::crop_imm(s, x, y, w, h).to_image())
    }

    fn fits(&self, t: &Tile) -> bool {
        match t.region.as_str() {
            "keys" => t.col < self.spec.key_cols && t.row < self.spec.key_rows,
            "dials" => t.col < self.spec.dials,
            _ => false,
        }
    }

    /// The icon of a tile: its first frame (frames sit side by side in the image).
    fn icon_of(&self, t: &Tile) -> Option<render::RgbaImage> {
        let (id, w, h) = t.icon.as_ref()?;
        let Some(atlas) = self.images.get(id) else {
            knobdeck_sdk::log(format!("tile {}: its icon image {id} has not arrived", t.id));
            return None;
        };
        let (w, h) = ((*w).min(atlas.width()).max(1), (*h).min(atlas.height()).max(1));
        Some(render::image::imageops::crop_imm(atlas, 0, 0, w, h).to_image())
    }

    fn draw(&self, t: &Tile) -> Option<Draw> {
        let icon = self.icon_of(t);
        match t.region.as_str() {
            "keys" if t.col < self.spec.key_cols && t.row < self.spec.key_rows => {
                let art = KeyArt { title: &t.title, icon: icon.as_ref(), picture: t.picture, empty: t.kind == "empty", error: t.error, active: false };
                let index = t.row * self.spec.key_cols + t.col;
                let base = self.under(self.spec.key_rect(index));
                Some(Draw::Key { index, image: render::render_key_on(&art, self.spec.key_px, &self.look, self.font.as_ref(), base.as_ref()) })
            }
            "dials" if t.col < self.spec.dials => {
                let art = DialArt { title: &t.title, icon: icon.as_ref(), picture: t.picture, value: t.value, position: t.position, error: t.error };
                let (w, h) = self.spec.section_px;
                let base = self.under(self.spec.section_rect(t.col));
                Some(Draw::Section { index: t.col, image: render::render_dial_on(&art, w, h, &self.look, self.font.as_ref(), base.as_ref()) })
            }
            _ => None,
        }
    }

    fn key_tile(&self, index: usize) -> Option<&Tile> {
        self.tiles.values().find(|t| t.region == "keys" && t.row * self.spec.key_cols + t.col == index)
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
    use crate::spec::MODELS;
    use knobdeck_sdk::render::image::{ImageBuffer, Rgba};

    fn tile(id: &str, region: &str, col: usize, row: usize, kind: &str) -> Value {
        json!({ "id": id, "region": region, "col": col, "row": row, "kind": kind, "title": id })
    }

    fn view(rev: u64, tiles: Vec<Value>) -> Value {
        json!({ "rev": rev, "tiles": tiles })
    }

    fn deck() -> Deck<'static> {
        Deck::new(MODELS[0], Look::dark(), None)
    }

    fn png_with_corner(c: [u8; 4], corner: [u8; 4]) -> Vec<u8> {
        let mut img = ImageBuffer::from_pixel(8, 8, Rgba(c));
        img.put_pixel(0, 0, Rgba(corner));
        render::encode_png(&img).unwrap()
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
    fn a_background_is_cut_to_the_screen_and_every_key_and_section_is_drawn_on_it() {
        use render::image::{ImageBuffer, ImageFormat, Rgba};
        let jpeg = |c: [u8; 4], w: u32, h: u32| {
            let mut out = std::io::Cursor::new(Vec::new());
            render::image::DynamicImage::ImageRgba8(ImageBuffer::from_pixel(w, h, Rgba(c))).to_rgb8().write_to(&mut out, ImageFormat::Jpeg).unwrap();
            out.into_inner()
        };
        let mut d = deck();
        d.apply("deck-view", &view(1, vec![tile("k1", "keys", 1, 0, "empty"), tile("s0", "dials", 0, 0, "dial_slot")]));
        // A big picture for the screen (it is cut down to 800 x 480) and another for the strip only.
        d.add_assets(&[("full".into(), jpeg([20, 120, 220, 255], 1600, 960)), ("strip".into(), jpeg([200, 40, 40, 255], 400, 50))]);
        let (applied, draws) = d.apply("background", &json!({ "full": { "id": "full" }, "strip": { "id": "strip" } }));
        assert_eq!(applied, Applied::Draw(3));
        let Draw::Screen { image } = &draws[0] else { panic!("the screen goes first") };
        assert_eq!(image.dimensions(), (800, 480));
        let near = |p: [u8; 4], c: [u8; 3]| (0..3).all(|i| (i32::from(p[i]) - i32::from(c[i])).abs() < 12);
        assert!(near(image.get_pixel(400, 100).0, [20, 120, 220]), "the screen background above the strip");
        assert!(near(image.get_pixel(400, 430).0, [200, 40, 40]), "the strip's own background in the strip");
        // An empty key is the background under it; a section shows the strip's.
        let key = draws.iter().find_map(|x| if let Draw::Key { index: 1, image } = x { Some(image) } else { None }).unwrap();
        assert!(near(key.get_pixel(60, 60).0, [20, 120, 220]));
        let sec = draws.iter().find_map(|x| if let Draw::Section { index: 0, image } = x { Some(image) } else { None }).unwrap();
        assert!(near(sec.get_pixel(5, 5).0, [200, 40, 40]));
        // Taking the backgrounds away: black again, redrawn.
        let (_, draws) = d.apply("background", &json!({ "full": null, "strip": null }));
        let Draw::Screen { image } = &draws[0] else { panic!() };
        assert_eq!(image.get_pixel(400, 100).0, [0, 0, 0, 255]);
        // Nothing to take away: nothing happens.
        assert_eq!(d.apply("background", &json!({ "full": null, "strip": null })).0, Applied::Nothing);
    }

    #[test]
    fn an_image_that_arrives_after_its_view_redraws_the_tiles_that_wait_for_it() {
        let mut d = deck();
        let mut t = tile("k0", "keys", 0, 0, "button");
        t["icon"] = json!({ "id": "late", "w": 8, "h": 8, "frames": 1 });
        let (_, first) = d.apply("deck-view", &view(1, vec![t, tile("k1", "keys", 1, 0, "button")]));
        let Draw::Key { image: before, .. } = &first[0] else { panic!() };
        let before = before.clone();
        d.add_assets(&[("late".into(), png_with_corner([255, 0, 0, 255], [0, 0, 255, 255]))]);
        let again = d.redraw_for(&["late".to_owned()]);
        assert_eq!(again.len(), 1, "only the tile that names the image");
        let Draw::Key { index: 0, image } = &again[0] else { panic!() };
        assert_ne!(image.as_raw(), before.as_raw());
        assert!(d.redraw_for(&["other".to_owned()]).is_empty());
    }

    #[test]
    fn an_icon_names_an_image_that_arrives_as_an_asset() {
        let mut d = deck();
        // Two colours: a picture keeps its own colours (a one-colour glyph is re-inked).
        d.add_assets(&[("img1".into(), png_with_corner([255, 0, 0, 255], [0, 0, 255, 255]))]);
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
        assert_eq!(image.get_pixel(60, 60).0, [0, 0, 0, 255], "plain: black, no plate");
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

    #[test]
    fn the_bundled_font_draws_titles_and_another_model_changes_the_grid() {
        let font = render::FontRef::try_from_slice(include_bytes!("../assets/DejaVuSans.ttf")).unwrap();
        let mut with = Deck::new(MODELS[0], Look::dark(), Some(font));
        let mut without = deck();
        let v = view(1, vec![tile("Mute", "keys", 0, 0, "button")]);
        let (_, a) = with.apply("deck-view", &v);
        let (_, b) = without.apply("deck-view", &v);
        assert_ne!(a, b, "the title is drawn");
        // A model with 3 × 2 keys and no dials: key 3 is the second row's first, there are no dials.
        let small = Spec { model: "small", key_cols: 3, key_rows: 2, dials: 0, key_px: 72, section_px: (0, 0), screen_px: (0, 0) };
        let mut d = Deck::new(small, Look::dark(), None);
        let (_, draws) = d.apply("deck-view", &view(1, vec![tile("k", "keys", 0, 1, "button"), tile("x", "keys", 3, 0, "button"), tile("s", "dials", 0, 0, "dial_slot")]));
        assert_eq!(draws.len(), 1);
        assert!(matches!(&draws[0], Draw::Key { index: 3, image } if image.dimensions() == (72, 72)));
        assert_eq!(d.key_down(3), Some(json!({ "intent": "press", "tile": "k" })));
        assert_eq!(d.dial_press(0), None);
    }
}

//! What a deck device shows and does, as plain data (no USB, no process): the host's deck view
//! in, bitmaps for the device out; the device's input in, host intents out.
//!
//! Keys are a grid (index = row * cols + col), the dials sit under them, and each dial has one
//! section of the display strip above it; how many of each is the model's [`Spec`]. Tiles carry their `region`
//! (`keys` / `dials`) and their position inside it, as `knobdeck_core::deck_view::region_tiles` makes them.

use std::collections::HashMap;

use knobdeck_sdk::render::{self, CarouselItem, DialArt, KeyArt, Look, Placed};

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
    /// An animated icon: its frame count, frames per atlas row and each frame's delay in ms.
    pub frames: u32,
    pub cols: u32,
    pub delays: Vec<u32>,
    pub error: bool,
    /// A slider-like value 0..=1, from the tile's bar.
    pub value: Option<f32>,
    /// A dial slot's number as text (`42%`), from its current action.
    pub text: Option<String>,
    /// A dial slot's layout (`single`, `stack`, `wheel`, `trigger`).
    pub layout: String,
    /// Every action of a dial slot, in role order (a trigger's empty places are None). Which one is in
    /// front, and what is beside it, is this device's own state: see `Deck::sel`.
    pub all: Vec<Option<Entry>>,
}

/// One action on a wheel's or trigger's display, with its own icon.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Entry {
    /// What the host is told to run.
    pub id: String,
    pub error: bool,
    pub title: String,
    pub icon: Option<(String, u32, u32)>,
    pub picture: bool,
    /// The bar 0..=1 and the number as text (`42%`), when the action has a range.
    pub value: Option<f32>,
    pub text: Option<String>,
}

/// A host bar (`value`, `min`, `max`) as 0..=1.
fn bar(slider: &Value) -> Option<f32> {
    slider["value"].as_f64().map(|x| {
        let (min, max) = (slider["min"].as_f64().unwrap_or(0.0), slider["max"].as_f64().unwrap_or(100.0));
        if max > min { ((x - min) / (max - min)).clamp(0.0, 1.0) as f32 } else { 0.0 }
    })
}

/// An icon descriptor of the host: its image id and the size of one frame.
fn icon_desc(v: &Value) -> Option<(String, u32, u32)> {
    let i = v.as_object()?;
    Some((i.get("id")?.as_str()?.to_owned(), i.get("w")?.as_u64()? as u32, i.get("h")?.as_u64()? as u32))
}

/// A slide: the wheel turned and the actions move one place over `SLIDE_MS`.
#[derive(Debug, Clone)]
struct Slide {
    start: u64,
    /// 1 = to the next action (they move left), -1 = to the one before.
    dir: i32,
    from: Vec<Option<Entry>>,
}

const SLIDE_MS: u64 = 200;

impl Tile {
    fn from_json(v: &Value) -> Option<Tile> {
        let icon = v["icon"].as_object().and_then(|i| Some((i.get("id")?.as_str()?.to_owned(), i.get("w")?.as_u64()? as u32, i.get("h")?.as_u64()? as u32)));
        let picture = v["icon"]["image"].as_bool().unwrap_or(false);
        let frames = v["icon"]["frames"].as_u64().unwrap_or(1).max(1) as u32;
        let cols = v["icon"]["cols"].as_u64().unwrap_or(1).max(1) as u32;
        let delays: Vec<u32> = v["icon"]["delays_ms"].as_array().map(|a| a.iter().filter_map(Value::as_u64).map(|d| d as u32).collect()).unwrap_or_default();
        let slider = &v["slider"];
        let value = bar(slider);
        Some(Tile {
            id: v["id"].as_str()?.to_owned(),
            region: v["region"].as_str().unwrap_or("").to_owned(),
            col: v["col"].as_u64().unwrap_or(0) as usize,
            row: v["row"].as_u64().unwrap_or(0) as usize,
            kind: v["kind"].as_str().unwrap_or("empty").to_owned(),
            title: v["title"].as_str().unwrap_or("").to_owned(),
            icon,
            picture,
            frames,
            cols,
            delays,
            error: v["error"].is_string(),
            value,
            text: v["value_text"].as_str().map(str::to_owned),
            layout: v["dial"]["layout"].as_str().unwrap_or("").to_owned(),
            all: v["dial"]["all"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|e| {
                            e.is_object().then(|| Entry {
                                id: e["id"].as_str().unwrap_or_default().to_owned(),
                                error: e["error"].is_string(),
                                title: e["title"].as_str().unwrap_or_default().to_owned(),
                                icon: icon_desc(&e["icon"]),
                                picture: e["icon"]["image"].as_bool().unwrap_or(false),
                                value: bar(&e["slider"]),
                                text: e["value_text"].as_str().map(str::to_owned),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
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
    /// Time in ms since the deck began (the animations' clock) and the frame each animated tile shows.
    clock: u64,
    shown: HashMap<String, usize>,
    /// Wheels that are sliding now, by tile id.
    slides: HashMap<String, Slide>,
    /// Which action of each dial slot is in front (a wheel's selection, a stack's current dial), by
    /// tile id. The device's own: turning a wheel or switching a stack never reaches the host, which
    /// is only told which action to run.
    sel: HashMap<String, usize>,
    /// Icon images already reported missing.
    missing: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// What a dial did: nothing, a question for the host (an action to run), or only the device's own
/// state changing (draw these).
#[derive(Debug)]
pub enum Turn {
    Nothing,
    Ask(Value),
    Redraw(Vec<Draw>),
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
        Deck { tiles: HashMap::new(), images: HashMap::new(), rev: 0, held: None, spec, look, font, bg_full: None, bg_strip: None, screen: None, clock: 0, shown: HashMap::new(), slides: HashMap::new(), sel: HashMap::new(), missing: Default::default() }
    }

    /// `assets` event: images the tiles name.
    pub fn add_assets(&mut self, assets: &[(String, Vec<u8>)]) {
        for (id, bytes) in assets {
            // PNG (icons) or JPEG (backgrounds).
            if let Ok(img) = render::image::load_from_memory(bytes) {
                self.images.insert(id.clone(), img.to_rgba8());
                self.missing.lock().unwrap().remove(id);
            } else {
                knobdeck_sdk::log(format!("image {id}: not an image this plugin reads"));
            }
        }
    }

    /// Redraw the tiles whose icon is one of `ids`: images can arrive after the view that names
    /// them was drawn (the host sends them first, but the device is busy opening its view).
    pub fn redraw_for(&self, ids: &[String]) -> Vec<Draw> {
        let waiting = self.tiles.values().any(|t| t.icon.as_ref().is_some_and(|(id, _, _)| ids.contains(id)));
        if self.screen.is_some() {
            return if waiting { vec![Draw::Screen { image: self.composite() }] } else { Vec::new() };
        }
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
        // With a background the whole screen is one picture, made in layers and sent whole.
        if self.screen.is_some() && !draws.is_empty() {
            return (Applied::Draw(1), vec![Draw::Screen { image: self.composite() }]);
        }
        (Applied::Draw(draws.len()), draws)
    }

    /// Whether the deck is drawn as one screen picture (it has a background).
    pub fn layered(&self) -> bool {
        self.screen.is_some()
    }

    /// The finished screen, in layers: the background on the whole display, the strip's own
    /// background in its place (both already in `screen`), then every key and strip section
    /// (icon and text) on top. Nothing is cut at a key's edge, so nothing can end up mismatched.
    fn composite(&self) -> render::RgbaImage {
        use render::image::imageops;
        let (sw, sh) = self.spec.screen_px;
        let mut c = self.screen.clone().unwrap_or_else(|| render::image::ImageBuffer::from_pixel(sw, sh, render::image::Rgba(self.look.empty)));
        for t in self.tiles.values() {
            match self.draw(t) {
                Some(Draw::Key { index, image }) => {
                    if let Some((x, y, _, _)) = self.spec.key_rect(index) {
                        imageops::replace(&mut c, &image, i64::from(x), i64::from(y));
                    }
                }
                Some(Draw::Section { index, image }) => {
                    if let Some((x, y, _, _)) = self.spec.section_rect(index) {
                        imageops::replace(&mut c, &image, i64::from(x), i64::from(y));
                    }
                }
                _ => {}
            }
        }
        c
    }

    /// Which frame of its icon a tile shows now (0 for a still).
    fn frame_of(&self, t: &Tile) -> usize {
        if t.frames <= 1 {
            return 0;
        }
        let delay = |i: usize| u64::from(t.delays.get(i).copied().unwrap_or(100).max(20));
        let total: u64 = (0..t.frames as usize).map(delay).sum();
        let mut at = self.clock % total.max(1);
        for i in 0..t.frames as usize {
            if at < delay(i) {
                return i;
            }
            at -= delay(i);
        }
        0
    }

    /// Whether any tile on the deck is animated.
    pub fn animates(&self) -> bool {
        !self.slides.is_empty() || self.tiles.values().any(|t| self.animated(t))
    }

    /// The animation clock, in ms: set before an event is applied so a slide starts at its time.
    pub fn set_clock(&mut self, ms: u64) {
        self.clock = ms;
    }

    /// A tile that plays: several frames, and the image that holds them has arrived.
    fn animated(&self, t: &Tile) -> bool {
        t.frames > 1 && t.icon.as_ref().is_some_and(|(id, _, _)| self.images.contains_key(id))
    }

    /// The clock moved to `ms` since the deck began: redraw the animated tiles whose frame changed.
    pub fn tick(&mut self, ms: u64) -> Vec<Draw> {
        self.clock = ms;
        let changed: Vec<String> = self
            .tiles
            .values()
            .filter(|t| self.animated(t))
            .filter(|t| self.shown.get(&t.id) != Some(&self.frame_of(t)))
            .map(|t| t.id.clone())
            .collect();
        // Sliding wheels redraw at every tick until they arrive.
        let sliding: Vec<String> = self.slides.keys().cloned().collect();
        let mut changed = changed;
        for id in &sliding {
            if !changed.contains(id) {
                changed.push(id.clone());
            }
        }
        self.slides.retain(|_, s| ms.saturating_sub(s.start) < SLIDE_MS);
        // (a slide that ended is drawn once more, at its end, below: its tile is in `changed`)
        if changed.is_empty() {
            return Vec::new();
        }
        for id in &changed {
            if let Some(t) = self.tiles.get(id) {
                let f = self.frame_of(t);
                self.shown.insert(id.clone(), f);
            }
        }
        if self.screen.is_some() {
            return vec![Draw::Screen { image: self.composite() }];
        }
        changed.iter().filter_map(|id| self.tiles.get(id)).filter_map(|t| self.draw(t)).collect()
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
        // With a background: the whole screen as one picture. Without one any more: black, then the
        // keys and sections one by one again.
        if self.screen.is_some() {
            return (Applied::Draw(1), vec![Draw::Screen { image: self.composite() }]);
        }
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
        let frame = self.frame_of(t) as u32;
        let (id, w, h) = t.icon.as_ref()?;
        let Some(atlas) = self.images.get(id) else {
            // Said once per image, not at every redraw.
            if self.missing.lock().unwrap().insert(id.clone()) {
                knobdeck_sdk::log(format!("tile {}: its icon image {id} has not arrived", t.id));
            }
            return None;
        };
        let (w, h) = ((*w).min(atlas.width()).max(1), (*h).min(atlas.height()).max(1));
        // Frames sit side by side, `cols` to a row.
        let (x, y) = ((frame % t.cols) * w, (frame / t.cols) * h);
        if x + w > atlas.width() || y + h > atlas.height() {
            return Some(render::image::imageops::crop_imm(atlas, 0, 0, w, h).to_image());
        }
        Some(render::image::imageops::crop_imm(atlas, x, y, w, h).to_image())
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
            "dials" if t.col < self.spec.dials && self.window(t, self.pos(t)).len() == 3 => {
                // A wheel or a trigger: its actions in a row, the middle one bigger.
                let (w, h) = self.spec.section_px;
                let base = self.under(self.spec.section_rect(t.col));
                Some(Draw::Section { index: t.col, image: self.carousel(t, w, h, base.as_ref()) })
            }
            "dials" if t.col < self.spec.dials => {
                // A single or a stack: the action in front (the host's own tile for a dial action placed directly).
                let cur = self.front(t);
                let entry_icon = cur.and_then(|e| self.entry_icon(e));
                let position = (t.layout == "stack" && t.all.len() > 1).then(|| (self.pos(t), t.all.len()));
                let art = match cur {
                    Some(e) => DialArt { title: &e.title, icon: entry_icon.as_ref(), picture: e.picture, value: e.value, text: e.text.as_deref(), position, error: e.error },
                    None => DialArt { title: &t.title, icon: icon.as_ref(), picture: t.picture, value: t.value, text: t.text.as_deref(), position: None, error: t.error },
                };
                let (w, h) = self.spec.section_px;
                let base = self.under(self.spec.section_rect(t.col));
                Some(Draw::Section { index: t.col, image: render::render_dial_on(&art, w, h, &self.look, self.font.as_ref(), base.as_ref()) })
            }
            _ => None,
        }
    }

    /// The first frame of an icon image (frames sit side by side).
    fn entry_icon(&self, e: &Entry) -> Option<render::RgbaImage> {
        let (id, w, h) = e.icon.as_ref()?;
        let atlas = self.images.get(id)?;
        let (w, h) = ((*w).min(atlas.width()).max(1), (*h).min(atlas.height()).max(1));
        Some(render::image::imageops::crop_imm(atlas, 0, 0, w, h).to_image())
    }

    /// A wheel's or a trigger's section: the actions before, at and after the one a press runs, or
    /// mid-slide the ones moving over.
    fn carousel(&self, t: &Tile, w: u32, h: u32, base: Option<&render::RgbaImage>) -> render::RgbaImage {
        // (offset, entry) pairs: static, or the union of the old and the new places while sliding.
        let mut placed: Vec<(f32, &Entry)> = Vec::new();
        let window = self.window(t, self.pos(t));
        match self.slides.get(&t.id).filter(|s| self.clock.saturating_sub(s.start) < SLIDE_MS) {
            Some(s) => {
                let p = self.clock.saturating_sub(s.start) as f32 / SLIDE_MS as f32;
                // Eased at both ends, so the action leaves the back and settles in front.
                let p = p * p * (3.0 - 2.0 * p);
                let (list, first): (Vec<&Option<Entry>>, f32) = if s.dir > 0 {
                    (vec![&s.from[0], &s.from[1], &s.from[2], &window[2]], -1.0)
                } else {
                    (vec![&window[0], &s.from[0], &s.from[1], &s.from[2]], -2.0)
                };
                for (i, e) in list.into_iter().enumerate() {
                    if let Some(e) = e {
                        // Turning to the next: everything moves left by `p` places; to the one before: right.
                        placed.push((first + i as f32 - p * s.dir as f32, e));
                    }
                }
            }
            None => {
                for (i, e) in window.iter().enumerate() {
                    if let Some(e) = e {
                        placed.push((i as f32 - 1.0, e));
                    }
                }
            }
        }
        let icons: Vec<Option<render::RgbaImage>> = placed.iter().map(|(_, e)| self.entry_icon(e)).collect();
        let items: Vec<Placed<'_>> = placed
            .iter()
            .zip(&icons)
            .map(|((offset, e), icon)| Placed { offset: *offset, item: CarouselItem { title: &e.title, icon: icon.as_ref(), picture: e.picture } })
            .collect();
        render::render_carousel_on(&items, w, h, &self.look, self.font.as_ref(), base)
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

    /// Which action of dial slot `t` is in front.
    fn pos(&self, t: &Tile) -> usize {
        let n = t.all.len();
        if n == 0 { 0 } else { self.sel.get(&t.id).copied().unwrap_or(0) % n }
    }

    /// The action in front of a single or a stack (None: nothing there, or not a slot).
    fn front<'a>(&self, t: &'a Tile) -> Option<&'a Entry> {
        match t.layout.as_str() {
            "single" => t.all.first(),
            "stack" => t.all.get(self.pos(t)),
            _ => None,
        }
        .and_then(Option::as_ref)
    }

    /// A wheel's or a trigger's three places for the selection `pos`: the one before, the one in front
    /// and the one after (wrapping; with one action the other places are empty), or left / press /
    /// right. Empty for a single or a stack.
    fn window(&self, t: &Tile, pos: usize) -> Vec<Option<Entry>> {
        let n = t.all.len();
        match t.layout.as_str() {
            "wheel" if n >= 1 => vec![
                if n >= 2 { t.all[(pos + n - 1) % n].clone() } else { None },
                t.all[pos % n].clone(),
                if n >= 2 { t.all[(pos + 1) % n].clone() } else { None },
            ],
            "trigger" => (0..3).map(|i| t.all.get(i).cloned().flatten()).collect(),
            _ => Vec::new(),
        }
    }

    /// The intent that runs `item` of slot `t`.
    fn run(t: &Tile, item: Option<&Entry>, trigger: &str, ticks: i32) -> Turn {
        match item {
            Some(e) => Turn::Ask(json!({ "intent": "dial_item", "tile": t.id, "item": e.id, "trigger": trigger, "ticks": ticks })),
            None => Turn::Nothing,
        }
    }

    /// Dial `index` turned `ticks` (positive = clockwise). On a wheel it only moves what is in front
    /// (and slides); nothing is asked of the host. Elsewhere it runs an action.
    pub fn dial_turn(&mut self, index: usize, ticks: i32) -> Turn {
        let Some(t) = self.dial_tile(index).filter(|t| t.kind != "empty").cloned() else { return Turn::Nothing };
        if ticks == 0 {
            return Turn::Nothing;
        }
        let side = if ticks < 0 { "left" } else { "right" };
        let n = t.all.len();
        match t.layout.as_str() {
            "wheel" => {
                if n < 2 {
                    return Turn::Nothing;
                }
                let pos = self.pos(&t);
                let next = (pos as i64 + i64::from(ticks)).rem_euclid(n as i64) as usize;
                if next == pos {
                    return Turn::Nothing;
                }
                self.sel.insert(t.id.clone(), next);
                // It slides from the place before the last step: one turn of the dial, one place over.
                if self.screen.is_none() {
                    let dir = if ticks > 0 { 1 } else { -1 };
                    let before = (next as i64 - i64::from(dir)).rem_euclid(n as i64) as usize;
                    self.slides.insert(t.id.clone(), Slide { start: self.clock, dir, from: self.window(&t, before) });
                }
                Turn::Redraw(self.redraw(&t))
            }
            "trigger" => Self::run(&t, t.all.get(if ticks < 0 { 0 } else { 2 }).and_then(Option::as_ref), "press", 1),
            "stack" | "single" => Self::run(&t, self.front(&t), side, ticks.abs()),
            // A dial action placed on a dial directly.
            _ => Turn::Ask(json!({ "intent": "dial_turn", "tile": t.id, "ticks": ticks })),
        }
    }

    /// Dial `index` pressed, or its strip section tapped (the same thing). On a stack it switches to the
    /// next dial (nothing is asked of the host); elsewhere it runs an action.
    pub fn dial_press(&mut self, index: usize) -> Turn {
        let Some(t) = self.dial_tile(index).filter(|t| t.kind != "empty").cloned() else { return Turn::Nothing };
        match t.layout.as_str() {
            "stack" => {
                let n = t.all.len();
                if n < 2 {
                    return Turn::Nothing;
                }
                self.sel.insert(t.id.clone(), (self.pos(&t) + 1) % n);
                Turn::Redraw(self.redraw(&t))
            }
            "wheel" => Self::run(&t, t.all.get(self.pos(&t)).and_then(Option::as_ref), "press", 1),
            "trigger" => Self::run(&t, t.all.get(1).and_then(Option::as_ref), "press", 1),
            "single" => Self::run(&t, self.front(&t), "press", 1),
            _ => Turn::Ask(json!({ "intent": "press", "tile": t.id })),
        }
    }

    /// What to put on the device after `t`'s dial changed what is in front.
    fn redraw(&self, t: &Tile) -> Vec<Draw> {
        if self.screen.is_some() {
            return vec![Draw::Screen { image: self.composite() }];
        }
        self.draw(t).into_iter().collect()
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

    fn jpeg(c: [u8; 4], w: u32, h: u32) -> Vec<u8> {
        use render::image::{ImageBuffer, ImageFormat, Rgba};
        let mut out = std::io::Cursor::new(Vec::new());
        render::image::DynamicImage::ImageRgba8(ImageBuffer::from_pixel(w, h, Rgba(c))).to_rgb8().write_to(&mut out, ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    fn near(p: [u8; 4], c: [u8; 3]) -> bool {
        (0..3).all(|i| (i32::from(p[i]) - i32::from(c[i])).abs() < 12)
    }

    #[test]
    fn a_background_makes_the_screen_one_picture_in_layers() {
        let mut d = deck();
        // The dial shows a value (a bar needs no font).
        let mut s0 = tile("s0", "dials", 0, 0, "dial_slot");
        s0["slider"] = json!({ "value": 60, "min": 0, "max": 100 });
        d.apply("deck-view", &view(1, vec![tile("k1", "keys", 1, 0, "empty"), s0]));
        assert!(!d.layered());
        // A big picture for the screen (it is cut down to 800 x 480) and another for the strip only.
        d.add_assets(&[("full".into(), jpeg([20, 120, 220, 255], 1600, 960)), ("strip".into(), jpeg([200, 40, 40, 255], 400, 50))]);
        let (applied, draws) = d.apply("background", &json!({ "full": { "id": "full" }, "strip": { "id": "strip" } }));
        assert_eq!(applied, Applied::Draw(1), "one picture, not a piece per key");
        let Draw::Screen { image } = &draws[0] else { panic!("the whole screen") };
        assert_eq!(image.dimensions(), (800, 480));
        assert!(d.layered());
        // Layer 1: the background on the whole display, under the keys' places too.
        assert!(near(image.get_pixel(400, 100).0, [20, 120, 220]));
        let (kx, ky, _, _) = crate::spec::MODELS[0].key_rect(1).unwrap();
        assert!(near(image.get_pixel(kx + 60, ky + 60).0, [20, 120, 220]), "an empty key is the background, with no seam");
        // Layer 2: the strip's own background, in the strip only.
        assert!(near(image.get_pixel(400, 470).0, [200, 40, 40]));
        assert!(near(image.get_pixel(400, 375).0, [20, 120, 220]), "just above the strip: still the screen's");
        // Layer 3: the dial's title and the like on top (the section is no longer just the background).
        let (sx, sy, sw, sh) = crate::spec::MODELS[0].section_rect(0).unwrap();
        let drawn = (0..sw).step_by(4).any(|x| (0..sh).step_by(4).any(|y| !near(image.get_pixel(sx + x, sy + y).0, [200, 40, 40])));
        assert!(drawn, "the section's content is on top");
        // A later change draws one whole screen again.
        let (a, draws) = d.apply("deck-tiles", &json!({ "rev": 2, "base": 1, "tiles": [tile("k1", "keys", 1, 0, "button")] }));
        assert!(matches!((a, draws.as_slice()), (Applied::Draw(1), [Draw::Screen { .. }])));
        // Taking the backgrounds away: black, then the pieces one by one again.
        let (_, draws) = d.apply("background", &json!({ "full": null, "strip": null }));
        let Draw::Screen { image } = &draws[0] else { panic!() };
        assert_eq!(image.get_pixel(400, 100).0, [0, 0, 0, 255]);
        assert!(draws.len() > 1 && !d.layered());
        // Nothing to take away: nothing happens.
        assert_eq!(d.apply("background", &json!({ "full": null, "strip": null })).0, Applied::Nothing);
    }

    fn colour_png(c: [u8; 3]) -> Vec<u8> {
        use render::image::{ImageBuffer, ImageFormat, Rgba};
        let mut img = ImageBuffer::from_pixel(16, 16, Rgba([c[0], c[1], c[2], 255]));
        img.put_pixel(0, 0, Rgba([0, 0, 0, 255])); // two colours: a picture, not a glyph
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// What the host asks for a dial: `None` for nothing, and a panic if the device only redrew.
    fn ask(t: Turn) -> Option<Value> {
        match t {
            Turn::Ask(v) => Some(v),
            Turn::Nothing => None,
            Turn::Redraw(_) => panic!("it only redrew"),
        }
    }

    fn redrawn(t: Turn) -> Vec<Draw> {
        match t {
            Turn::Redraw(d) => d,
            other => panic!("expected a redraw, got {other:?}"),
        }
    }

    fn slot_item(id: &str) -> Value {
        json!({ "id": id, "title": id, "icon": { "id": id, "w": 16, "h": 16, "frames": 1, "image": true } })
    }

    /// A dial slot the host sent with `ids` as its actions (the order of its cells).
    fn slot_tile(id: &str, layout: &str, ids: &[&str]) -> Value {
        let mut t = tile(id, "dials", 0, 0, "dial_slot");
        t["dial"] = json!({ "layout": layout, "all": ids.iter().map(|i| slot_item(i)).collect::<Vec<_>>() });
        t
    }

    fn wheel_tile(ids: [&str; 3]) -> Value {
        slot_tile("w", "wheel", &ids)
    }

    #[test]
    fn a_wheel_shows_three_actions_with_their_own_icons_and_slides_when_the_dial_turns() {
        let mut d = deck();
        d.add_assets(&[("red".into(), colour_png([220, 0, 0])), ("green".into(), colour_png([0, 220, 0])), ("blue".into(), colour_png([0, 0, 220]))]);
        let (_, draws) = d.apply("deck-view", &view(1, vec![wheel_tile(["red", "green", "blue"])]));
        let Draw::Section { image, .. } = &draws[0] else { panic!() };
        // The first action (red) in the middle and bigger, the one before it (blue, wrapping) on the left, the next (green) on the right.
        assert!(image.get_pixel(100, 40)[0] > 150, "red in the middle");
        assert!(image.get_pixel(38, 40)[2] > 80, "blue on the left");
        assert!(image.get_pixel(162, 40)[1] > 80, "green on the right");
        // The dial turns one place: the device moves what is in front by itself and slides, with no word to the host.
        d.set_clock(1000);
        let first = redrawn(d.dial_turn(0, 1));
        assert!(d.animates(), "it slides");
        let Draw::Section { image: first, .. } = &first[0] else { panic!() };
        assert!(first.get_pixel(100, 40)[0] > 150, "the first frame is where it was: still red in the middle");
        let mid = d.tick(1100);
        let Draw::Section { image: halfway, .. } = &mid[0] else { panic!() };
        assert_ne!(halfway.as_raw(), first.as_raw(), "a frame in between");
        let end = d.tick(1200);
        let Draw::Section { image: last, .. } = &end[0] else { panic!() };
        assert!(last.get_pixel(100, 40)[1] > 150, "green is in the middle when it arrives");
        assert!(!d.animates(), "and it stops");
    }

    #[test]
    fn turning_a_wheel_back_slides_the_other_way_and_what_is_in_front_survives_the_host_resending_the_view() {
        let mut d = deck();
        d.add_assets(&[("red".into(), colour_png([220, 0, 0])), ("green".into(), colour_png([0, 220, 0])), ("blue".into(), colour_png([0, 0, 220]))]);
        d.apply("deck-view", &view(1, vec![wheel_tile(["red", "green", "blue"])]));
        d.set_clock(1000);
        redrawn(d.dial_turn(0, -1));
        let end = d.tick(1200);
        let Draw::Section { image, .. } = &end[0] else { panic!() };
        assert!(image.get_pixel(100, 40)[2] > 150, "blue (the one before red) is in front");
        // The host sends the view again (a title changed somewhere): the device keeps its place.
        let (_, draws) = d.apply("deck-view", &view(2, vec![wheel_tile(["red", "green", "blue"])]));
        let Draw::Section { image, .. } = &draws[0] else { panic!() };
        assert!(image.get_pixel(100, 40)[2] > 150, "still blue in front");
        // A wheel of one has nothing to turn to.
        d.apply("deck-view", &view(3, vec![slot_tile("w", "wheel", &["red"])]));
        assert!(matches!(d.dial_turn(0, 1), Turn::Nothing));
    }

    #[test]
    fn an_animated_icon_shows_the_frame_its_time_says_and_redraws_only_when_it_changes() {
        use render::image::{ImageBuffer, ImageFormat, Rgba};
        // Three frames side by side, 8 px each: red, green, blue, with delays 100, 100 and 200 ms.
        let mut atlas = ImageBuffer::from_pixel(24, 8, Rgba([0, 0, 0, 255]));
        for (i, c) in [[255u8, 0, 0], [0, 255, 0], [0, 0, 255]].iter().enumerate() {
            for x in 0..8 {
                for y in 0..8 {
                    atlas.put_pixel(i as u32 * 8 + x, y, Rgba([c[0], c[1], c[2], 255]));
                }
            }
        }
        let mut png = std::io::Cursor::new(Vec::new());
        atlas.write_to(&mut png, ImageFormat::Png).unwrap();
        let mut d = deck();
        d.add_assets(&[("gif".into(), png.into_inner())]);
        let mut t = tile("k0", "keys", 0, 0, "button");
        t["icon"] = json!({ "id": "gif", "w": 8, "h": 8, "frames": 3, "cols": 3, "delays_ms": [100, 100, 200], "image": true });
        let (_, draws) = d.apply("deck-view", &view(1, vec![t]));
        assert!(d.animates());
        let Draw::Key { image, .. } = &draws[0] else { panic!() };
        assert_eq!(image.get_pixel(60, 60).0, [255, 0, 0, 255], "frame 0 first");
        assert_eq!(d.tick(0).len(), 1, "the first tick records the frame it shows");
        assert!(d.tick(50).is_empty(), "still frame 0: nothing to send");
        let Draw::Key { image, .. } = &d.tick(120)[0] else { panic!() };
        assert_eq!(image.get_pixel(60, 60).0, [0, 255, 0, 255]);
        let Draw::Key { image, .. } = &d.tick(250)[0] else { panic!() };
        assert_eq!(image.get_pixel(60, 60).0, [0, 0, 255, 255]);
        let Draw::Key { image, .. } = &d.tick(405)[0] else { panic!() };
        assert_eq!(image.get_pixel(60, 60).0, [255, 0, 0, 255], "and it loops");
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
    fn a_dial_asks_the_host_only_to_run_an_action_and_a_wheel_or_stack_switching_is_its_own() {
        let ran = |tile: &str, item: &str, trigger: &str, ticks: i32| Some(json!({ "intent": "dial_item", "tile": tile, "item": item, "trigger": trigger, "ticks": ticks }));
        let mut d = deck();
        let at = |i: usize, mut t: Value| {
            t["col"] = json!(i);
            t
        };
        d.apply("deck-view", &view(1, vec![at(0, slot_tile("single", "single", &["vol"])), at(1, slot_tile("stack", "stack", &["a", "b"])), at(2, slot_tile("wheel", "wheel", &["x", "y", "z"])), at(3, slot_tile("trig", "trigger", &["l", "p", "r"]))]));
        // A single: left, right and press run its action.
        assert_eq!(ask(d.dial_turn(0, -3)), ran("single", "vol", "left", 3));
        assert_eq!(ask(d.dial_press(0)), ran("single", "vol", "press", 1));
        // A stack: a turn runs the dial in front, a press switches to the next dial and the host hears nothing.
        assert_eq!(ask(d.dial_turn(1, 2)), ran("stack", "a", "right", 2));
        assert!(!redrawn(d.dial_press(1)).is_empty());
        assert_eq!(ask(d.dial_turn(1, 1)), ran("stack", "b", "right", 1), "the next dial is in front now");
        redrawn(d.dial_press(1));
        assert_eq!(ask(d.dial_turn(1, 1)), ran("stack", "a", "right", 1), "and it wraps");
        // A wheel: a turn never reaches the host; a press runs the action in front.
        redrawn(d.dial_turn(2, 1));
        assert_eq!(ask(d.dial_press(2)), ran("wheel", "y", "press", 1));
        redrawn(d.dial_turn(2, -2));
        assert_eq!(ask(d.dial_press(2)), ran("wheel", "z", "press", 1), "wraps backwards");
        // A trigger: left press right.
        assert_eq!(ask(d.dial_turn(3, -1)), ran("trig", "l", "press", 1));
        assert_eq!(ask(d.dial_turn(3, 4)), ran("trig", "r", "press", 1));
        assert_eq!(ask(d.dial_press(3)), ran("trig", "p", "press", 1));
        assert_eq!(ask(d.dial_turn(0, 0)), None);
        assert_eq!(ask(d.dial_turn(7, 1)), None, "no dial there");
    }

    #[test]
    fn a_dial_action_placed_on_a_dial_directly_and_an_empty_dial() {
        let mut d = deck();
        d.apply("deck-view", &view(1, vec![tile("s0", "dials", 0, 0, "dial"), tile("s1", "dials", 1, 0, "empty")]));
        assert_eq!(ask(d.dial_turn(0, -3)), Some(json!({ "intent": "dial_turn", "tile": "s0", "ticks": -3 })));
        assert_eq!(ask(d.dial_press(0)), Some(json!({ "intent": "press", "tile": "s0" })));
        assert_eq!(ask(d.dial_turn(1, 1)), None, "an empty dial");
        assert_eq!(ask(d.dial_press(3)), None);
    }

    #[test]
    fn a_dial_shows_its_value_and_position() {
        let mut d = deck();
        let mut t = tile("s0", "dials", 0, 0, "dial_slot");
        t["slider"] = json!({ "value": 50.0, "min": 0.0, "max": 100.0 });
        t["dial"] = json!({ "layout": "stack", "all": [slot_item("a"), slot_item("b"), slot_item("c")] });
        let (_, with) = d.apply("deck-view", &view(1, vec![t]));
        let (_, without) = d.apply("deck-view", &view(2, vec![tile("s0", "dials", 0, 0, "dial_slot")]));
        assert_ne!(with, without);
    }

    #[test]
    fn a_dial_items_bar_and_number_change_its_picture() {
        let font = render::FontRef::try_from_slice(include_bytes!("../assets/DejaVuSans.ttf")).unwrap();
        let mut d = Deck::new(MODELS[0], Look::dark(), Some(font));
        let mut plain = slot_item("a");
        let mut ranged = slot_item("a");
        ranged["slider"] = json!({ "value": 30.0, "min": 0.0, "max": 100.0 });
        ranged["value_text"] = json!("30%");
        let mut t = tile("s0", "dials", 0, 0, "dial_slot");
        t["dial"] = json!({ "layout": "single", "all": [plain.take()] });
        let (_, a) = d.apply("deck-view", &view(1, vec![t.clone()]));
        t["dial"] = json!({ "layout": "single", "all": [ranged.clone()] });
        let (_, b) = d.apply("deck-view", &view(2, vec![t.clone()]));
        assert_ne!(a, b, "the bar and the number are drawn");
        let mut moved = ranged;
        moved["slider"]["value"] = json!(60.0);
        moved["value_text"] = json!("60%");
        t["dial"] = json!({ "layout": "single", "all": [moved] });
        let (_, c) = d.apply("deck-view", &view(3, vec![t]));
        assert_ne!(b, c, "a new value redraws the section");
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
        assert_eq!(ask(d.dial_press(0)), None);
    }
}

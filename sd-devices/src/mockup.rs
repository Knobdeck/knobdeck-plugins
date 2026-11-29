//! The device itself, for the simulator: where the keys, the strip sections and the dials are on
//! the physical device (in device pixels, so a key is `key_px` wide), and an SVG of the body with
//! openings where the screens are. The simulator draws what the USB side sent at these places
//! (layer 1) and this body over it (layer 2). The shapes are approximate: they place things, they
//! are not a measured model of the hardware.

use crate::spec::Spec;
use serde_json::{json, Value};

const PAD: f32 = 60.0;
const KEY_GAP: f32 = 40.0;
const SCREEN_TO_DIAL: f32 = 40.0;
const DIAL_R: f32 = 46.0;

struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

struct Geometry {
    w: f32,
    h: f32,
    keys: Vec<Rect>,
    sections: Vec<Rect>,
    dials: Vec<(f32, f32)>,
}

fn geometry(spec: &Spec) -> Geometry {
    let key = spec.key_px as f32;
    let keys_w = spec.key_cols as f32 * key + (spec.key_cols as f32 - 1.0) * KEY_GAP;
    let keys_h = spec.key_rows as f32 * key + (spec.key_rows as f32 - 1.0) * KEY_GAP;
    let (sw, sh) = (spec.section_px.0 as f32, spec.section_px.1 as f32);
    let strip_w = if spec.dials > 0 { spec.dials as f32 * sw } else { 0.0 };
    let content_w = keys_w.max(strip_w);
    let kx = PAD + (content_w - keys_w) / 2.0;
    let keys = (0..spec.keys())
        .map(|i| Rect { x: kx + (i % spec.key_cols) as f32 * (key + KEY_GAP), y: PAD + (i / spec.key_cols) as f32 * (key + KEY_GAP), w: key, h: key })
        .collect();
    let strip_y = PAD + keys_h + 50.0;
    let sx = PAD + (content_w - strip_w) / 2.0;
    let sections: Vec<Rect> = (0..spec.dials).map(|i| Rect { x: sx + i as f32 * sw, y: strip_y, w: sw, h: sh }).collect();
    let dial_y = strip_y + sh + SCREEN_TO_DIAL + DIAL_R;
    let dials = sections.iter().map(|s| (s.x + s.w / 2.0, dial_y)).collect();
    let h = if spec.dials > 0 { dial_y + DIAL_R + PAD } else { PAD + keys_h + PAD };
    Geometry { w: content_w + 2.0 * PAD, h, keys, sections, dials }
}

fn rect_json(r: &Rect) -> Value {
    json!({ "x": r.x, "y": r.y, "w": r.w, "h": r.h })
}

/// Where everything is, for the page's layers and hit areas.
pub fn layout(spec: &Spec) -> Value {
    let g = geometry(spec);
    json!({
        "w": g.w, "h": g.h,
        "keys": g.keys.iter().map(rect_json).collect::<Vec<_>>(),
        "sections": g.sections.iter().map(rect_json).collect::<Vec<_>>(),
        "dials": g.dials.iter().map(|(x, y)| json!({ "x": x, "y": y, "r": DIAL_R })).collect::<Vec<_>>(),
    })
}

/// The body, with openings over the keys and the strip, and the dials.
pub fn svg(spec: &Spec) -> String {
    let g = geometry(spec);
    let mut s = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w} {h}\" width=\"{w}\" height=\"{h}\">\
<defs><linearGradient id=\"b\" x1=\"0\" y1=\"0\" x2=\"1\" y2=\"1\"><stop offset=\"0\" stop-color=\"#34363d\"/><stop offset=\".55\" stop-color=\"#1a1b1f\"/><stop offset=\"1\" stop-color=\"#101114\"/></linearGradient>\
<radialGradient id=\"k\" cx=\".35\" cy=\".3\" r=\".8\"><stop offset=\"0\" stop-color=\"#555862\"/><stop offset=\".7\" stop-color=\"#1d1e22\"/></radialGradient>\
<mask id=\"m\"><rect width=\"{w}\" height=\"{h}\" fill=\"#fff\"/>",
        w = g.w,
        h = g.h
    );
    for r in &g.keys {
        s.push_str(&format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"16\" fill=\"#000\"/>", r.x, r.y, r.w, r.h));
    }
    if let (Some(first), Some(last)) = (g.sections.first(), g.sections.last()) {
        s.push_str(&format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"#000\"/>", first.x, first.y, last.x + last.w - first.x, first.h));
    }
    s.push_str(&format!("</mask></defs><rect width=\"{}\" height=\"{}\" rx=\"60\" fill=\"url(#b)\" mask=\"url(#m)\"/>", g.w, g.h));
    // A fine edge around each opening.
    for r in &g.keys {
        s.push_str(&format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"16\" fill=\"none\" stroke=\"#07080a\" stroke-width=\"3\"/>", r.x, r.y, r.w, r.h));
    }
    if let (Some(first), Some(last)) = (g.sections.first(), g.sections.last()) {
        s.push_str(&format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"none\" stroke=\"#07080a\" stroke-width=\"3\"/>", first.x, first.y, last.x + last.w - first.x, first.h));
    }
    for (x, y) in &g.dials {
        s.push_str(&format!(
            "<circle cx=\"{x}\" cy=\"{y}\" r=\"{r}\" fill=\"url(#k)\" stroke=\"#07080a\" stroke-width=\"3\"/><circle cx=\"{x}\" cy=\"{y}\" r=\"{r2}\" fill=\"none\" stroke=\"#3a3d45\" stroke-width=\"2\"/><rect x=\"{nx}\" y=\"{ny}\" width=\"6\" height=\"16\" rx=\"3\" fill=\"#8b8f99\"/>",
            r = DIAL_R,
            r2 = DIAL_R - 8.0,
            nx = x - 3.0,
            ny = y - DIAL_R + 10.0
        ));
    }
    s.push_str("</svg>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::MODELS;

    #[test]
    fn the_layout_places_every_key_section_and_dial_at_device_pixels() {
        let l = layout(&MODELS[0]);
        assert_eq!(l["keys"].as_array().unwrap().len(), 8);
        assert_eq!(l["sections"].as_array().unwrap().len(), 4);
        assert_eq!(l["dials"].as_array().unwrap().len(), 4);
        assert_eq!(l["keys"][0]["w"], 120.0);
        assert_eq!(l["sections"][0]["w"], 200.0);
        assert_eq!(l["sections"][0]["h"], 100.0);
        // A dial sits centred under its section.
        assert_eq!(l["dials"][2]["x"].as_f64().unwrap(), l["sections"][2]["x"].as_f64().unwrap() + 100.0);
    }

    #[test]
    fn the_body_has_openings_and_a_model_without_dials_has_no_strip() {
        let s = svg(&MODELS[0]);
        assert!(s.starts_with("<svg") && s.matches("<circle").count() >= 4 && s.contains("<mask"));
        let mut m = MODELS[0];
        m.dials = 0;
        assert!(!svg(&m).contains("<circle") && layout(&m)["sections"].as_array().unwrap().is_empty());
    }
}

//! Where things are on the device, for the editor's canvas (`canvas.rs`): one screen (`Spec::screen_px`, 800 x 480 on the Stream Deck +) that shows
//! the keys (120 x 120 each, spanning the screen's full width) and, along its bottom, the strip
//! (one 200 x 100 section per dial, edge to edge), and the dials below the screen, each under its
//! section. All numbers are device pixels. The look is approximate: it places things, it is not a
//! measured model. (The simulator / fake USB device are a separate test tool, `knobdeck-dev-tools`.)

use crate::spec::Spec;

pub const PAD: f32 = 60.0;
const DIAL_GAP: f32 = 44.0;
pub const DIAL_R: f32 = 46.0;

#[derive(Clone, Copy)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub struct Geometry {
    pub w: f32,
    pub h: f32,
    /// The screen: keys and strip are drawn on it.
    pub screen: Rect,
    pub keys: Vec<Rect>,
    pub sections: Vec<Rect>,
    /// Dial centres.
    pub dials: Vec<(f32, f32)>,
}

pub fn geometry(spec: &Spec) -> Geometry {
    let key = spec.key_px as f32;
    // No shared screen (each key is its own display): the keys sit on a panel with a gap between them.
    let (sw, sh) = if spec.screen_px.0 > 0 {
        (spec.screen_px.0 as f32, spec.screen_px.1 as f32)
    } else {
        (spec.key_cols as f32 * (key + 24.0), spec.key_rows as f32 * (key + 24.0))
    };
    let (secw, sech) = (spec.section_px.0 as f32, spec.section_px.1 as f32);
    let strip_h = if spec.dials > 0 { sech } else { 0.0 };
    let screen = Rect { x: PAD, y: PAD, w: sw, h: sh };
    // Across: the first key's left edge is the screen's (and strip's) left edge, the last key's
    // right edge is its right edge, equal gaps between (stated for the device; the vertical
    // spacing below is a placeholder: the same gap between rows, centred above the strip).
    let gap = if spec.key_cols > 1 { (sw - spec.key_cols as f32 * key) / (spec.key_cols as f32 - 1.0) } else { 0.0 };
    let top = ((sh - strip_h) - (spec.key_rows as f32 * key + (spec.key_rows as f32 - 1.0) * gap)) / 2.0;
    let keys = (0..spec.keys())
        .map(|i| {
            let (c, r) = ((i % spec.key_cols) as f32, (i / spec.key_cols) as f32);
            Rect { x: PAD + c * (key + gap), y: PAD + top.max(0.0) + r * (key + gap), w: key, h: key }
        })
        .collect();
    let sections: Vec<Rect> = (0..spec.dials).map(|i| Rect { x: PAD + i as f32 * secw, y: PAD + sh - sech, w: secw, h: sech }).collect();
    let dial_y = PAD + sh + DIAL_GAP + DIAL_R;
    let dials = sections.iter().map(|s| (s.x + s.w / 2.0, dial_y)).collect();
    let h = if spec.dials > 0 { dial_y + DIAL_R + PAD } else { PAD + sh + PAD };
    Geometry { w: sw + 2.0 * PAD, h, screen, keys, sections, dials }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::MODELS;

    #[test]
    fn the_keys_and_the_strip_sit_on_one_800_by_480_screen() {
        let g = geometry(&MODELS[0]);
        assert_eq!((g.screen.w, g.screen.h), (800.0, 480.0));
        // Every key is 120 x 120, above the strip, and the key matrix spans the strip's full width:
        // the first key's left edge is the strip's left edge, the last key's right edge its right edge.
        for k in &g.keys {
            assert_eq!((k.w, k.h), (120.0, 120.0));
            assert!(k.y >= g.screen.y && k.y + k.h <= g.sections[0].y);
        }
        assert_eq!(g.keys[0].x, g.sections[0].x);
        assert_eq!(g.keys[3].x + 120.0, g.sections[3].x + g.sections[3].w);
        let gaps: Vec<f32> = (0..3).map(|c| g.keys[c + 1].x - (g.keys[c].x + 120.0)).collect();
        assert!(gaps.iter().all(|x| (x - gaps[0]).abs() < 0.01), "equal gaps");
        // The strip is 800 x 100 along the screen's bottom: four 200 x 100 sections edge to edge.
        assert_eq!(g.sections.len(), 4);
        assert_eq!((g.sections[0].w, g.sections[0].h), (200.0, 100.0));
        assert_eq!(g.sections[3].x + g.sections[3].w, g.screen.x + g.screen.w);
        assert_eq!(g.sections[0].y + 100.0, g.screen.y + g.screen.h);
        // A dial is under its section's middle, below the screen.
        assert_eq!(g.dials[2].0, g.sections[2].x + 100.0);
        assert!(g.dials[2].1 - DIAL_R > g.screen.y + g.screen.h);
    }
}

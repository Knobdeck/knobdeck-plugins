//! How the editor draws a model: a static HTML fragment the host mounts in place of its own grid
//! (`LayoutDecl::canvas`), so the profile looks like the device on screen: the body, the keys,
//! the display strip over the dials and the dials themselves. The host puts the tiles into the
//! marked slots and handles select, drop and drag; everything visual is decided here.
//! All sizes are `calc(var(--u) * N)`: the host sets `--u` to fit the space.

use crate::spec::Spec;

// Design units (one key = 100).
const KEY: f32 = 100.0;
const GAP: f32 = 14.0;
const PAD: f32 = 40.0;
const STRIP_H: f32 = 60.0; // a section is 2:1 like its 200x100 image
const DIAL: f32 = 74.0;

fn u(n: f32) -> String {
    format!("calc(var(--u) * {n})")
}

/// The fragment for one model.
pub fn html(spec: &Spec) -> String {
    let keys_w = spec.key_cols as f32 * KEY + (spec.key_cols as f32 - 1.0) * GAP;
    let keys_h = spec.key_rows as f32 * KEY + (spec.key_rows as f32 - 1.0) * GAP;
    let w = keys_w + 2.0 * PAD;
    let strip_y = PAD + keys_h + 26.0;
    let dials_y = strip_y + STRIP_H + 20.0;
    let h = if spec.dials > 0 { dials_y + DIAL + PAD } else { PAD + keys_h + PAD };

    let mut s = String::new();
    s.push_str(&format!(
        "<div data-w=\"{w}\" data-h=\"{h}\" style=\"position:relative;width:{};height:{};box-sizing:border-box;border-radius:{};\
background:linear-gradient(160deg,#2b2d33 0%,#17181c 55%,#101114 100%);box-shadow:0 {} {} rgba(0,0,0,.45),inset 0 1px 0 rgba(255,255,255,.08),inset 0 0 0 {} #07080a\">",
        u(w), u(h), u(34.0), u(14.0), u(40.0), u(2.0)
    ));
    // Keys.
    for i in 0..spec.keys() {
        let (c, r) = ((i % spec.key_cols) as f32, (i / spec.key_cols) as f32);
        s.push_str(&format!(
            "<div data-region=\"keys\" data-index=\"{i}\" style=\"position:absolute;left:{};top:{};width:{};height:{};border-radius:{};background:#050506;box-shadow:inset 0 0 0 {} #25272d\"></div>",
            u(PAD + c * (KEY + GAP)), u(PAD + r * (KEY + GAP)), u(KEY), u(KEY), u(16.0), u(1.5)
        ));
    }
    if spec.dials > 0 {
        let n = spec.dials as f32;
        let sec_w = keys_w / n;
        // The display strip, one section over each dial: that is where a dial's tile (icon, title,
        // value) goes. The dial itself is a plain knob with no screen.
        s.push_str(&format!(
            "<div style=\"position:absolute;left:{};top:{};width:{};height:{};border-radius:{};background:#0b0c0e;box-shadow:inset 0 0 0 {} #1c1e23\"></div>",
            u(PAD - 6.0), u(strip_y - 6.0), u(keys_w + 12.0), u(STRIP_H + 12.0), u(14.0), u(1.5)
        ));
        for i in 0..spec.dials {
            let x = PAD + i as f32 * sec_w;
            s.push_str(&format!(
                "<div data-region=\"dials\" data-index=\"{i}\" style=\"position:absolute;left:{};top:{};width:{};height:{};border-radius:{};background:#050506;box-shadow:inset 0 0 0 {} #25272d\"></div>",
                u(x + 3.0), u(strip_y), u(sec_w - 6.0), u(STRIP_H), u(8.0), u(1.5)
            ));
            // The knob under its section: no screen. (`data-knob` is for the simulator; the editor ignores it.)
            let dx = x + (sec_w - DIAL) / 2.0;
            s.push_str(&format!(
                "<div data-knob=\"{i}\" style=\"position:absolute;left:{};top:{};width:{};height:{};border-radius:50%;\
background:radial-gradient(circle at 35% 30%,#4a4d55,#1d1e22 70%);box-shadow:0 {} {} rgba(0,0,0,.6),inset 0 0 0 {} #2f3137\"></div>",
                u(dx), u(dials_y), u(DIAL), u(DIAL), u(4.0), u(8.0), u(2.0)
            ));
        }
    }
    s.push_str("</div>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::MODELS;

    #[test]
    fn a_model_draws_its_keys_strip_and_dials_in_marked_slots() {
        let h = html(&MODELS[0]);
        assert_eq!(h.matches("data-region=\"keys\"").count(), 8);
        assert_eq!(h.matches("data-region=\"dials\"").count(), 4);
        assert_eq!(h.matches("data-readout=").count(), 0);
        assert!(!h.contains("<script") && h.len() < 20_000);
    }

    #[test]
    fn a_model_without_dials_has_no_strip() {
        let mut m = MODELS[0];
        m.dials = 0;
        let h = html(&m);
        assert!(h.contains("data-region=\"keys\"") && !h.contains("data-region=\"dials\""));
    }
}

//! How the editor draws a model: a static HTML fragment the host mounts in place of its own grid
//! (`LayoutDecl::canvas`), so the profile looks like the device: the screen with its keys and the
//! strip along its bottom, and the dials below it. Places come from `mockup::geometry`, the same as
//! the simulator's, in device pixels.
//!
//! Where a thing is dropped and where it is shown differ for a dial: the knob is the drop zone
//! (`data-region` / `data-index`) and its strip section is where its tile is drawn
//! (`data-show-region` / `data-show-index`). A key is both, so it has only the first.
//! All sizes are `calc(var(--u) * N)`: the host sets `--u` to fit the space.

use crate::mockup::{geometry, Rect, DIAL_R};
use crate::spec::Spec;

fn u(n: f32) -> String {
    format!("calc(var(--u) * {n})")
}

fn place(r: &Rect) -> String {
    format!("position:absolute;left:{};top:{};width:{};height:{}", u(r.x), u(r.y), u(r.w), u(r.h))
}

/// The fragment for one model.
pub fn html(spec: &Spec) -> String {
    let g = geometry(spec);
    let mut s = format!(
        "<div data-w=\"{w}\" data-h=\"{h}\" style=\"position:relative;width:{};height:{};box-sizing:border-box;border-radius:{};\
background:linear-gradient(160deg,#2b2d33 0%,#17181c 55%,#101114 100%);box-shadow:0 {} {} rgba(0,0,0,.45),inset 0 1px 0 rgba(255,255,255,.08)\">",
        u(g.w),
        u(g.h),
        u(60.0),
        u(14.0),
        u(40.0),
        w = g.w,
        h = g.h
    );
    // The screen both the keys and the strip are on.
    s.push_str(&format!("<div style=\"{};border-radius:{};background:#000;box-shadow:inset 0 0 0 {} #07080a\"></div>", place(&g.screen), u(14.0), u(4.0)));
    for (i, k) in g.keys.iter().enumerate() {
        s.push_str(&format!(
            "<div data-region=\"keys\" data-index=\"{i}\" style=\"{};border-radius:{};background:#0e0f12;box-shadow:inset 0 0 0 {} #24262c\"></div>",
            place(k),
            u(14.0),
            u(1.5)
        ));
    }
    for (i, sec) in g.sections.iter().enumerate() {
        // Where the dial's tile is drawn.
        s.push_str(&format!(
            "<div data-show-region=\"dials\" data-show-index=\"{i}\" style=\"{};box-sizing:border-box;background:#0e0f12;box-shadow:inset 0 0 0 {} #24262c\"></div>",
            place(sec),
            u(1.5)
        ));
    }
    for (i, (x, y)) in g.dials.iter().enumerate() {
        // Where it is dropped: the knob.
        let r = Rect { x: x - DIAL_R, y: y - DIAL_R, w: DIAL_R * 2.0, h: DIAL_R * 2.0 };
        s.push_str(&format!(
            "<div data-region=\"dials\" data-index=\"{i}\" style=\"{};border-radius:50%;background:radial-gradient(circle at 35% 30%,#555862,#1d1e22 70%);\
box-shadow:0 {} {} rgba(0,0,0,.6),inset 0 0 0 {} #07080a,inset 0 0 0 {} #3a3d45\"></div>",
            place(&r),
            u(4.0),
            u(8.0),
            u(3.0),
            u(5.0)
        ));
    }
    s.push_str("</div>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::MODELS;

    #[test]
    fn keys_are_both_zone_and_display_and_a_dial_drops_on_its_knob_and_shows_in_its_section() {
        let h = html(&MODELS[0]);
        assert_eq!(h.matches("data-region=\"keys\"").count(), 8);
        assert_eq!(h.matches("data-region=\"dials\"").count(), 4, "one drop zone per dial (the knob)");
        assert_eq!(h.matches("data-show-region=\"dials\"").count(), 4, "one display per dial (its section)");
        assert_eq!(h.matches("data-show-region=\"keys\"").count(), 0);
        assert!(!h.contains("<script") && h.len() < 20_000);
    }

    #[test]
    fn a_model_without_dials_has_no_strip() {
        let mut m = MODELS[0];
        m.dials = 0;
        let h = html(&m);
        assert!(h.contains("data-region=\"keys\"") && !h.contains("data-region=\"dials\"") && !h.contains("data-show-region"));
    }
}

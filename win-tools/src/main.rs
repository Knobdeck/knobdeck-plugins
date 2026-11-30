//! win-tools — advanced window management for KnobDeck.
//!
//! Current Window (minimize/maximize/z-order/toggles), Audio (per-app volume/mute matched by
//! exe name), Position (snap to halves/quarters/fullscreen/custom on any monitor), window-picker
//! wheels ("Dynamic …"), a taskbar-style switcher, system actions and live system stats.

#[cfg(not(windows))]
fn main() {
    eprintln!("win-tools only runs on Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod brightness;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod stats;
#[cfg(windows)]
mod system;
#[cfg(windows)]
mod win32;
#[cfg(windows)]
mod winicon;

#[cfg(windows)]
fn main() {
    app::run()
}

#[cfg(windows)]
mod app {
    use crate::{audio, brightness, clipboard, stats, system, win32, win32::Region, winicon};
    use knobdeck_sdk::input::{self, InputExt};
    use knobdeck_sdk::{json, log, Action, Ctx, Error, Plugin, Result, Value, Visual};
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn parse_int(text: &str) -> Option<i64> {
        let t = text.trim();
        let end = t.char_indices().take_while(|&(i, c)| c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))).last().map(|(i, c)| i + c.len_utf8())?;
        t[..end].parse().ok()
    }

    const BRIGHTNESS_ALL: &str = "__all__";

    fn brightness_display_input() -> Value {
        input::query_select("display", "Display", "brightness-displays", &[]).with("default", BRIGHTNESS_ALL)
    }

    /// The displays a brightness action changes: one, or every one with a brightness control.
    fn brightness_targets(inputs: &Value) -> Result<Vec<String>> {
        let pick = inputs["display"].as_str().unwrap_or(BRIGHTNESS_ALL);
        if !pick.is_empty() && pick != BRIGHTNESS_ALL {
            return Ok(vec![pick.to_string()]);
        }
        let all: Vec<String> = brightness::monitors()?.into_iter().map(|m| m.id).collect();
        if all.is_empty() {
            return Err(Error::msg("No display with a brightness control found"));
        }
        Ok(all)
    }

    /// Brightness of the first targeted display (what a slider for "All displays" shows).
    fn brightness_first(inputs: &Value) -> Result<f64> {
        brightness::get(&brightness_targets(inputs)?[0])
    }

    fn input_int(ctx_inputs: &Value, key: &str) -> Option<i64> {
        match &ctx_inputs[key] {
            Value::String(s) => parse_int(s),
            Value::Number(n) => n.as_i64(),
            _ => None,
        }
    }

    fn str_input(inputs: &Value, key: &str) -> String {
        inputs[key].as_str().unwrap_or("").to_string()
    }

    fn monitor_input() -> Value {
        input::query_select("monitor", "Monitor", "get-monitors", &[]).with("default", "current")
    }

    fn work_of(hwnd: win32::Hwnd, inputs: &Value) -> Result<win32::Rect> {
        Ok(win32::resolve_monitor(hwnd, &str_input(inputs, "monitor"))?.work)
    }

    fn alpha_from_opacity(inputs: &Value) -> u8 {
        match input_int(inputs, "opacity") {
            Some(pct) => ((pct as f64 / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8,
            None => 191,
        }
    }

    /// Raw percent for the "preset or custom" opacity/volume inputs; `None` if invalid.
    fn preset_percent(inputs: &Value) -> Option<i64> {
        let raw = if inputs["preset"] == "__custom__" { str_input(inputs, "custom") } else { str_input(inputs, "preset") };
        parse_int(&raw).filter(|p| (0..=100).contains(p))
    }

    fn opacity_options(with_custom_label: bool) -> Vec<(&'static str, &'static str)> {
        let mut v = vec![
            ("100", if with_custom_label { "100% — Fully Opaque" } else { "100%" }),
            ("90", "90%"),
            ("80", "80%"),
            ("75", "75%"),
            ("60", "60%"),
            ("50", "50%"),
            ("40", "40%"),
            ("30", "30%"),
            ("20", "20%"),
            ("10", "10%"),
        ];
        v.push(("__custom__", "Custom…"));
        v
    }

    fn opacity_preset_inputs(select_label: &str, custom_label: &str) -> Vec<Value> {
        vec![
            input::select("preset", select_label, &opacity_options(true)).with("default", "75"),
            input::text("custom", custom_label).placeholder("75").with("showIf", json!({"key": "preset", "equals": "__custom__"})),
        ]
    }

    fn transparency_opacity_input() -> Value {
        input::select("opacity", "Opacity when enabled", &[("90", "90%"), ("80", "80%"), ("75", "75% (default)"), ("60", "60%"), ("50", "50%"), ("30", "30%")]).with("default", "75")
    }

    fn app_select_input() -> Value {
        input::query_select("app", "App", "get-audio-apps", &[]).with("default", "__foreground__")
    }

    /// Resolve the `app` input to a concrete exe name (default: the foreground window's app).
    fn resolve_app_exe(inputs: &Value) -> Result<String> {
        match inputs["app"].as_str() {
            Some(a) if !a.is_empty() && a != "__foreground__" => Ok(a.to_string()),
            _ => audio::foreground_exe_name()?.ok_or_else(|| Error::msg("Could not determine the foreground window's process")),
        }
    }

    fn no_session(exe: &str) -> String {
        format!("No active audio session for \"{exe}\"")
    }

    // ── Action builders ──────────────────────────────────────────────────────

    // ── Focus App ────────────────────────────────────────────────────────────

    /// A combobox value: a plain string, or `{label, value}`.
    fn combo_value(v: &Value) -> (String, String) {
        match v {
            Value::Object(o) => (o.get("value").and_then(Value::as_str).unwrap_or("").into(), o.get("label").and_then(Value::as_str).unwrap_or("").into()),
            Value::String(s) => (s.clone(), String::new()),
            _ => (String::new(), String::new()),
        }
    }

    /// Apps with an open window first, then every installed app.
    fn focus_app_options() -> Result<Value> {
        let mut seen: Vec<String> = vec![];
        let mut opts = vec![];
        for w in win32::list_open_windows() {
            if let Some(exe) = w.exe_name.filter(|e| !seen.iter().any(|s| s.eq_ignore_ascii_case(e))) {
                seen.push(exe.clone());
                opts.push(json!({"value": exe, "label": format!("{exe} (open)")}));
            }
        }
        for a in knobdeck_sdk::os::apps::rescan() {
            opts.push(json!({"value": a.value, "label": a.label}));
        }
        Ok(Value::Array(opts))
    }

    /// Bring an app's frontmost window to the front. Launching stays the built-in Launch action's job.
    fn focus_app_action() -> Action {
        Action::button("focus-app", "Focus App")
            .icon("app-window")
            .inputs(vec![
                input::query_combobox("app", "App", "get-focus-apps"),
                input::text("hint", "Window title hint (optional)").placeholder("Part of the window title, for Store apps"),
            ])
            .on_press(|ctx| {
                let (app, label) = combo_value(&ctx.inputs["app"]);
                if app.trim().is_empty() {
                    return ctx.fail("Choose an app first");
                }
                let hint = ctx.input_str("hint");
                let hint = if hint.trim().is_empty() { label.trim_end_matches(" (open)").to_string() } else { hint };
                if knobdeck_sdk::os::window::focus_app(&app, Some(hint.as_str()).filter(|h| !h.is_empty()))? {
                    Ok(())
                } else {
                    let name = if hint.is_empty() { app } else { hint };
                    ctx.fail(format!("{name} has no open window"))
                }
            })
    }

    /// A button that runs `op` against the target window.
    fn window_button(id: &str, label: &str, icon: &str, op: fn(Option<win32::Hwnd>) -> Result) -> Action {
        Action::button(id, label).icon(icon).on_press(move |_| op(None))
    }

    /// A volatile toggle over a window-state getter/flipper pair.
    fn window_toggle(id: &str, label: &str, icon: &str, states: [(&'static str, &'static str, &'static str); 2], get: fn(Option<win32::Hwnd>) -> Result<&'static str>, flip: fn(&Ctx) -> Result<&'static str>) -> Action {
        let mut a = Action::toggle(id, label).icon(icon).volatile();
        for (v, l, i) in states {
            a = a.state(v, l, i);
        }
        let default = states[0].0;
        a.initial_with(move |_| Some(get(None).unwrap_or(default).to_string())).on_press(move |ctx| {
            ctx.fan_out(flip(ctx)?);
            Ok(())
        })
    }

    fn snap_button(id: &str, label: &str, icon: &str, region: Region) -> Action {
        Action::button(id, label).icon(icon).inputs(vec![monitor_input()]).on_press(move |ctx| {
            let hwnd = win32::target_window()?;
            win32::move_to_region(hwnd, work_of(hwnd, &ctx.inputs)?, region);
            Ok(())
        })
    }

    /// Resolve custom-position inputs against `hwnd` and apply them. Blank/invalid x/y/w/h keep the current value.
    fn apply_custom_position(hwnd: win32::Hwnd, inputs: &Value) -> Result {
        let cur = win32::window_rect(hwnd)?;
        let mon = win32::resolve_monitor(hwnd, &str_input(inputs, "monitor"))?;
        let rel_x = input_int(inputs, "x").unwrap_or((cur.x - mon.work.x) as i64) as i32;
        let rel_y = input_int(inputs, "y").unwrap_or((cur.y - mon.work.y) as i64) as i32;
        let w = input_int(inputs, "w").filter(|v| *v > 0).unwrap_or(cur.width as i64) as i32;
        let h = input_int(inputs, "h").filter(|v| *v > 0).unwrap_or(cur.height as i64) as i32;
        win32::set_window_bounds(hwnd, mon.work.x + rel_x, mon.work.y + rel_y, w, h);
        Ok(())
    }

    fn custom_position_inputs() -> Vec<Value> {
        // X/Y are relative to the selected monitor's work-area top-left. Blank keeps the current value.
        let keep = |key: &str, label: &str| input::text(key, label).placeholder("(keep current)").with("queryLabel", "Get current");
        vec![
            monitor_input(),
            keep("x", "X (from monitor left)").with("query", json!({"id": "get-window-x", "args": ["monitor"]})),
            keep("y", "Y (from monitor top)").with("query", json!({"id": "get-window-y", "args": ["monitor"]})),
            keep("w", "Width").with("query", "get-window-w"),
            keep("h", "Height").with("query", "get-window-h"),
        ]
    }

    static PICKERS: Mutex<Option<HashMap<String, HashMap<String, win32::Hwnd>>>> = Mutex::new(None);

    /// Slices for every open window (max 16) with the owning exe's real icon; records child id → hwnd under `wheel_id`.
    fn window_slices(wheel_id: &str) -> Result<Vec<Value>> {
        let windows = win32::list_open_windows();
        if windows.is_empty() {
            return Err(Error::msg("No open windows found"));
        }
        let mut map = HashMap::new();
        let slices = windows
            .iter()
            .take(16)
            .enumerate()
            .map(|(i, w)| {
                let child = format!("w{i}");
                map.insert(child.clone(), w.hwnd);
                let icon = win32::process_exe_path(w.pid).and_then(|p| winicon::extract_exe_icon_data_uri(&p)).unwrap_or_else(|| "columns-2".into());
                let label = if !w.title.is_empty() { w.title.clone() } else { w.exe_name.clone().unwrap_or_else(|| "Untitled".into()) };
                json!({"id": child, "label": label, "icon": icon})
            })
            .collect();
        PICKERS.lock().unwrap().get_or_insert_with(HashMap::new).insert(wheel_id.to_string(), map);
        Ok(slices)
    }

    fn picked_window(wheel_id: &str, ctx: &Ctx) -> Option<win32::Hwnd> {
        PICKERS.lock().unwrap().as_ref()?.get(wheel_id)?.get(ctx.child_id.as_deref()?).copied()
    }

    /// A wheel listing every open window; the chosen one gets `on_select` applied.
    fn picker_wheel(id: &'static str, label: &str, icon: &str, inputs: Vec<Value>, on_select: fn(&Ctx, win32::Hwnd) -> Result) -> Action {
        Action::wheel(id, label)
            .icon(icon)
            .inputs(inputs)
            .on_open(move |ctx| match window_slices(id) {
                Ok(s) => Ok(s),
                Err(e) => ctx.fail(e.message().to_string()),
            })
            .on_child_press(move |ctx| {
                let Some(hwnd) = picked_window(id, ctx) else {
                    ctx.set_error("That window is no longer available");
                    return Ok(());
                };
                on_select(ctx, hwnd)
            })
    }

    fn snap_picker(id: &'static str, label: &str, icon: &str, region: Region) -> Action {
        Action::wheel(id, label)
            .icon(icon)
            .inputs(vec![monitor_input()])
            .on_open(move |ctx| window_slices(id).or_else(|e| ctx.fail(e.message().to_string())))
            .on_child_press(move |ctx| {
                let Some(hwnd) = picked_window(id, ctx) else {
                    ctx.set_error("That window is no longer available");
                    return Ok(());
                };
                win32::move_to_region(hwnd, work_of(hwnd, &ctx.inputs)?, region);
                Ok(())
            })
    }

    fn reg(x: f64, y: f64, w: f64, h: f64) -> Region {
        Region { x, y, w, h }
    }

    fn display(m: &win32::MonitorInfoEx, i: usize) -> String {
        format!("Monitor {}{} — {}×{} @ ({}, {})", i + 1, if m.primary { " (Primary)" } else { "" }, m.monitor.width, m.monitor.height, m.monitor.x, m.monitor.y)
    }

    pub fn run() -> ! {
        // Physical pixels everywhere: window rects, monitor areas and SetWindowPos then agree on
        // every monitor, also when they use different scaling.
        let _ = unsafe { windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let mut p = Plugin::new("win-tools", "Win Tools")
            .version(env!("CARGO_PKG_VERSION"))
            .author("KnobDeck")
            .description("Advanced window management: snap, resize, always-on-top, per-app volume, audio devices, and more.")
            .icon("app-icon.svg")
            .platforms(&["windows"])
            // ── Queries ──
            .query("get-monitors", |ctx| {
                ctx.log("query get-monitors");
                let mut opts = vec![json!({"value": "current", "label": "Current Monitor (where window is)"})];
                for (i, m) in win32::list_monitors().iter().enumerate() {
                    opts.push(json!({"value": i.to_string(), "label": display(m, i)}));
                }
                Ok(Value::Array(opts))
            })
            .query("get-audio-apps", |ctx| {
                ctx.log("query get-audio-apps");
                let apps = audio::list_session_apps().or_else(|e| ctx.fail(format!("Failed to list audio sessions: {e}")))?;
                let mut opts = vec![json!({"value": "__foreground__", "label": "Current Window (foreground app)"})];
                opts.extend(apps.into_iter().map(|a| json!({"value": a, "label": a})));
                Ok(Value::Array(opts))
            })
            // Current window position/size, to auto-fill the custom-position fields. X/Y are relative to
            // the selected monitor's work-area top-left so the value can be pasted straight back in.
            .query("get-window-x", |ctx| {
                let hwnd = win32::knobdeck_window()?;
                let mon = win32::resolve_monitor(hwnd, &str_input(&ctx.inputs, "monitor"))?;
                Ok(json!((win32::window_rect(hwnd)?.x - mon.work.x).to_string()))
            })
            .query("get-window-y", |ctx| {
                let hwnd = win32::knobdeck_window()?;
                let mon = win32::resolve_monitor(hwnd, &str_input(&ctx.inputs, "monitor"))?;
                Ok(json!((win32::window_rect(hwnd)?.y - mon.work.y).to_string()))
            })
            .query("get-window-w", |_| Ok(json!(win32::window_rect(win32::knobdeck_window()?)?.width.to_string())))
            .query("get-window-h", |_| Ok(json!(win32::window_rect(win32::knobdeck_window()?)?.height.to_string())))
            // ── Current Window ──
            .action(window_button("minimize", "Minimize", "minus", win32::minimize))
            .action(window_button("maximize", "Maximize", "square", win32::maximize))
            .action(window_button("restore", "Restore", "copy", win32::restore))
            .action(window_button("close-window", "Close Window", "x", win32::close_win))
            .action(window_button("bring-to-front", "Bring to Front", "bring-to-front", win32::bring_to_front))
            .action(window_button("send-to-back", "Send to Back", "send-to-back", win32::send_to_back))
            // ── Toggles ──
            .action(window_toggle("toggle-always-on-top", "Always on Top", "pin", [("off", "Normal", "circle"), ("on", "Always on Top", "pin")], win32::always_on_top_state, |_| win32::toggle_always_on_top(None)))
            .action(off(window_toggle("toggle-borderless", "Toggle Borderless", "square-dashed", [("bordered", "Bordered", "square"), ("borderless", "Borderless", "square-dashed")], win32::borderless_state, |_| win32::toggle_borderless(None))))
            .action(off(
                window_toggle("toggle-transparency", "Toggle Transparency", "blend", [("opaque", "Opaque", "square"), ("transparent", "Transparent", "square-dashed")], win32::transparency_state, |ctx| {
                    win32::toggle_transparency(alpha_from_opacity(&ctx.inputs), None)
                })
                .inputs(vec![transparency_opacity_input()]),
            ))
            .action(off(Action::button("set-opacity", "Set Opacity").icon("droplet").inputs(opacity_preset_inputs("Opacity", "Custom opacity (0–100)")).on_press(|ctx| {
                match preset_percent(&ctx.inputs) {
                    Some(pct) => win32::set_opacity(pct, None),
                    None => {
                        ctx.set_error("Opacity must be a number between 0 and 100");
                        Ok(())
                    }
                }
            })))
            .action(off(window_toggle("toggle-click-through", "Toggle Click-Through", "mouse-pointer-click", [("normal", "Normal", "mouse-pointer-2"), ("clickthrough", "Click-Through", "mouse-pointer-ban")], win32::click_through_state, |_| win32::toggle_click_through(None))))
            .action(window_toggle("toggle-max-restore", "Maximize / Restore", "maximize-2", [("normal", "Windowed", "minimize-2"), ("maximized", "Maximized", "maximize-2")], win32::maximize_restore_state, |_| win32::toggle_maximize_restore(None)))
            // ── Audio (per-app volume) ──
            .action(
                Action::button("set-app-volume", "Set App Volume")
                    .icon("volume-2")
                    .inputs({
                        let mut v = vec![app_select_input()];
                        v.push(
                            input::select(
                                "preset",
                                "Volume",
                                &[("100", "100%"), ("90", "90%"), ("80", "80%"), ("75", "75%"), ("60", "60%"), ("50", "50%"), ("40", "40%"), ("30", "30%"), ("20", "20%"), ("10", "10%"), ("0", "0% (silent)"), ("__custom__", "Custom…")],
                            )
                            .with("default", "75"),
                        );
                        v.push(input::text("custom", "Custom volume (0–100)").placeholder("75").with("showIf", json!({"key": "preset", "equals": "__custom__"})));
                        v
                    })
                    .on_press(|ctx| {
                        let Some(pct) = preset_percent(&ctx.inputs) else {
                            ctx.set_error("Volume must be a number between 0 and 100");
                            return Ok(());
                        };
                        let exe = resolve_app_exe(&ctx.inputs)?;
                        if audio::set_app_volume(&exe, pct as f64)? == 0 {
                            ctx.set_error(no_session(&exe));
                        }
                        Ok(())
                    }),
            )
            .action(app_volume_step("app-volume-up", "App Volume Up", 1.0))
            .action(app_volume_step("app-volume-down", "App Volume Down", -1.0))
            .action(
                Action::toggle("toggle-app-mute", "Mute App")
                    .icon("volume-x")
                    .volatile()
                    .inputs(vec![app_select_input()])
                    .state("unmuted", "Unmuted", "volume-2")
                    .state("muted", "Muted", "volume-x")
                    .initial_with(|ic| {
                        let muted = resolve_app_exe(&ic.inputs).ok().and_then(|exe| audio::app_mute(&exe).ok().flatten()).unwrap_or(false);
                        Some((if muted { "muted" } else { "unmuted" }).into())
                    })
                    .on_press(|ctx| {
                        let exe = resolve_app_exe(&ctx.inputs)?;
                        match audio::toggle_app_mute(&exe)? {
                            None => ctx.set_error(no_session(&exe)),
                            Some(muted) => ctx.fan_out_by(&["app"], if muted { "muted" } else { "unmuted" }),
                        }
                        Ok(())
                    }),
            )
            // A persistent slider tracking the resolved app's volume.
            .slider_and_dial(
                Action::slider("app-volume", "App Volume", 0.0, 100.0)
                    .icon("volume-2")
                    .unit("%")
                    .inputs(vec![app_select_input(), input::text("step", "Step (%)").placeholder("5").default_value("5")])
                    .initial_with(|ic| Some(resolve_app_exe(&ic.inputs).ok().and_then(|exe| audio::app_volume(&exe).ok().flatten()).unwrap_or(0).to_string()))
                    .on_adjust(|ctx| {
                        let exe = resolve_app_exe(&ctx.inputs)?;
                        let result = match ctx.value {
                            // Drag / dial commit: an absolute target.
                            Some(v) => {
                                let target = v.round().clamp(0.0, 100.0);
                                if audio::set_app_volume(&exe, target)? == 0 {
                                    ctx.set_error(no_session(&exe));
                                    return Ok(());
                                }
                                target as i64
                            }
                            // +/- stepper nudge.
                            None => {
                                let step = input_int(&ctx.inputs, "step").unwrap_or(5);
                                match audio::adjust_app_volume(&exe, step as f64 * ctx.delta.unwrap_or(0.0))? {
                                    Some(r) => r,
                                    None => {
                                        ctx.set_error(no_session(&exe));
                                        return Ok(());
                                    }
                                }
                            }
                        };
                        ctx.fan_out_by(&["app"], result);
                        Ok(())
                    }),
                |d| d.on_press(|ctx| {
                    let exe = resolve_app_exe(&ctx.inputs)?;
                    match audio::toggle_app_mute(&exe)? {
                        None => ctx.set_error(no_session(&exe)),
                        Some(muted) => ctx.runtime().notify_matching("toggle-app-mute", &json!({"app": ctx.inputs["app"].clone()}), if muted { "muted" } else { "unmuted" }),
                    }
                    Ok(())
                }),
            )
            // ── Audio devices ──
            .query("get-audio-devices", |ctx| device_options(&ctx.inputs, true))
            .query("get-audio-devices-fixed", |ctx| device_options(&ctx.inputs, false))
            .action(
                Action::toggle("toggle-mic-mute", "Mute Microphone")
                    .icon("mic")
                    .volatile()
                    .state("unmuted", "Mic On", "mic")
                    .state("muted", "Mic Muted", "mic-off")
                    .initial_with(|_| Some(mute_state(audio::device_muted(true, DEFAULT_DEVICE).unwrap_or(false)).into()))
                    .on_press(|ctx| {
                        ctx.fan_out(mute_state(audio::toggle_device_mute(true, DEFAULT_DEVICE)?));
                        Ok(())
                    }),
            )
            .action(
                Action::hold("push-to-talk", "Push to Talk")
                    .icon("mic-off")
                    .released("Mic Muted", "mic-off")
                    .held("Talking", "mic")
                    .on_hold_start(|_| audio::set_device_mute(true, DEFAULT_DEVICE, false))
                    .on_hold_end(|_| audio::set_device_mute(true, DEFAULT_DEVICE, true)),
            )
            .action(device_wheel("output-device-wheel", "Output Device", "speaker", false))
            .action(device_wheel("input-device-wheel", "Input Device", "mic", true))
            .action(
                Action::toggle("set-audio-device", "Set Audio Device")
                    .icon("speaker")
                    .volatile()
                    .inputs(vec![flow_input(), input::query_select("device", "Device", "get-audio-devices-fixed", &["flow"]), roles_input()])
                    .state("inactive", "Not Selected", "speaker")
                    .state("active", "Selected", "circle-check")
                    .initial_with(|ic| {
                        let (input, id, roles) = (is_input(&ic.inputs), ic.input_str("device"), audio::Roles::parse(&ic.input_str("roles")));
                        Some((if !id.is_empty() && audio::is_default(input, &id, roles) { "active" } else { "inactive" }).into())
                    })
                    .on_press(|ctx| {
                        let id = ctx.input_str("device");
                        if id.is_empty() {
                            return ctx.fail("Choose a device first");
                        }
                        audio::set_default(&id, audio::Roles::parse(&ctx.input_str("roles")))?;
                        ctx.fan_out_by(&["flow", "device", "roles"], "active");
                        Ok(())
                    }),
            )
            .action(
                Action::toggle("toggle-audio-device", "Toggle Audio Device")
                    .icon("arrow-left-right")
                    .volatile()
                    .inputs(vec![
                        flow_input(),
                        input::query_select("device", "Device A", "get-audio-devices-fixed", &["flow"]),
                        input::query_select("device_b", "Device B", "get-audio-devices-fixed", &["flow"]),
                        roles_input(),
                    ])
                    .state("a", "Device A", "headphones")
                    .state("b", "Device B", "speaker")
                    .initial_with(|ic| {
                        let roles = audio::Roles::parse(&ic.input_str("roles"));
                        Some((if audio::is_default(is_input(&ic.inputs), &ic.input_str("device_b"), roles) { "b" } else { "a" }).into())
                    })
                    .on_press(|ctx| {
                        let (a, b) = (ctx.input_str("device"), ctx.input_str("device_b"));
                        if a.is_empty() || b.is_empty() {
                            return ctx.fail("Choose both devices first");
                        }
                        let roles = audio::Roles::parse(&ctx.input_str("roles"));
                        // From A (or anything else) go to B; from B go back to A.
                        let to_b = !audio::is_default(is_input(&ctx.inputs), &b, roles);
                        audio::set_default(if to_b { &b } else { &a }, roles)?;
                        ctx.fan_out_by(&["flow", "device", "device_b", "roles"], if to_b { "b" } else { "a" });
                        Ok(())
                    }),
            )
            .action(
                Action::toggle("device-mute", "Mute Device")
                    .icon("volume-x")
                    .volatile()
                    .inputs(vec![flow_input(), device_input()])
                    .state("unmuted", "On", "volume-2")
                    .state("muted", "Muted", "volume-x")
                    .initial_with(|ic| Some(mute_state(audio::device_muted(is_input(&ic.inputs), &ic.input_str("device")).unwrap_or(false)).into()))
                    .on_press(|ctx| {
                        ctx.fan_out_by(&["flow", "device"], mute_state(audio::toggle_device_mute(is_input(&ctx.inputs), &ctx.input_str("device"))?));
                        Ok(())
                    }),
            )
            .slider_and_dial(
                Action::slider("device-volume", "Device Volume", 0.0, 100.0)
                    .icon("volume-2")
                    .unit("%")
                    .inputs(vec![flow_input(), device_input(), input::text("step", "Step (%)").placeholder("5").default_value("5")])
                    .initial_with(|ic| Some(audio::device_volume(is_input(&ic.inputs), &ic.input_str("device")).unwrap_or(0).to_string()))
                    .on_adjust(|ctx| {
                        let (input, id) = (is_input(&ctx.inputs), ctx.input_str("device"));
                        let result = match ctx.value {
                            // Drag / dial commit: an absolute target.
                            Some(v) => {
                                let target = v.round().clamp(0.0, 100.0);
                                audio::set_device_volume(input, &id, target)?;
                                target as i64
                            }
                            // +/- stepper nudge.
                            None => audio::adjust_device_volume(input, &id, input_int(&ctx.inputs, "step").unwrap_or(5) as f64 * ctx.delta.unwrap_or(0.0))?,
                        };
                        ctx.fan_out_by(&["flow", "device"], result);
                        Ok(())
                    }),
                |d| d.on_press(|ctx| {
                    let muted = audio::toggle_device_mute(is_input(&ctx.inputs), &ctx.input_str("device"))?;
                    ctx.runtime().notify_matching("device-mute", &json!({"flow": ctx.inputs["flow"].clone(), "device": ctx.inputs["device"].clone()}), mute_state(muted));
                    Ok(())
                }),
            )
            // ── Switch Window (taskbar-style wheel) ──
            .action(off(
                Action::wheel("switch-window-wheel", "Switch to Window")
                    .icon("layout-grid")
                    .on_open(|ctx| window_slices("switch-window-wheel").or_else(|e| ctx.fail(e.message().to_string())))
                    .on_child_press(|ctx| {
                        let Some(hwnd) = picked_window("switch-window-wheel", ctx) else {
                            ctx.set_error("That window is no longer available");
                            return Ok(());
                        };
                        win32::bring_window_to_front(hwnd)
                    }),
            ))
            .action(off(focus_app_action()))
            .query("get-focus-apps", |_| focus_app_options())
            // ── Position ──
            .action(window_button("move-next-monitor", "Move to Next Monitor", "monitor-up", win32::move_to_next_monitor))
            .action(center_button("center-window", "Center Window"))
            .action(snap_button("move-left-half", "Move Left Half", "panel-left", reg(0.0, 0.0, 0.5, 1.0)))
            .action(snap_button("move-right-half", "Move Right Half", "panel-right", reg(0.5, 0.0, 0.5, 1.0)))
            .action(snap_button("move-top-half", "Move Top Half", "panel-top", reg(0.0, 0.0, 1.0, 0.5)))
            .action(snap_button("move-bottom-half", "Move Bottom Half", "panel-bottom", reg(0.0, 0.5, 1.0, 0.5)))
            .action(snap_button("move-top-left", "Move Top Left", "move-up-left", reg(0.0, 0.0, 0.5, 0.5)))
            .action(snap_button("move-top-right", "Move Top Right", "move-up-right", reg(0.5, 0.0, 0.5, 0.5)))
            .action(snap_button("move-bottom-left", "Move Bottom Left", "move-down-left", reg(0.0, 0.5, 0.5, 0.5)))
            .action(snap_button("move-bottom-right", "Move Bottom Right", "move-down-right", reg(0.5, 0.5, 0.5, 0.5)))
            .action(center_button("move-center", "Move Center"))
            .action(off(Action::button("fullscreen", "Fullscreen").icon("fullscreen").inputs(vec![monitor_input()]).on_press(|ctx| {
                let hwnd = win32::target_window()?;
                win32::make_fullscreen(hwnd, win32::resolve_monitor(hwnd, &str_input(&ctx.inputs, "monitor"))?.monitor);
                Ok(())
            })))
            .action(Action::button("custom-position", "Custom Position").icon("move").inputs(custom_position_inputs()).on_press(|ctx| apply_custom_position(win32::target_window()?, &ctx.inputs)))
            // ── A named app's window (not just the focused one), like Windows Mover & Resizer ──
            .query("get-open-apps", |_| {
                let mut seen: Vec<String> = vec![];
                for w in win32::list_open_windows() {
                    if let Some(exe) = w.exe_name.filter(|e| !seen.iter().any(|s| s.eq_ignore_ascii_case(e))) {
                        seen.push(exe);
                    }
                }
                Ok(Value::Array(seen.into_iter().map(|e| json!({"value": e, "label": e})).collect()))
            })
            .action(Action::button("move-app-window", "Move App Window").icon("app-window").inputs(move_app_inputs()).on_press(|ctx| {
                let exe = ctx.input_str("app");
                if exe.is_empty() {
                    return ctx.fail("Choose an app first");
                }
                // The app's topmost open window (EnumWindows lists in z-order).
                let Some(w) = win32::list_open_windows().into_iter().find(|w| w.exe_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&exe))) else {
                    return ctx.fail(format!("{exe} has no open window"));
                };
                let hwnd = w.hwnd;
                let position = ctx.input_str("position");
                match position.as_str() {
                    "minimize" => return win32::minimize(Some(hwnd)),
                    "maximize" => return win32::maximize(Some(hwnd)),
                    "center" => win32::center_window(hwnd, work_of(hwnd, &ctx.inputs)?)?,
                    "custom" => apply_custom_position(hwnd, &ctx.inputs)?,
                    region => {
                        let Some(r) = region_of(region) else { return ctx.fail("Choose a position") };
                        win32::move_to_region(hwnd, work_of(hwnd, &ctx.inputs)?, r);
                    }
                }
                // Moved windows aren't focused: Windows lets a background process take the
                // foreground only by a workaround, so the option was dropped.
                Ok(())
            }));

        // ── Dynamic Window Actions: window-picker wheels ──
        p = p
            .action(picker_wheel("dynamic-minimize-wheel", "Dynamic Minimize", "minus", vec![], |_, w| win32::minimize(Some(w))))
            .action(picker_wheel("dynamic-maximize-wheel", "Dynamic Maximize", "square", vec![], |_, w| win32::maximize(Some(w))))
            .action(picker_wheel("dynamic-restore-wheel", "Dynamic Restore", "copy", vec![], |_, w| win32::restore(Some(w))))
            .action(picker_wheel("dynamic-close-wheel", "Dynamic Close", "x", vec![], |_, w| win32::close_win(Some(w))))
            .action(picker_wheel("dynamic-send-to-back-wheel", "Dynamic Send to Back", "send-to-back", vec![], |_, w| win32::send_to_back(Some(w))))
            .action(picker_wheel("dynamic-always-on-top-wheel", "Dynamic Always on Top", "pin", vec![], |_, w| win32::toggle_always_on_top(Some(w)).map(|_| ())))
            .action(off(picker_wheel("dynamic-borderless-wheel", "Dynamic Borderless", "square-dashed", vec![], |_, w| win32::toggle_borderless(Some(w)).map(|_| ()))))
            .action(off(picker_wheel("dynamic-transparency-wheel", "Dynamic Transparency", "blend", vec![transparency_opacity_input()], |ctx, w| {
                win32::toggle_transparency(alpha_from_opacity(&ctx.inputs), Some(w)).map(|_| ())
            })))
            .action(off(picker_wheel("dynamic-click-through-wheel", "Dynamic Click-Through", "mouse-pointer-click", vec![], |_, w| win32::toggle_click_through(Some(w)).map(|_| ()))))
            .action(picker_wheel("dynamic-max-restore-wheel", "Dynamic Maximize / Restore", "maximize-2", vec![], |_, w| win32::toggle_maximize_restore(Some(w)).map(|_| ())))
            .action(off(picker_wheel("dynamic-set-opacity-wheel", "Dynamic Set Opacity", "droplet", {
                let mut v = vec![input::select("preset", "Opacity", &opacity_options(true)).with("default", "75")];
                v.push(input::text("custom", "Custom opacity (0–100)").placeholder("75").with("showIf", json!({"key": "preset", "equals": "__custom__"})));
                v
            }, |ctx, w| match preset_percent(&ctx.inputs) {
                Some(pct) => win32::set_opacity(pct, Some(w)),
                None => {
                    ctx.set_error("Opacity must be a number between 0 and 100");
                    Ok(())
                }
            })))
            .action(picker_wheel("dynamic-move-next-monitor-wheel", "Dynamic Move to Next Monitor", "monitor-up", vec![], |_, w| win32::move_to_next_monitor(Some(w))))
            .action(picker_wheel("dynamic-center-window-wheel", "Dynamic Center Window", "focus", vec![monitor_input()], |ctx, w| win32::center_window(w, work_of(w, &ctx.inputs)?)))
            .action(off(picker_wheel("dynamic-fullscreen-wheel", "Dynamic Fullscreen", "fullscreen", vec![monitor_input()], |ctx, w| {
                win32::make_fullscreen(w, win32::resolve_monitor(w, &str_input(&ctx.inputs, "monitor"))?.monitor);
                Ok(())
            })))
            .action(snap_picker("dynamic-move-left-half-wheel", "Dynamic Move Left Half", "panel-left", reg(0.0, 0.0, 0.5, 1.0)))
            .action(snap_picker("dynamic-move-right-half-wheel", "Dynamic Move Right Half", "panel-right", reg(0.5, 0.0, 0.5, 1.0)))
            .action(snap_picker("dynamic-move-top-half-wheel", "Dynamic Move Top Half", "panel-top", reg(0.0, 0.0, 1.0, 0.5)))
            .action(snap_picker("dynamic-move-bottom-half-wheel", "Dynamic Move Bottom Half", "panel-bottom", reg(0.0, 0.5, 1.0, 0.5)))
            .action(snap_picker("dynamic-move-top-left-wheel", "Dynamic Move Top Left", "move-up-left", reg(0.0, 0.0, 0.5, 0.5)))
            .action(snap_picker("dynamic-move-top-right-wheel", "Dynamic Move Top Right", "move-up-right", reg(0.5, 0.0, 0.5, 0.5)))
            .action(snap_picker("dynamic-move-bottom-left-wheel", "Dynamic Move Bottom Left", "move-down-left", reg(0.0, 0.5, 0.5, 0.5)))
            .action(snap_picker("dynamic-move-bottom-right-wheel", "Dynamic Move Bottom Right", "move-down-right", reg(0.5, 0.5, 0.5, 0.5)))
            .action(picker_wheel("dynamic-custom-position-wheel", "Dynamic Custom Position", "move", custom_position_inputs(), |ctx, w| apply_custom_position(w, &ctx.inputs)));

        // ── Virtual Desktops & System ──
        // Shell objects / URIs / programs through ShellExecute; keystrokes only where
        // Windows has no API (see CLAUDE.md).
        p = p
            // No public API switches, creates or closes virtual desktops (the internal COM
            // interfaces change between Windows builds); Win+Ctrl chords are reserved by the shell.
            .action(off(keys_button("desktop-previous", "Previous Desktop", "chevrons-left", "ctrl win left")))
            .action(off(keys_button("desktop-next", "Next Desktop", "chevrons-right", "ctrl win right")))
            .action(off(keys_button("desktop-new", "New Desktop", "copy-plus", "ctrl win d")))
            .action(off(keys_button("desktop-close", "Close Desktop", "copy-x", "ctrl win f4")))
            .action(shell_button("task-view", "Task View", "layout-grid", "shell:::{3080F90E-D7AD-11D9-BD98-0000947B0257}"))
            .action(shell_button("show-desktop", "Show Desktop", "monitor", "shell:::{3080F90D-D7AD-11D9-BD98-0000947B0257}"))
            .action(shell_button("screen-snip", "Screen Snip", "scissors", "ms-screenclip:"))
            .action(shell_button("file-explorer", "File Explorer", "folder-open", "explorer.exe"))
            .action(shell_button("open-settings", "Windows Settings", "settings", "ms-settings:"))
            .action(shell_button("run-dialog", "Run Dialog", "square-terminal", "shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}"))
            // No API opens the emoji panel; Win+. is reserved by the shell.
            .action(off(keys_button("emoji-panel", "Emoji Panel", "smile", "win period")))
            .action(shell_button("task-manager", "Task Manager", "activity", "taskmgr.exe"))
            // A plain button (opens Task Manager) whose tile shows the chosen stat live.
            .action(
                shell_button("system-stats", "System Stats", "gauge", "taskmgr.exe")
                    .inputs(vec![input::select("stat", "Show", &[("cpu", "CPU"), ("gpu", "GPU"), ("memory", "Memory")]).with("default", "cpu")])
                    .live(std::time::Duration::from_secs(1), |ic| {
                        let (name, pct) = stats::read(&ic.input_str("stat"))?;
                        Ok(match pct {
                            Some(p) => Visual::new().label(format!("{name} {p:.0}%")).icon(stats::gauge(p)),
                            None => Visual::new().label(format!("{name} …")).no_icon(),
                        })
                    }),
            )
            // Wi-Fi / Bluetooth on-off through WinRT Radios (the same switch as Quick Settings).
            .action(
                Action::toggle("radio-toggle", "Wi-Fi / Bluetooth")
                    .icon("wifi")
                    .volatile()
                    .inputs(vec![input::select("radio", "Radio", &[("wifi", "Wi-Fi"), ("bluetooth", "Bluetooth")]).with("default", "wifi")])
                    .state("off", "Off", "toggle-left")
                    .state("on", "On", "toggle-right")
                    .initial_with(|ic| Some((if system::radio_on(&radio_of(&ic.inputs)).unwrap_or(false) { "on" } else { "off" }).into()))
                    .on_press(|ctx| {
                        let kind = radio_of(&ctx.inputs);
                        let on = system::set_radio(&kind, !system::radio_on(&kind)?)?;
                        ctx.fan_out_by(&["radio"], if on { "on" } else { "off" });
                        Ok(())
                    }),
            )
            .query("get-power-plans", |_| Ok(Value::Array(system::power_plans()?.into_iter().map(|(id, name)| json!({"value": id, "label": name})).collect())))
            .action(
                Action::toggle("power-plan", "Power Plan")
                    .icon("battery-charging")
                    .volatile()
                    .inputs(vec![input::query_select("plan", "Power plan", "get-power-plans", &[])])
                    .state("inactive", "Not Active", "battery")
                    .state("active", "Active", "battery-charging")
                    .initial_with(|ic| Some((if system::active_plan().is_ok_and(|a| a == ic.input_str("plan")) { "active" } else { "inactive" }).into()))
                    .on_press(|ctx| {
                        system::set_plan(&ctx.input_str("plan"))?;
                        ctx.fan_out_by(&["plan"], "active");
                        Ok(())
                    }),
            )
            .action(
                Action::wheel("power-plan-wheel", "Power Plans").icon("battery-charging").on_open(|ctx| {
                    let active = system::active_plan().ok();
                    let plans = system::power_plans().or_else(|e| ctx.fail(e.message().to_string()))?;
                    // The child id is the plan GUID itself, so no lookup table is needed.
                    Ok(plans.into_iter().take(16).map(|(id, name)| json!({"id": id, "label": name, "icon": if active.as_deref() == Some(id.as_str()) { "circle-check" } else { "battery" }})).collect())
                })
                .on_child_press(|ctx| system::set_plan(ctx.child_id.as_deref().unwrap_or(""))),
            )
            // Latency on the key, refreshed every 5 s; pressing pings now.
            .action(
                Action::button("ping", "Ping")
                    .icon("activity")
                    .inputs(vec![input::text("host", "Host").placeholder("1.1.1.1").default_value("1.1.1.1")])
                    .live(std::time::Duration::from_secs(5), |ic| Ok(Visual::new().label(ping_label(&ic.input_str("host")))))
                    .on_press(|ctx| {
                        ctx.set_label(ping_label(&ctx.input_str("host")));
                        Ok(())
                    }),
            )
            // Win+L can't be injected via SendInput, so lock through the API.
            .action(Action::button("lock-pc", "Lock PC").icon("lock").on_press(|_| win32::lock_workstation()))
            .action(Action::button("sleep-display", "Sleep Display").icon("moon").on_press(|_| win32::sleep_display()))
            .action(Action::button("text-snippet", "Text Snippet").icon("text-cursor-input").inputs(snippet_inputs()).on_press(|ctx| {
                // Placeholders ({selection}, {clipboard}, {date}…) are read before anything is
                // typed or copied, so `{clipboard}` is the user's clipboard, not the snippet.
                let text = ctx.expand(&ctx.input_str("text"))?;
                if text.is_empty() {
                    ctx.set_error("Add the snippet's text first");
                } else {
                    clipboard::type_text(&text);
                }
                Ok(())
            }));

        // ── Display brightness (per monitor) ──
        p = p
            .query("brightness-displays", |q| {
                let list = brightness::monitors().or_else(|e| q.fail(e.message().to_string()))?;
                let mut opts = vec![json!({"value": BRIGHTNESS_ALL, "label": "All displays"})];
                opts.extend(list.into_iter().map(|m| json!({"value": m.id, "label": if m.internal { format!("{} (built-in)", m.name) } else { m.name }})));
                Ok(Value::Array(opts))
            })
            .slider_and_dial(
                Action::slider("brightness", "Display Brightness", 0.0, 100.0)
                    .icon("sun")
                    .unit("%")
                    .inputs(vec![brightness_display_input(), input::text("step", "Step (%)").placeholder("5").default_value("5")])
                    .live(std::time::Duration::from_secs(5), |ic| Ok(Visual::new().state(brightness_first(&ic.inputs)?.round())))
                    .on_adjust(|ctx| {
                        let target = match ctx.value {
                            Some(v) => v,
                            None => brightness_first(&ctx.inputs)? + ctx.input_f64("step").filter(|s| *s > 0.0).unwrap_or(5.0) * ctx.delta.unwrap_or(0.0),
                        }
                        .round()
                        .clamp(0.0, 100.0);
                        for id in brightness_targets(&ctx.inputs)? {
                            brightness::set(&id, target)?;
                        }
                        ctx.fan_out_by(&["display"], target);
                        Ok(())
                    }),
                |d| d,
            )
            .action(
                Action::button("set-brightness", "Set Display Brightness")
                    .icon("sun")
                    .inputs(vec![brightness_display_input(), input::text("value", "Brightness (%)").placeholder("50").default_value("50")])
                    .on_press(|ctx| {
                        let Some(v) = ctx.input_f64("value").filter(|v| (0.0..=100.0).contains(v)) else {
                            return ctx.fail("Brightness must be 0–100");
                        };
                        for id in brightness_targets(&ctx.inputs)? {
                            brightness::set(&id, v.round())?;
                        }
                        Ok(())
                    }),
            );

        // ── Clipboard History ──
        p.action(off(
            Action::wheel("clipboard-history-wheel", "Clipboard History").icon("clipboard-list").on_open(|ctx| {
                let history = clipboard::list_history().or_else(|e| ctx.fail(e.message().to_string()))?;
                log(format!("historyEnabled: {}, items: {}", history.enabled, history.items.len()));
                if !history.enabled {
                    return ctx.fail("Clipboard history is off — enable it in Settings > System > Clipboard");
                }
                if history.items.is_empty() {
                    return ctx.fail("Clipboard history is empty");
                }
                let mut map = HashMap::new();
                let slices = history
                    .items
                    .iter()
                    .enumerate()
                    .map(|(i, it)| {
                        let child = format!("c{i}");
                        map.insert(child.clone(), it.id.clone());
                        // Image entries carry their own thumbnail data URI; wheel slices can only use Lucide names or data: URIs.
                        let icon = match (it.kind, &it.icon) {
                            ("image", Some(uri)) => uri.clone(),
                            ("files", _) => "folder".into(),
                            _ => "clipboard".into(),
                        };
                        json!({"id": child, "label": it.label, "icon": icon})
                    })
                    .collect();
                *CLIPBOARD_IDS.lock().unwrap() = Some(map);
                Ok(slices)
            })
            .on_child_press(|ctx| {
                let id = CLIPBOARD_IDS.lock().unwrap().as_ref().and_then(|m| m.get(ctx.child_id.as_deref().unwrap_or("")).cloned());
                let Some(id) = id else {
                    ctx.set_error("That clipboard item is no longer available");
                    return Ok(());
                };
                clipboard::apply_history_item(&id)?;
                // Paste targets whatever window currently has focus — no window switch.
                clipboard::send_paste();
                Ok(())
            }),
        ))
        .run()
    }

    static CLIPBOARD_IDS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    /// Named regions shared with the snap buttons.
    fn region_of(name: &str) -> Option<Region> {
        Some(match name {
            "left-half" => reg(0.0, 0.0, 0.5, 1.0),
            "right-half" => reg(0.5, 0.0, 0.5, 1.0),
            "top-half" => reg(0.0, 0.0, 1.0, 0.5),
            "bottom-half" => reg(0.0, 0.5, 1.0, 0.5),
            "top-left" => reg(0.0, 0.0, 0.5, 0.5),
            "top-right" => reg(0.5, 0.0, 0.5, 0.5),
            "bottom-left" => reg(0.0, 0.5, 0.5, 0.5),
            "bottom-right" => reg(0.5, 0.5, 0.5, 0.5),
            "left-third" => reg(0.0, 0.0, 1.0 / 3.0, 1.0),
            "center-third" => reg(1.0 / 3.0, 0.0, 1.0 / 3.0, 1.0),
            "right-third" => reg(2.0 / 3.0, 0.0, 1.0 / 3.0, 1.0),
            _ => return None,
        })
    }

    fn move_app_inputs() -> Vec<Value> {
        let custom = json!({"key": "position", "equals": "custom"});
        let mut v = vec![
            input::query_combobox("app", "App", "get-open-apps"),
            input::select(
                "position",
                "Position",
                &[
                    ("left-half", "Left half"),
                    ("right-half", "Right half"),
                    ("top-half", "Top half"),
                    ("bottom-half", "Bottom half"),
                    ("top-left", "Top left"),
                    ("top-right", "Top right"),
                    ("bottom-left", "Bottom left"),
                    ("bottom-right", "Bottom right"),
                    ("left-third", "Left third"),
                    ("center-third", "Center third"),
                    ("right-third", "Right third"),
                    ("center", "Center"),
                    ("maximize", "Maximize"),
                    ("minimize", "Minimize"),
                    ("custom", "Custom position"),
                ],
            )
            .with("default", "left-half"),
        ];
        // Custom X/Y/W/H (the first entry is the monitor select, which every position uses).
        let mut extra = custom_position_inputs().into_iter();
        v.extend(extra.next());
        v.extend(extra.map(|i| i.with("showIf", custom.clone())));
        v
    }

    fn radio_of(inputs: &Value) -> String {
        if inputs["radio"] == "bluetooth" { "bluetooth" } else { "wifi" }.into()
    }

    fn ping_label(host: &str) -> String {
        match system::ping(host, 2000) {
            Ok(Some(ms)) => format!("{ms} ms"),
            Ok(None) => "Timeout".into(),
            Err(e) => knobdeck_sdk::fit(e.message(), 12),
        }
    }

    /// The `device` value meaning "whatever Windows' default device is right now".
    const DEFAULT_DEVICE: &str = "__default__";

    fn mute_state(muted: bool) -> &'static str {
        if muted {
            "muted"
        } else {
            "unmuted"
        }
    }

    fn is_input(inputs: &Value) -> bool {
        inputs["flow"] == "input"
    }

    fn flow_input() -> Value {
        input::select("flow", "Type", &[("output", "Playback (speakers, headphones)"), ("input", "Recording (microphones)")]).with("default", "output")
    }

    fn device_input() -> Value {
        input::query_select("device", "Device", "get-audio-devices", &["flow"]).with("default", DEFAULT_DEVICE)
    }

    fn roles_input() -> Value {
        input::select("roles", "Set as", &[("all", "Default and communications device"), ("default", "Default device only"), ("communications", "Communications device only")]).with("default", "all")
    }

    /// Options for a device select; `with_default` adds "the current default device" first.
    fn device_options(inputs: &Value, with_default: bool) -> Result<Value> {
        let mut opts = vec![];
        if with_default {
            opts.push(json!({"value": DEFAULT_DEVICE, "label": "Default device"}));
        }
        opts.extend(audio::devices(is_input(inputs))?.into_iter().map(|d| json!({"value": d.id, "label": d.name})));
        Ok(Value::Array(opts))
    }

    static DEVICE_IDS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    /// A wheel of the active devices; pressing one makes it the default (all roles), like mac-tools.
    fn device_wheel(id: &'static str, label: &str, icon: &'static str, input: bool) -> Action {
        Action::wheel(id, label)
            .icon(icon)
            .on_open(move |ctx| {
                let list = audio::devices(input).or_else(|e| ctx.fail(e.message().to_string()))?;
                if list.is_empty() {
                    return ctx.fail(if input { "No microphones found" } else { "No playback devices found" });
                }
                let current = audio::default_device(input, audio::Roles::All.probe());
                let mut map = DEVICE_IDS.lock().unwrap();
                let map = map.get_or_insert_with(HashMap::new);
                map.retain(|k, _| !k.starts_with(id));
                Ok(list
                    .into_iter()
                    .take(16)
                    .enumerate()
                    .map(|(i, d)| {
                        let child = format!("{id}-{i}");
                        let icon = if current.as_deref() == Some(d.id.as_str()) { "circle-check" } else { icon };
                        map.insert(child.clone(), d.id);
                        json!({"id": child, "label": d.name, "icon": icon})
                    })
                    .collect())
            })
            .on_child_press(move |ctx| {
                let dev = DEVICE_IDS.lock().unwrap().as_ref().and_then(|m| m.get(ctx.child_id.as_deref().unwrap_or("")).cloned());
                match dev {
                    Some(d) => audio::set_default(&d, audio::Roles::All),
                    None => ctx.fail("That device is no longer available"),
                }
            })
    }

    fn app_volume_step(id: &str, label: &str, sign: f64) -> Action {
        Action::button(id, label)
            .icon("volume-2")
            .inputs(vec![app_select_input(), input::text("step", "Step (%)").placeholder("5").default_value("5")])
            .on_press(move |ctx| {
                let exe = resolve_app_exe(&ctx.inputs)?;
                let step = input_int(&ctx.inputs, "step").unwrap_or(5);
                if audio::adjust_app_volume(&exe, step as f64 * sign)?.is_none() {
                    ctx.set_error(no_session(&exe));
                }
                Ok(())
            })
    }

    /// A button that opens a shell target (URI, `shell:::{CLSID}`, program).
    fn shell_button(id: &str, label: &str, icon: &str, target: &'static str) -> Action {
        Action::button(id, label).icon(icon).on_press(move |_| win32::shell_open(target))
    }

    /// Actions kept in the code but offered on no OS (CLAUDE.md rule 1): keybind-based, or not
    /// reliable for every app. An empty `platforms` means "every OS", so this names none.
    const DISABLED: &[&str] = &["none"];

    fn off(a: Action) -> Action {
        a.platforms(DISABLED)
    }

    /// A button that presses a Windows shell shortcut through the host. Last
    /// resort only: use it when no API or shell target does the job (see CLAUDE.md).
    fn keys_button(id: &str, label: &str, icon: &str, keys: &'static str) -> Action {
        Action::button(id, label).icon(icon).on_press(move |_| knobdeck_sdk::send_keys(keys))
    }

    fn snippet_inputs() -> Vec<Value> {
        vec![input::textarea("text", "Text").accepts_placeholders()]
    }

    fn center_button(id: &str, label: &str) -> Action {
        Action::button(id, label).icon("focus").inputs(vec![monitor_input()]).on_press(|ctx| {
            let hwnd = win32::target_window()?;
            win32::center_window(hwnd, work_of(hwnd, &ctx.inputs)?)
        })
    }
}

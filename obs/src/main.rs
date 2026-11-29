//! OBS Studio plugin for KnobDeck — controls OBS via obs-websocket v5.
//!
//! Config: run the plugin setup flow (or set OBS_HOST / OBS_PORT / OBS_PASSWORD in the environment).

mod obs_ws;

use knobdeck_sdk::input::{self, InputExt};
use knobdeck_sdk::{env_or, json, load_env, log, Action, Ctx, Plugin, Result, Runtime, Value, Visual};
use obs_ws::{call, connected};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Default, Clone)]
struct Cache {
    recording: bool,
    record_paused: bool,
    streaming: bool,
    vcam: bool,
    replay_buffer: bool,
    studio_mode: bool,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    recording: false,
    record_paused: false,
    streaming: false,
    vcam: false,
    replay_buffer: false,
    studio_mode: false,
});
/// instanceId → (actionId, inputs); filled by `initial` at sync time and refreshed on press.
static INSTANCES: Mutex<Option<HashMap<String, (String, Value)>>> = Mutex::new(None);
/// instanceId → scene item id, for matching SceneItemEnableStateChanged.
static SCENE_ITEM_IDS: Mutex<Option<HashMap<String, i64>>> = Mutex::new(None);
static RT: OnceLock<Runtime> = OnceLock::new();
/// (current, previous) program scene, for "Previous Scene".
static PROGRAM: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));

/// Record a program-scene change and show the scene to go back to on "Previous Scene" keys.
fn program_changed(scene: &str) {
    let previous = {
        let mut p = PROGRAM.lock().unwrap();
        if p.0.as_deref() == Some(scene) {
            return;
        }
        let old = p.0.replace(scene.to_string());
        if old.is_some() {
            p.1 = old;
        }
        p.1.clone()
    };
    if let (Some(rt), Some(prev)) = (RT.get(), previous) {
        rt.notify_visual("previous-scene", Visual::new().label(prev));
    }
}

/// OBS's mixer fader is not linear in amplitude; a cubic curve keeps the dial's middle audible
/// (50% ≈ -18 dB) instead of crowding all the change into the top few percent.
fn percent_from_mul(mul: f64) -> f64 {
    (mul.max(0.0).cbrt() * 100.0).round()
}

fn mul_from_percent(pct: f64) -> f64 {
    (pct.clamp(0.0, 100.0) / 100.0).powi(3)
}

#[test]
fn volume_curve_round_trips() {
    for p in [0.0, 1.0, 37.0, 50.0, 100.0] {
        assert_eq!(percent_from_mul(mul_from_percent(p)), p);
    }
    assert!((mul_from_percent(50.0) - 0.125).abs() < 1e-9);
    assert_eq!(mul_from_percent(150.0), 1.0);
}

fn input_volume_percent(source: &str) -> Result<f64> {
    Ok(percent_from_mul(call("GetInputVolume", json!({"inputName": source}))?["inputVolumeMul"].as_f64().unwrap_or(0.0)))
}

fn pick(b: bool, yes: &'static str, no: &'static str) -> &'static str {
    if b {
        yes
    } else {
        no
    }
}

fn register(instance_id: &str, action: &str, inputs: &Value) {
    INSTANCES.lock().unwrap().get_or_insert_with(HashMap::new).insert(instance_id.into(), (action.into(), inputs.clone()));
}

fn instances() -> Vec<(String, String, Value)> {
    INSTANCES.lock().unwrap().iter().flatten().map(|(i, (a, v))| (i.clone(), a.clone(), v.clone())).collect()
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn parse_int(text: &str) -> Option<i64> {
    let t = text.trim();
    let end = t.char_indices().take_while(|&(i, c)| c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))).last().map(|(i, c)| i + c.len_utf8())?;
    t[..end].parse().ok()
}

fn notify_globals() {
    let Some(rt) = RT.get() else { return };
    let c = CACHE.lock().unwrap().clone();
    rt.notify("record", pick(c.recording, "recording", "stopped"));
    rt.notify("record-pause", pick(c.record_paused, "paused", "recording"));
    rt.notify("stream", pick(c.streaming, "streaming", "stopped"));
    rt.notify("virtual-cam", pick(c.vcam, "on", "off"));
    rt.notify("replay-buffer", pick(c.replay_buffer, "active", "stopped"));
    rt.notify("studio-mode", pick(c.studio_mode, "on", "off"));
}

/// Fetch all global statuses and push them to placed instances.
fn sync_obs_state() {
    if !connected() {
        return;
    }
    // Fetch first (blocking calls), then store, so events never wait on a held lock.
    let ok = |t: &str| call(t, json!({})).ok();
    let (rec, stream, vcam, rb, studio) =
        (ok("GetRecordStatus"), ok("GetStreamStatus"), ok("GetVirtualCamStatus"), ok("GetReplayBufferStatus"), ok("GetStudioModeEnabled"));
    if let Some(scene) = ok("GetCurrentProgramScene").and_then(|r| r["currentProgramSceneName"].as_str().map(String::from)) {
        program_changed(&scene);
    }
    {
        let mut c = CACHE.lock().unwrap();
        if let Some(r) = rec {
            c.recording = r["outputActive"].as_bool().unwrap_or(false);
            c.record_paused = r["outputPaused"].as_bool().unwrap_or(false);
        }
        if let Some(r) = stream {
            c.streaming = r["outputActive"].as_bool().unwrap_or(false);
        }
        if let Some(r) = vcam {
            c.vcam = r["outputActive"].as_bool().unwrap_or(false);
        }
        if let Some(r) = rb {
            c.replay_buffer = r["outputActive"].as_bool().unwrap_or(false);
        }
        if let Some(r) = studio {
            c.studio_mode = r["studioModeEnabled"].as_bool().unwrap_or(false);
        }
    }
    if RT.get().is_some() {
        notify_globals();
        sync_per_instance_states();
    }
}

/// Per-instance toggles (source-visibility, audio-mixer, filter) query their actual state.
fn sync_per_instance_states() {
    let Some(rt) = RT.get() else { return };
    for (iid, action, inputs) in instances() {
        let r: Result = (|| {
            match action.as_str() {
                "source-visibility" => {
                    if s(&inputs, "scene").is_empty() || s(&inputs, "source").is_empty() {
                        return Ok(());
                    }
                    let id = call("GetSceneItemId", json!({"sceneName": inputs["scene"], "sourceName": inputs["source"]}))?["sceneItemId"].as_i64().unwrap_or(0);
                    SCENE_ITEM_IDS.lock().unwrap().get_or_insert_with(HashMap::new).insert(iid.clone(), id);
                    let enabled = call("GetSceneItemEnabled", json!({"sceneName": inputs["scene"], "sceneItemId": id}))?["sceneItemEnabled"].as_bool().unwrap_or(true);
                    rt.set_state(&iid, pick(enabled, "visible", "hidden"));
                }
                "audio-mixer" => {
                    if s(&inputs, "source").is_empty() {
                        return Ok(());
                    }
                    let muted = call("GetInputMute", json!({"inputName": inputs["source"]}))?["inputMuted"].as_bool().unwrap_or(false);
                    rt.set_state(&iid, pick(muted, "muted", "unmuted"));
                }
                "source-volume" => {
                    if s(&inputs, "source").is_empty() {
                        return Ok(());
                    }
                    rt.set_state(&iid, input_volume_percent(s(&inputs, "source"))?);
                }
                "filter" => {
                    if s(&inputs, "source").is_empty() || s(&inputs, "filter").is_empty() {
                        return Ok(());
                    }
                    let on = call("GetSourceFilter", json!({"sourceName": inputs["source"], "filterName": inputs["filter"]}))?["filterEnabled"].as_bool().unwrap_or(true);
                    rt.set_state(&iid, pick(on, "enabled", "disabled"));
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = r {
            log(format!("OBS: syncPerInstanceStates({iid}): {e}"));
        }
    }
}

fn on_closed() {
    *CACHE.lock().unwrap() = Cache::default();
    notify_globals();
}

fn on_event(name: &str, d: &Value) {
    let flag = |k: &str| d[k].as_bool().unwrap_or(false);
    match name {
        "RecordStateChanged" => {
            let mut c = CACHE.lock().unwrap();
            c.recording = flag("outputActive");
            c.record_paused = flag("outputPaused");
            drop(c);
            if let Some(rt) = RT.get() {
                rt.notify("record", pick(flag("outputActive"), "recording", "stopped"));
                rt.notify("record-pause", pick(flag("outputPaused"), "paused", "recording"));
            }
        }
        "StreamStateChanged" => {
            CACHE.lock().unwrap().streaming = flag("outputActive");
            if let Some(rt) = RT.get() {
                rt.notify("stream", pick(flag("outputActive"), "streaming", "stopped"));
            }
        }
        "VirtualcamStateChanged" => {
            CACHE.lock().unwrap().vcam = flag("outputActive");
            if let Some(rt) = RT.get() {
                rt.notify("virtual-cam", pick(flag("outputActive"), "on", "off"));
            }
        }
        "ReplayBufferStateChanged" => {
            CACHE.lock().unwrap().replay_buffer = flag("outputActive");
            if let Some(rt) = RT.get() {
                rt.notify("replay-buffer", pick(flag("outputActive"), "active", "stopped"));
            }
        }
        "StudioModeStateChanged" => {
            CACHE.lock().unwrap().studio_mode = flag("studioModeEnabled");
            if let Some(rt) = RT.get() {
                rt.notify("studio-mode", pick(flag("studioModeEnabled"), "on", "off"));
            }
        }
        "SceneItemEnableStateChanged" => {
            let Some(rt) = RT.get() else { return };
            let ids = SCENE_ITEM_IDS.lock().unwrap().clone().unwrap_or_default();
            for (iid, action, inputs) in instances() {
                if action == "source-visibility" && s(&inputs, "scene") == s(d, "sceneName") && ids.get(&iid) == d["sceneItemId"].as_i64().as_ref() {
                    rt.set_state(&iid, pick(flag("sceneItemEnabled"), "visible", "hidden"));
                }
            }
        }
        "InputMuteStateChanged" => {
            let Some(rt) = RT.get() else { return };
            for (iid, action, inputs) in instances() {
                if action == "audio-mixer" && s(&inputs, "source") == s(d, "inputName") {
                    rt.set_state(&iid, pick(flag("inputMuted"), "muted", "unmuted"));
                }
            }
        }
        "CurrentProgramSceneChanged" => program_changed(s(d, "sceneName")),
        "InputVolumeChanged" => {
            let Some(rt) = RT.get() else { return };
            let pct = percent_from_mul(d["inputVolumeMul"].as_f64().unwrap_or(0.0));
            for (iid, action, inputs) in instances() {
                if action == "source-volume" && s(&inputs, "source") == s(d, "inputName") {
                    rt.set_state(&iid, pct);
                }
            }
        }
        "SourceFilterEnableStateChanged" => {
            let Some(rt) = RT.get() else { return };
            for (iid, action, inputs) in instances() {
                if action == "filter" && s(&inputs, "source") == s(d, "sourceName") && s(&inputs, "filter") == s(d, "filterName") {
                    rt.set_state(&iid, pick(flag("filterEnabled"), "enabled", "disabled"));
                }
            }
        }
        _ => {}
    }
}

fn require_obs(ctx: &Ctx) -> Result {
    if connected() {
        return Ok(());
    }
    ctx.fail("OBS is not connected. Is OBS running with WebSocket enabled?")
}

fn require_input(ctx: &Ctx, key: &str, msg: &str) -> Result<String> {
    match ctx.input_str(key) {
        v if v.is_empty() => ctx.fail(msg),
        v => Ok(v),
    }
}

/// Global on/off toggle: pressing calls `stop` when the current state is `active_state`, else `start`.
fn global_toggle(id: &str, label: &str, icon: &str, states: [(&str, &str, &str); 2], start: &'static str, stop: &'static str, initial: fn(&Cache) -> bool) -> Action {
    let mut a = Action::toggle(id, label).icon(icon);
    for (v, l, i) in states {
        a = a.state(v, l, i);
    }
    let (off, on) = (states[0].0.to_string(), states[1].0.to_string());
    let on2 = on.clone();
    a.initial_with(move |_| Some(if initial(&CACHE.lock().unwrap()) { on2.clone() } else { off.clone() })).on_press(move |ctx| {
        require_obs(ctx)?;
        // State is pushed by the corresponding *StateChanged event.
        call(if ctx.state.as_deref() == Some(&on) { stop } else { start }, json!({}))?;
        Ok(())
    })
}

/// A button taking one call with fixed params.
fn simple_button(id: &str, label: &str, icon: &str, request: &'static str) -> Action {
    Action::button(id, label).icon(icon).on_press(move |ctx| {
        require_obs(ctx)?;
        call(request, json!({})).map(|_| ())
    })
}

/// A button picking one named thing via a query-backed select, then applying it.
#[allow(clippy::too_many_arguments)]
fn select_button(id: &str, label: &str, icon: &str, key: &'static str, query: &str, missing: &'static str, request: &'static str, param: &'static str) -> Action {
    Action::button(id, label).icon(icon).inputs(vec![input::query_select(key, label, query, &[])]).on_press(move |ctx| {
        require_obs(ctx)?;
        let v = require_input(ctx, key, missing)?;
        call(request, json!({ param: v })).map(|_| ())
    })
}

fn names(v: &Value, list: &str, key: &str) -> Vec<Value> {
    v[list].as_array().map(|a| a.iter().map(|i| json!({"value": i[key], "label": i[key]})).collect()).unwrap_or_default()
}

fn name_list(v: &Value, list: &str) -> Vec<Value> {
    v[list].as_array().map(|a| a.iter().map(|i| json!({"value": i, "label": i})).collect()).unwrap_or_default()
}

fn query(f: impl Fn(&knobdeck_sdk::QueryCtx) -> Result<Vec<Value>> + Send + Sync + 'static) -> impl Fn(&knobdeck_sdk::QueryCtx) -> Result<Value> + Send + Sync + 'static {
    move |ctx| {
        if !connected() {
            return Err(knobdeck_sdk::Error::msg("OBS is not connected"));
        }
        f(ctx).map(Value::Array)
    }
}

/// Scenes reversed so the top scene in OBS appears first.
fn scenes() -> Result<Vec<Value>> {
    let mut list = names(&call("GetSceneList", json!({}))?, "scenes", "sceneName");
    list.reverse();
    Ok(list)
}

/// Whether the connected obs-websocket knows `request` (from GetVersion's `availableRequests`).
fn supports(request: &str) -> Result<bool> {
    Ok(call("GetVersion", json!({}))?["availableRequests"].as_array().is_some_and(|a| a.iter().any(|r| r == request)))
}

/// Text sources: `text_gdiplus` (Windows) and `text_ft2_source` (macOS / Linux), any `_vN`.
fn is_text_kind(unversioned: &str, kind: &str) -> bool {
    let k = if unversioned.is_empty() { kind } else { unversioned };
    k.starts_with("text_gdiplus") || k.starts_with("text_ft2_source")
}

/// `HH:MM:SS.mmm` → `HH:MM:SS` (`MM:SS` under an hour).
fn short_timecode(tc: &str) -> String {
    let t = tc.split('.').next().unwrap_or(tc);
    match t.strip_prefix("00:") {
        Some(rest) if rest.len() == 5 => rest.to_string(),
        _ => t.to_string(),
    }
}

/// The time tile for GetStreamStatus / GetRecordStatus.
fn output_time_visual(record: bool, st: &Value) -> Visual {
    let active = st["outputActive"].as_bool().unwrap_or(false);
    if !active {
        return Visual::new().state("off").label(if record { "Not recording" } else { "Offline" });
    }
    let tc = short_timecode(s(st, "outputTimecode"));
    let prefix = match (record, st["outputPaused"].as_bool().unwrap_or(false), st["outputReconnecting"].as_bool().unwrap_or(false)) {
        (true, true, _) => "Paused",
        (true, false, _) => "REC",
        (false, _, true) => "Reconnecting",
        (false, _, false) => "LIVE",
    };
    Visual::new().state("on").label(format!("{prefix} {tc}"))
}

#[test]
fn output_time_reads_well() {
    assert_eq!(short_timecode("00:12:34.567"), "12:34");
    assert_eq!(short_timecode("01:02:03.004"), "01:02:03");
    assert_eq!(short_timecode(""), "");
    let v = output_time_visual(true, &json!({"outputActive": true, "outputPaused": false, "outputTimecode": "00:00:05.100"}));
    assert_eq!((v.state.as_deref(), v.label.as_deref()), (Some("on"), Some("REC 00:05")));
    let v = output_time_visual(true, &json!({"outputActive": true, "outputPaused": true, "outputTimecode": "02:00:00.000"}));
    assert_eq!(v.label.as_deref(), Some("Paused 02:00:00"));
    let v = output_time_visual(false, &json!({"outputActive": false}));
    assert_eq!((v.state.as_deref(), v.label.as_deref()), (Some("off"), Some("Offline")));
    assert!(is_text_kind("text_gdiplus", "text_gdiplus_v3"));
    assert!(is_text_kind("", "text_ft2_source_v2"));
    assert!(!is_text_kind("browser_source", "browser_source"));
}

fn main() {
    load_env();
    knobdeck_sdk::secrets::migrate_env(&["OBS_PASSWORD"]);
    let (host, port, password) = (env_or("OBS_HOST", "localhost"), env_or("OBS_PORT", "4455"), knobdeck_sdk::secrets::env_or_stored("OBS_PASSWORD"));

    // Kick off the first connection immediately so the cache may be warm by the first sync
    // (not under codegen, where Plugin::run() exits before anything is needed).
    if std::env::var("KNOBDECK_CODEGEN").as_deref() != Ok("1") {
        std::thread::spawn(move || obs_ws::run(host, port, password, sync_obs_state, on_event, on_closed));
    }

    Plugin::new(&format!("obs-{}", std::env::consts::OS), "OBS Studio")
        .version(env!("CARGO_PKG_VERSION"))
        .platforms(&[std::env::consts::OS]) // one package per OS
        .author("KnobDeck")
        .description("Control OBS Studio — record, stream, scenes, sources & more.")
        .icon("obs-logo.svg")
        .ack_timeout_ms(5000)
        .setup("obs-setup", Some("setup.html"))
        .on_ready(|rt| {
            let _ = RT.set(rt.clone());
            rt.log("OBS plugin ready");
            // Sync actual OBS states to all placed instances now that rt is available.
            sync_obs_state();
            Ok(())
        })
        // 1–2. Record, pause
        .action(global_toggle("record", "Record", "circle", [("stopped", "Record Off", "square"), ("recording", "Recording", "circle-dot")], "StartRecord", "StopRecord", |c| c.recording))
        .action(
            Action::toggle("record-pause", "Record Pause")
                .icon("circle-pause")
                .state("recording", "Recording", "play")
                .state("paused", "Paused", "pause")
                .initial_with(|_| Some(pick(CACHE.lock().unwrap().record_paused, "paused", "recording").into()))
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    call(if ctx.state.as_deref() == Some("paused") { "ResumeRecord" } else { "PauseRecord" }, json!({}))?;
                    Ok(())
                }),
        )
        // 3. Chapter marker
        .action(
            Action::button("chapter-marker", "Chapter Marker")
                .icon("bookmark-plus")
                .inputs(vec![input::text("chapterName", "Chapter Name").placeholder("Chapter 1")])
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    call("CreateRecordChapter", json!({"chapterName": ctx.input_str("chapterName")})).map(|_| ())
                }),
        )
        // 4–6. Stream, virtual cam, replay buffer
        .action(global_toggle("stream", "Stream", "radio-tower", [("stopped", "Offline", "circle"), ("streaming", "Live", "circle-dot")], "StartStream", "StopStream", |c| c.streaming))
        .action(global_toggle("virtual-cam", "Virtual Camera", "webcam", [("off", "Virtual Cam Off", "circle"), ("on", "Virtual Cam On", "circle-dot")], "StartVirtualCam", "StopVirtualCam", |c| c.vcam))
        .action(global_toggle("replay-buffer", "Replay Buffer", "history", [("stopped", "Buffer Off", "circle"), ("active", "Buffer On", "circle-dot")], "StartReplayBuffer", "StopReplayBuffer", |c| c.replay_buffer))
        .action(simple_button("replay-buffer-save", "Save Replay", "save", "SaveReplayBuffer"))
        // 8–10. Collection, profile, scene
        .action(select_button("scene-collection", "Scene Collection", "layers", "collection", "get-scene-collections", "No scene collection selected", "SetCurrentSceneCollection", "sceneCollectionName"))
        .action(select_button("profile", "Profile", "user-round", "profile", "get-profiles", "No profile selected", "SetCurrentProfile", "profileName"))
        .action(select_button("scene", "Scene", "layout-grid", "scene", "get-scenes", "No scene selected", "SetCurrentProgramScene", "sceneName"))
        // 11. Source visibility
        .action(
            Action::toggle("source-visibility", "Source Visibility")
                .icon("eye")
                .inputs(vec![
                    input::query_select("scene", "Scene", "get-scenes", &[]),
                    input::query_select("source", "Source", "get-scene-items", &["scene"]).with("showIf", json!({"key": "scene", "truthy": true})),
                ])
                .state("visible", "Visible", "eye")
                .state("hidden", "Hidden", "eye-off")
                .initial_with(|ic| {
                    register(&ic.instance_id, "source-visibility", &ic.inputs);
                    Some("visible".into()) // actual state pushed by on_ready → sync_per_instance_states()
                })
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    if ctx.input_str("scene").is_empty() || ctx.input_str("source").is_empty() {
                        return ctx.fail("Scene and Source must be configured");
                    }
                    register(&ctx.instance_id, "source-visibility", &ctx.inputs);
                    let id = call("GetSceneItemId", json!({"sceneName": ctx.inputs["scene"], "sourceName": ctx.inputs["source"]}))?["sceneItemId"].as_i64().unwrap_or(0);
                    SCENE_ITEM_IDS.lock().unwrap().get_or_insert_with(HashMap::new).insert(ctx.instance_id.clone(), id);
                    let enable = ctx.state.as_deref() != Some("visible");
                    call("SetSceneItemEnabled", json!({"sceneName": ctx.inputs["scene"], "sceneItemId": id, "sceneItemEnabled": enable}))?;
                    // Every key on this scene's source follows (OBS's own event confirms later).
                    ctx.fan_out_by(&["scene", "source"], pick(enable, "visible", "hidden"));
                    Ok(())
                }),
        )
        // 12. Audio mixer
        .action(
            Action::toggle("audio-mixer", "Audio Mixer")
                .icon("sliders-vertical")
                .inputs(vec![input::query_select("source", "Audio Source", "get-audio-inputs", &[])])
                .state("unmuted", "Unmuted", "volume-2")
                .state("muted", "Muted", "volume-x")
                .initial_with(|ic| {
                    register(&ic.instance_id, "audio-mixer", &ic.inputs);
                    Some("unmuted".into())
                })
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    let source = require_input(ctx, "source", "No audio source selected")?;
                    register(&ctx.instance_id, "audio-mixer", &ctx.inputs);
                    let muted = ctx.state.as_deref() != Some("muted");
                    call("SetInputMute", json!({"inputName": source, "inputMuted": muted}))?;
                    ctx.fan_out_by(&["source"], pick(muted, "muted", "unmuted"));
                    Ok(())
                }),
        )
        // 13. Media source control
        .action(
            Action::button("media-source-control", "Media Source Control")
                .icon("circle-play")
                .inputs(vec![
                    input::query_select("source", "Media Source", "get-media-sources", &[]),
                    input::select(
                        "action",
                        "Action",
                        &[
                            ("OBS_WEBSOCKET_MEDIA_INPUT_ACTION_PLAY", "Play"),
                            ("OBS_WEBSOCKET_MEDIA_INPUT_ACTION_PAUSE", "Pause"),
                            ("OBS_WEBSOCKET_MEDIA_INPUT_ACTION_STOP", "Stop"),
                            ("OBS_WEBSOCKET_MEDIA_INPUT_ACTION_RESTART", "Restart"),
                            ("OBS_WEBSOCKET_MEDIA_INPUT_ACTION_NEXT", "Next"),
                            ("OBS_WEBSOCKET_MEDIA_INPUT_ACTION_PREVIOUS", "Previous"),
                        ],
                    ),
                ])
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    let source = require_input(ctx, "source", "No media source selected")?;
                    let action = require_input(ctx, "action", "No action selected")?;
                    call("TriggerMediaInputAction", json!({"inputName": source, "mediaAction": action})).map(|_| ())
                }),
        )
        // 14. Studio mode
        .action(
            Action::toggle("studio-mode", "Studio Mode")
                .icon("square-split-horizontal")
                .state("off", "Studio Off", "circle")
                .state("on", "Studio On", "circle-dot")
                .initial_with(|_| Some(pick(CACHE.lock().unwrap().studio_mode, "on", "off").into()))
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    let enable = ctx.state.as_deref() != Some("on");
                    call("SetStudioModeEnabled", json!({"studioModeEnabled": enable}))?;
                    ctx.fan_out(pick(enable, "on", "off"));
                    Ok(())
                }),
        )
        // 15. Transition
        .action(
            Action::button("transition", "Transition")
                .icon("arrow-left-right")
                .inputs(vec![
                    input::query_select("transition", "Transition", "get-transitions", &[]),
                    input::text("duration", "Duration (ms)").placeholder("300"),
                ])
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    let t = require_input(ctx, "transition", "No transition selected")?;
                    call("SetCurrentSceneTransition", json!({"transitionName": t}))?;
                    if let Some(ms) = parse_int(&ctx.input_str("duration")) {
                        call("SetCurrentSceneTransitionDuration", json!({"transitionDuration": ms}))?;
                    }
                    Ok(())
                }),
        )
        // 16. Filter
        .action(
            Action::toggle("filter", "Filter")
                .icon("filter")
                .inputs(vec![
                    input::query_select("source", "Source", "get-sources", &[]),
                    input::query_select("filter", "Filter", "get-filters", &["source"]).with("showIf", json!({"key": "source", "truthy": true})),
                ])
                .state("enabled", "Filter On", "check")
                .state("disabled", "Filter Off", "x")
                .initial_with(|ic| {
                    register(&ic.instance_id, "filter", &ic.inputs);
                    Some("enabled".into())
                })
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    if ctx.input_str("source").is_empty() || ctx.input_str("filter").is_empty() {
                        return ctx.fail("Source and Filter must be configured");
                    }
                    register(&ctx.instance_id, "filter", &ctx.inputs);
                    let enable = ctx.state.as_deref() != Some("enabled");
                    call("SetSourceFilterEnabled", json!({"sourceName": ctx.inputs["source"], "filterName": ctx.inputs["filter"], "filterEnabled": enable}))?;
                    ctx.fan_out_by(&["source", "filter"], pick(enable, "enabled", "disabled"));
                    Ok(())
                }),
        )
        // 17. Screenshot
        .action(
            Action::button("screenshot", "Screenshot")
                .icon("camera")
                .inputs(vec![
                    input::query_select("source", "Source", "get-sources", &[]),
                    input::select("imageFormat", "Format", &[("png", "PNG"), ("jpg", "JPEG"), ("bmp", "BMP")]),
                    input::text("imagePath", "Save Path").placeholder("C:\\screenshots\\shot.png"),
                    input::text("imageWidth", "Width (px)").placeholder("1920"),
                    input::text("imageHeight", "Height (px)").placeholder("1080"),
                ])
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    let source = require_input(ctx, "source", "No source selected")?;
                    let format = match ctx.input_str("imageFormat") {
                        f if f.is_empty() => "png".to_string(),
                        f => f,
                    };
                    let mut params = json!({"sourceName": source, "imageFormat": format});
                    let path = ctx.input_str("imagePath");
                    if !path.is_empty() {
                        params["imageFilePath"] = path.into();
                    }
                    if let Some(w) = parse_int(&ctx.input_str("imageWidth")) {
                        params["imageWidth"] = w.into();
                    }
                    if let Some(h) = parse_int(&ctx.input_str("imageHeight")) {
                        params["imageHeight"] = h.into();
                    }
                    call("SaveSourceScreenshot", params).map(|_| ())
                }),
        )
        // 18. Studio-mode transition
        .action(simple_button("scene-transition", "Scene Transition", "arrow-right", "TriggerStudioModeTransition"))
        // 19. Previous scene (the key's label shows the scene it goes back to)
        .action(Action::button("previous-scene", "Previous Scene").icon("undo-2").on_press(|ctx| {
            require_obs(ctx)?;
            let Some(prev) = PROGRAM.lock().unwrap().1.clone() else {
                return ctx.fail("No previous scene yet — switch scenes once first");
            };
            call("SetCurrentProgramScene", json!({"sceneName": prev})).map(|_| ())
        }))
        // 20. Preview scene (Studio Mode)
        .action(select_button("preview-scene", "Preview Scene", "monitor-play", "scene", "get-scenes", "No scene selected", "SetCurrentPreviewScene", "sceneName"))
        // 21. Source volume (dial / slider), kept in sync with OBS's mixer
        .slider_and_dial(
            Action::slider("source-volume", "Source Volume", 0.0, 100.0)
                .icon("volume-2")
                .unit("%")
                .inputs(vec![input::query_select("source", "Audio Source", "get-audio-inputs", &[]), input::text("step", "Step (%)").placeholder("5").default_value("5")])
                .initial_with(|ic| {
                    register(&ic.instance_id, "source-volume", &ic.inputs);
                    let source = ic.input_str("source");
                    Some(if connected() && !source.is_empty() { input_volume_percent(&source).unwrap_or(0.0) } else { 0.0 }.to_string())
                })
                .on_adjust(|ctx| {
                    require_obs(ctx)?;
                    let source = require_input(ctx, "source", "No audio source selected")?;
                    register(&ctx.instance_id, "source-volume", &ctx.inputs);
                    let target = match ctx.value {
                        Some(v) => v,
                        None => input_volume_percent(&source)? + parse_int(&ctx.input_str("step")).unwrap_or(5) as f64 * ctx.delta.unwrap_or(0.0),
                    }
                    .round()
                    .clamp(0.0, 100.0);
                    call("SetInputVolume", json!({"inputName": source, "inputVolumeMul": mul_from_percent(target)}))?;
                    // Sliders on the same source follow; the step size doesn't matter.
                    ctx.fan_out_by(&["source"], target);
                    Ok(())
                }),
                |d| d,
            )
        // 22. Stats on the key (press opens nothing; it is a display)
        .action(
            Action::button("stats", "OBS Stats")
                .icon("gauge")
                .inputs(vec![input::select("stat", "Show", &[("cpu", "OBS CPU usage"), ("fps", "Frames per second"), ("dropped", "Dropped frames (output)"), ("skipped", "Skipped frames (render)")]).with("default", "cpu")])
                .live(std::time::Duration::from_secs(2), |ic| {
                    if !connected() {
                        return Ok(Visual::new().label("OBS offline"));
                    }
                    let st = call("GetStats", json!({}))?;
                    let n = |k: &str| st[k].as_f64().unwrap_or(0.0);
                    let pct = |a: f64, b: f64| if b > 0.0 { a / b * 100.0 } else { 0.0 };
                    Ok(Visual::new().label(match ic.input_str("stat").as_str() {
                        "fps" => format!("{:.0} FPS", n("activeFps")),
                        "dropped" => format!("Dropped {} ({:.1}%)", n("outputSkippedFrames"), pct(n("outputSkippedFrames"), n("outputTotalFrames"))),
                        "skipped" => format!("Skipped {} ({:.1}%)", n("renderSkippedFrames"), pct(n("renderSkippedFrames"), n("renderTotalFrames"))),
                        _ => format!("CPU {:.1}%", n("cpuUsage")),
                    }))
                }),
        )
        // 23. Browser source: refresh, optionally pointing it at a new URL first
        .action(
            Action::button("browser-source", "Browser Source")
                .icon("globe")
                .inputs(vec![input::query_select("source", "Browser Source", "get-browser-sources", &[]), input::text("url", "Set URL (optional)").placeholder("https://…")])
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    let source = require_input(ctx, "source", "No browser source selected")?;
                    let url = ctx.input_str("url");
                    if !url.trim().is_empty() {
                        // Changing the URL reloads the page itself.
                        return call("SetInputSettings", json!({"inputName": source, "inputSettings": {"url": url.trim()}})).map(|_| ());
                    }
                    call("PressInputPropertiesButton", json!({"inputName": source, "propertyName": "refreshnocache"})).map(|_| ())
                }),
        )
        // 24. Split the recording into a new file (obs-websocket 5.5 / OBS 30.2+)
        .action(Action::button("split-recording", "Split Recording").icon("scissors").on_press(|ctx| {
            require_obs(ctx)?;
            if !supports("SplitRecordFile")? {
                return ctx.fail("Split Recording needs OBS 30.2 or newer");
            }
            match call("SplitRecordFile", json!({})) {
                Err(_) if call("GetRecordStatus", json!({}))?["outputActive"] != true => ctx.fail("OBS is not recording"),
                // OBS splits only when Settings ▸ Output (Advanced) ▸ Recording ▸ Automatic File Splitting is on.
                Err(e) if e.to_string().contains("splitting") => ctx.fail("Turn on Automatic File Splitting in OBS first (Settings ▸ Output ▸ Advanced ▸ Recording; \"Only split manually\" is enough)"),
                r => r.map(|_| ()),
            }
        }))
        // 25. Set the text of a text source (placeholders expanded)
        .action(
            Action::button("set-text", "Set Text")
                .icon("type")
                .inputs(vec![input::query_select("source", "Text Source", "get-text-sources", &[]), input::textarea("text", "Text").placeholder("Now playing: {clipboard}").accepts_placeholders()])
                .on_press(|ctx| {
                    require_obs(ctx)?;
                    let source = require_input(ctx, "source", "No text source selected")?;
                    let text = ctx.expand(&ctx.input_str("text"))?;
                    call("SetInputSettings", json!({"inputName": source, "inputSettings": {"text": text}})).map(|_| ())
                }),
        )
        // 26. Stream / record time on the key
        .action(
            Action::toggle("output-time", "Stream / Record Time")
                .icon("timer")
                .inputs(vec![input::select("output", "Show", &[("stream", "Stream time"), ("record", "Recording time")]).with("default", "stream")])
                .state("off", "Off", "timer-off")
                .state("on", "On", "timer")
                .live(std::time::Duration::from_secs(1), |ic| {
                    if !connected() {
                        return Ok(Visual::new().state("off").label("OBS offline"));
                    }
                    let record = ic.input_str("output") == "record";
                    let st = call(if record { "GetRecordStatus" } else { "GetStreamStatus" }, json!({}))?;
                    Ok(output_time_visual(record, &st))
                })
                // A display: pressing does nothing to OBS (Record / Stream start and stop it).
                .on_press(|_| Ok(())),
        )
        .query("get-text-sources", query(|_| {
            // GDI+ text (Windows) and FreeType 2 text (macOS / Linux), any version.
            let all = call("GetInputList", json!({}))?;
            let text = all["inputs"].as_array().map(|a| a.iter().filter(|i| is_text_kind(s(i, "unversionedInputKind"), s(i, "inputKind"))).map(|i| json!({"value": i["inputName"], "label": i["inputName"]})).collect()).unwrap_or_default();
            Ok(text)
        }))
        .query("get-browser-sources", query(|_| Ok(names(&call("GetInputList", json!({"inputKind": "browser_source"}))?, "inputs", "inputName"))))
        // Queries
        .query("get-scenes", query(|_| scenes()))
        .query("get-scene-collections", query(|_| Ok(name_list(&call("GetSceneCollectionList", json!({}))?, "sceneCollections"))))
        .query("get-profiles", query(|_| Ok(name_list(&call("GetProfileList", json!({}))?, "profiles"))))
        .query("get-scene-items", query(|ctx| Ok(names(&call("GetSceneItemList", json!({"sceneName": ctx.inputs["scene"]}))?, "sceneItems", "sourceName"))))
        .query("get-sources", query(|_| {
            // All inputs + scenes (used by Filter and Screenshot).
            let mut out = names(&call("GetInputList", json!({}))?, "inputs", "inputName");
            let mut scenes = scenes()?;
            for s in &mut scenes {
                s["label"] = format!("[Scene] {}", s["value"].as_str().unwrap_or("")).into();
            }
            out.extend(scenes);
            Ok(out)
        }))
        .query("get-audio-inputs", query(|_| Ok(names(&call("GetInputList", json!({}))?, "inputs", "inputName"))))
        .query("get-media-sources", query(|_| {
            // Media file and VLC sources (used by Media Source Control).
            let mut out = vec![];
            for kind in ["ffmpeg_source", "vlc_source"] {
                if let Ok(r) = call("GetInputList", json!({"inputKind": kind})) {
                    out.extend(names(&r, "inputs", "inputName"));
                }
            }
            Ok(out)
        }))
        .query("get-transitions", query(|_| Ok(names(&call("GetSceneTransitionList", json!({}))?, "transitions", "transitionName"))))
        .query("get-filters", query(|ctx| Ok(names(&call("GetSourceFilterList", json!({"sourceName": ctx.inputs["source"]}))?, "filters", "filterName"))))
        .run()
}

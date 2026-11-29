//! A simulated deck for development: `SD_DEVICES_SIM=1` (or a port number) makes the plugin offer
//! one fake device whose keys and strip are shown on a local web page (127.0.0.1), where you can
//! press keys, turn and press dials, tap the strip and unplug / plug it back in. It goes through
//! the same `Device` trait as the real USB module, so the whole plugin runs unchanged.
//! The page has two layers at the device's own pixel size: what the USB side sent (the exact
//! JPEGs, nothing rebuilt from the host's data) and a mock-up body over it (`mockup.rs`); each
//! can be switched off.
//! Test tool only: nothing here runs unless the variable is set.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::device::{Device, Gone, Input};
use crate::manager::Bus;
use crate::spec::{Spec, MODELS};

const SERIAL: &str = "SIM-0001";

struct State {
    spec: Spec,
    keys: Vec<Option<Vec<u8>>>,
    sections: Vec<Option<Vec<u8>>>,
    brightness: u8,
    inputs: std::collections::VecDeque<Input>,
    plugged: bool,
    /// Bumped on every picture / state change; the page polls it.
    version: u64,
}

type Shared = Arc<Mutex<State>>;

/// The simulated device the manager drives.
struct SimDevice(Shared);

impl Device for SimDevice {
    fn spec(&self) -> Spec {
        self.0.lock().unwrap().spec
    }
    fn serial(&self) -> String {
        SERIAL.to_owned()
    }
    fn set_key(&mut self, index: usize, jpeg: &[u8]) -> Result<(), Gone> {
        let mut s = self.0.lock().unwrap();
        if !s.plugged {
            return Err(Gone);
        }
        let slot = s.keys.get_mut(index).ok_or(Gone)?;
        *slot = Some(jpeg.to_vec());
        s.version += 1;
        Ok(())
    }
    fn set_section(&mut self, index: usize, jpeg: &[u8]) -> Result<(), Gone> {
        let mut s = self.0.lock().unwrap();
        if !s.plugged {
            return Err(Gone);
        }
        let slot = s.sections.get_mut(index).ok_or(Gone)?;
        *slot = Some(jpeg.to_vec());
        s.version += 1;
        Ok(())
    }
    fn set_brightness(&mut self, percent: u8) -> Result<(), Gone> {
        let mut s = self.0.lock().unwrap();
        s.brightness = percent;
        s.version += 1;
        Ok(())
    }
    fn next_input(&mut self, timeout: Duration) -> Result<Option<Input>, Gone> {
        {
            let mut s = self.0.lock().unwrap();
            if !s.plugged {
                return Err(Gone);
            }
            if let Some(i) = s.inputs.pop_front() {
                return Ok(Some(i));
            }
        }
        std::thread::sleep(timeout.min(Duration::from_millis(10)));
        Ok(None)
    }
}

/// The bus the plugin scans: the one simulated device, whenever it is plugged in and not yet known.
pub struct SimBus(Shared);

impl Bus for SimBus {
    fn scan(&mut self, known: &dyn Fn(&str) -> bool) -> Vec<Box<dyn Device>> {
        let plugged = self.0.lock().unwrap().plugged;
        if plugged && !known(SERIAL) {
            // A fresh device shows nothing yet, as after a real replug.
            let mut s = self.0.lock().unwrap();
            let spec = s.spec;
            s.keys = vec![None; spec.keys()];
            s.sections = vec![None; spec.dials];
            s.version += 1;
            drop(s);
            return vec![Box::new(SimDevice(self.0.clone()))];
        }
        Vec::new()
    }
}

/// `SD_DEVICES_SIM`: unset/empty/0 = off; a port number = that port; anything else = 7878.
pub fn port_from_env() -> Option<u16> {
    let v = std::env::var("SD_DEVICES_SIM").ok()?;
    match v.trim() {
        "" | "0" => None,
        p => Some(p.parse().unwrap_or(7878)),
    }
}

/// Start the web page and return the bus that offers the simulated device.
pub fn start(port: u16) -> Option<SimBus> {
    let spec = MODELS[0];
    let state: Shared = Arc::new(Mutex::new(State {
        spec,
        keys: vec![None; spec.keys()],
        sections: vec![None; spec.dials],
        brightness: 100,
        inputs: Default::default(),
        plugged: true,
        version: 1,
    }));
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            knobdeck_sdk::log(format!("sd-devices simulator: cannot listen on 127.0.0.1:{port}: {e}"));
            return None;
        }
    };
    knobdeck_sdk::log(format!("sd-devices simulator: open http://127.0.0.1:{port}/"));
    let shared = state.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let st = shared.clone();
            std::thread::spawn(move || {
                let _ = serve(stream, &st);
            });
        }
    });
    Some(SimBus(state))
}

fn serve(mut stream: TcpStream, st: &Shared) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf)?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let mut first = req.lines().next().unwrap_or("").split_whitespace();
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or("/"));
    let path = path.split('?').next().unwrap_or("/");
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let (code, ctype, body): (&str, &str, Vec<u8>) = match (method, parts.as_slice()) {
        ("GET", [""]) => ("200 OK", "text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
        ("GET", ["layout"]) => {
            let spec = st.lock().unwrap().spec;
            ("200 OK", "application/json", crate::mockup::layout(&spec).to_string().into_bytes())
        }
        ("GET", ["mockup.svg"]) => {
            let spec = st.lock().unwrap().spec;
            ("200 OK", "image/svg+xml", crate::mockup::svg(&spec).into_bytes())
        }
        ("GET", ["state"]) => {
            let s = st.lock().unwrap();
            let j = serde_json::json!({
                "v": s.version, "plugged": s.plugged, "model": s.spec.model,
                "cols": s.spec.key_cols, "rows": s.spec.key_rows, "dials": s.spec.dials,
                "key_px": s.spec.key_px, "section_px": [s.spec.section_px.0, s.spec.section_px.1],
                "brightness": s.brightness,
                "keys": s.keys.iter().map(Option::is_some).collect::<Vec<_>>(),
                "sections": s.sections.iter().map(Option::is_some).collect::<Vec<_>>(),
            });
            ("200 OK", "application/json", j.to_string().into_bytes())
        }
        ("GET", [kind @ ("key" | "section"), n]) => {
            let s = st.lock().unwrap();
            let list = if *kind == "key" { &s.keys } else { &s.sections };
            match n.parse::<usize>().ok().and_then(|i| list.get(i)).and_then(|o| o.clone()) {
                Some(j) => ("200 OK", "image/jpeg", j),
                None => ("404 Not Found", "text/plain", Vec::new()),
            }
        }
        ("POST", ["in", what, rest @ ..]) => {
            let nums: Vec<i32> = rest.iter().filter_map(|p| p.parse().ok()).collect();
            let input = match (*what, nums.as_slice()) {
                ("keydown", [i]) => Some(Input::KeyDown(*i as usize)),
                ("keyup", [i]) => Some(Input::KeyUp(*i as usize)),
                ("turn", [i, d]) => Some(Input::DialTurn(*i as usize, *d)),
                ("press", [i]) => Some(Input::DialPress(*i as usize)),
                ("tap", [i]) => Some(Input::StripTap(*i as usize)),
                _ => None,
            };
            match input {
                Some(i) => {
                    st.lock().unwrap().inputs.push_back(i);
                    ("200 OK", "text/plain", b"ok".to_vec())
                }
                None => ("400 Bad Request", "text/plain", Vec::new()),
            }
        }
        ("POST", ["plug", on]) => {
            let mut s = st.lock().unwrap();
            s.plugged = *on == "1";
            s.version += 1;
            ("200 OK", "text/plain", b"ok".to_vec())
        }
        _ => ("404 Not Found", "text/plain", Vec::new()),
    };
    write!(stream, "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(&body)
}

const PAGE: &str = r##"<!doctype html><meta charset="utf-8"><title>sd-devices simulator</title>
<style>
body{background:#16181c;color:#cfd3da;font:14px system-ui;margin:0;display:flex;flex-direction:column;align-items:center;gap:12px;padding:16px;user-select:none}
#bar{display:flex;gap:16px;align-items:center;flex-wrap:wrap;justify-content:center}
label{display:flex;gap:5px;align-items:center;cursor:pointer}
button{background:#2a2d33;color:#cfd3da;border:1px solid #3a3e46;border-radius:6px;padding:3px 9px;cursor:pointer}
#wrap{position:relative}
#stage{position:absolute;left:0;top:0;transform-origin:0 0}
#screens{position:absolute;inset:0}
#screens img,#screens div{position:absolute;display:block}
#screens .off{background:transparent}
#mock{position:absolute;inset:0;pointer-events:none}
#hit div{position:absolute}
.key{cursor:pointer}.key:active{outline:3px solid #6aa0ff}
.sec{cursor:pointer}
.knob{border-radius:50%;cursor:pointer;touch-action:none}.knob:active{outline:3px solid #6aa0ff}
#dialbtns{display:flex;gap:14px}.d{display:flex;gap:4px;align-items:center}
</style>
<div id="bar"><b id="model"></b><span id="status"></span><button id="plug"></button><span id="bright"></span>
<label><input type="checkbox" id="lscreens" checked> Screens (what the USB side sends)</label>
<label><input type="checkbox" id="lmock" checked> Device mock-up</label></div>
<div id="wrap"><div id="stage"><div id="screens"></div><img id="mock" src="/mockup.svg" alt=""><div id="hit"></div></div></div>
<div id="dialbtns"></div>
<p style="max-width:600px;opacity:.7;text-align:center">Layer 1 is the device's one 800 x 480 screen: the exact JPEGs the plugin writes (keys 120 x 120, strip sections 200 x 100) at their places on it. Layer 2 is a mock-up body over it. Keys: press and hold. Strip: click a section (= that dial's press). Knobs: click to press, scroll to turn.</p>
<script>
const $=id=>document.getElementById(id);let L=null,last=-1;
const post=u=>fetch(u,{method:'POST'});
function place(el,r){el.style.left=r.x+'px';el.style.top=r.y+'px';el.style.width=r.w+'px';el.style.height=r.h+'px'}
function fit(){if(!L)return;const k=Math.max(.2,Math.min((innerWidth-32)/L.w,(innerHeight-190)/L.h));
  $('stage').style.transform=`scale(${k})`;$('wrap').style.width=L.w*k+'px';$('wrap').style.height=L.h*k+'px'}
async function build(s){
  $('model').textContent=s.model;L=await (await fetch('/layout')).json();
  const st=$('stage');st.style.width=L.w+'px';st.style.height=L.h+'px';
  const scr=$('screens'),hit=$('hit');scr.innerHTML='';hit.innerHTML='';
  const bg=document.createElement('div');bg.style.background='#000';place(bg,L.screen);scr.appendChild(bg);
  L.keys.forEach((r,i)=>{const im=document.createElement('img');im.id='k'+i;im.className='off';place(im,r);scr.appendChild(im);
    const h=document.createElement('div');h.className='key';place(h,r);
    h.onmousedown=()=>{h.dataset.d=1;post('/in/keydown/'+i)};h.onmouseup=h.onmouseleave=()=>{if(h.dataset.d){delete h.dataset.d;post('/in/keyup/'+i)}};hit.appendChild(h)});
  L.sections.forEach((r,i)=>{const im=document.createElement('img');im.id='s'+i;im.className='off';place(im,r);scr.appendChild(im);
    const h=document.createElement('div');h.className='sec';place(h,r);h.onclick=()=>post('/in/tap/'+i);hit.appendChild(h)});
  const row=$('dialbtns');row.innerHTML='';
  L.dials.forEach((d,i)=>{const h=document.createElement('div');h.className='knob';place(h,{x:d.x-d.r,y:d.y-d.r,w:d.r*2,h:d.r*2});
    h.onclick=()=>post('/in/press/'+i);h.onwheel=ev=>{ev.preventDefault();post(`/in/turn/${i}/${ev.deltaY<0?1:-1}`)};hit.appendChild(h);
    const b=document.createElement('div');b.className='d';b.innerHTML=`<button>◀</button><span>dial ${i+1}</span><button>▶</button>`;
    const [l,r]=b.querySelectorAll('button');l.onclick=()=>post(`/in/turn/${i}/-1`);r.onclick=()=>post(`/in/turn/${i}/1`);row.appendChild(b)});
  fit();addEventListener('resize',fit)}
$('lscreens').onchange=e=>$('screens').style.visibility=e.target.checked?'visible':'hidden';
$('lmock').onchange=e=>$('mock').style.visibility=e.target.checked?'visible':'hidden';
async function tick(){
  try{const s=await (await fetch('/state')).json();
    if(!L)await build(s);
    $('status').textContent=s.plugged?'plugged in':'unplugged';$('plug').textContent=s.plugged?'Unplug':'Plug in';
    $('plug').onclick=()=>post('/plug/'+(s.plugged?0:1));$('bright').textContent='brightness '+s.brightness+'%';
    $('screens').style.opacity=s.brightness/100;
    if(s.v!==last){last=s.v;
      s.keys.forEach((on,i)=>{const el=$('k'+i);if(!el)return;if(on){el.className='';el.src=`/key/${i}?v=${s.v}`}else{el.className='off';el.removeAttribute('src')}});
      s.sections.forEach((on,i)=>{const el=$('s'+i);if(!el)return;if(on){el.className='';el.src=`/section/${i}?v=${s.v}`}else{el.className='off';el.removeAttribute('src')}})}
  }catch(e){$('status').textContent='plugin not reachable'}
  setTimeout(tick,250)}
tick();
</script>"##;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn http(port: u16, req: &str) -> Vec<u8> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(format!("{req} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn the_page_shows_what_the_plugin_draws_and_queues_what_you_click() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let mut bus = start(port).expect("listen");
        let mut devs = bus.scan(&|_| false);
        assert_eq!(devs.len(), 1);
        let dev = &mut devs[0];
        dev.set_key(1, &[0xff, 0xd8, 1, 2]).unwrap();
        let state = String::from_utf8_lossy(&http(port, "GET /state")).into_owned();
        assert!(state.contains("\"model\":\"Stream Deck +\"") && state.contains("[false,true,"));
        assert!(String::from_utf8_lossy(&http(port, "GET /layout")).contains("\"sections\"") && String::from_utf8_lossy(&http(port, "GET /mockup.svg")).contains("<svg"));
        assert!(http(port, "GET /key/1").ends_with(&[0xff, 0xd8, 1, 2]));
        assert!(String::from_utf8_lossy(&http(port, "GET /key/0")).starts_with("HTTP/1.1 404"));
        http(port, "POST /in/turn/2/-1");
        http(port, "POST /in/keydown/3");
        assert_eq!(dev.next_input(Duration::ZERO), Ok(Some(Input::DialTurn(2, -1))));
        assert_eq!(dev.next_input(Duration::ZERO), Ok(Some(Input::KeyDown(3))));
        // Unplugging ends the device; plugging back offers a fresh one.
        http(port, "POST /plug/0");
        assert_eq!(dev.next_input(Duration::ZERO), Err(Gone));
        assert!(bus.scan(&|_| false).is_empty());
        http(port, "POST /plug/1");
        assert_eq!(bus.scan(&|_| false).len(), 1);
    }
}

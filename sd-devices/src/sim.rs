//! A simulated deck for development: `SD_DEVICES_SIM=1` (or a port number) makes the plugin offer
//! one fake device whose keys and strip are shown on a local web page (127.0.0.1), where you can
//! press keys, turn and press dials, tap the strip and unplug / plug it back in. It goes through
//! the same `Device` trait as the real USB module, so the whole plugin runs unchanged.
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
body{background:#16181c;color:#cfd3da;font:14px system-ui;margin:24px}
#deck{display:inline-block;background:#0c0d10;border-radius:18px;padding:22px;border:1px solid #2a2d33}
#keys{display:grid;gap:12px}
.key{background:#000 center/cover;border-radius:10px;border:1px solid #2a2d33;cursor:pointer;user-select:none}
.key:active{outline:2px solid #6aa0ff}
#strip{display:grid;margin-top:14px;border-radius:8px;overflow:hidden;border:1px solid #2a2d33}
.sec{background:#000 center/cover;cursor:pointer}
#dials{display:grid;margin-top:12px}
.dial{display:flex;flex-direction:column;align-items:center;gap:6px}
.knob{width:62px;height:62px;border-radius:50%;background:#23262c;border:2px solid #3a3e46;cursor:pointer;touch-action:none}
.knob:active{border-color:#6aa0ff}
.row button{margin:0 3px}
#bar{margin-bottom:12px;display:flex;gap:14px;align-items:center}
</style>
<div id="bar"><b id="model"></b><span id="status"></span><button id="plug"></button><span id="bright"></span></div>
<div id="deck"><div id="keys"></div><div id="strip"></div><div id="dials"></div></div>
<p style="max-width:520px;opacity:.7">Keys: press and hold with the mouse. Strip: click a section (= that dial's press). Dials: scroll over the knob, use the arrows, or click it to press.</p>
<script>
const $=id=>document.getElementById(id);let cfg=null,last=-1;
const post=u=>fetch(u,{method:'POST'});
function build(s){
  cfg=s;$('model').textContent=s.model;
  const k=$('keys');k.innerHTML='';k.style.gridTemplateColumns=`repeat(${s.cols},${s.key_px*.8}px)`;k.style.gridAutoRows=s.key_px*.8+'px';
  for(let i=0;i<s.cols*s.rows;i++){const d=document.createElement('div');d.className='key';d.id='k'+i;
    d.onmousedown=()=>post('/in/keydown/'+i);d.onmouseup=d.onmouseleave=e=>{if(d.dataset.down){post('/in/keyup/'+i);delete d.dataset.down}};
    d.addEventListener('mousedown',()=>d.dataset.down=1);k.appendChild(d)}
  const w=s.section_px[0]*.8,h=s.section_px[1]*.8,cols=`repeat(${s.dials},${w}px)`;
  const st=$('strip'),dl=$('dials');st.innerHTML='';dl.innerHTML='';st.style.display=s.dials?'grid':'none';
  st.style.gridTemplateColumns=cols;st.style.gridAutoRows=h+'px';dl.style.gridTemplateColumns=cols;
  for(let i=0;i<s.dials;i++){const e=document.createElement('div');e.className='sec';e.id='s'+i;e.onclick=()=>post('/in/tap/'+i);st.appendChild(e);
    const c=document.createElement('div');c.className='dial';
    c.innerHTML=`<div class="knob" title="scroll to turn, click to press"></div><div class="row"><button>◀</button><button>▶</button></div>`;
    const kn=c.querySelector('.knob');kn.onclick=()=>post('/in/press/'+i);
    kn.onwheel=ev=>{ev.preventDefault();post(`/in/turn/${i}/${ev.deltaY<0?1:-1}`)};
    const [l,r]=c.querySelectorAll('button');l.onclick=()=>post(`/in/turn/${i}/-1`);r.onclick=()=>post(`/in/turn/${i}/1`);
    dl.appendChild(c)}
}
async function tick(){
  try{const s=await (await fetch('/state')).json();
    if(!cfg)build(s);
    $('status').textContent=s.plugged?'plugged in':'unplugged';$('plug').textContent=s.plugged?'Unplug':'Plug in';
    $('plug').onclick=()=>post('/plug/'+(s.plugged?0:1));$('bright').textContent='brightness '+s.brightness+'%';
    if(s.v!==last){last=s.v;
      s.keys.forEach((on,i)=>{$('k'+i).style.backgroundImage=on?`url(/key/${i}?v=${s.v})`:'none'});
      s.sections.forEach((on,i)=>{$('s'+i).style.backgroundImage=on?`url(/section/${i}?v=${s.v})`:'none'})}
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

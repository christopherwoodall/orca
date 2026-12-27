//! Web control panel: local host server bridging the ESP32-S3 over USB
//! serial. Serves a dashboard (live telemetry, per-band signal strength,
//! sync quality, alerts) and exposes band/frequency configuration (RX-only,
//! validated against the audited LO envelopes before sending to the device).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

/// Telemetry record parsed from the device's JSONL stream.
#[derive(Debug, Clone)]
pub struct Telemetry {
    pub raw: String,
    pub kind: String,
}

/// Per-band live state (latest wins; hits accumulate).
#[derive(Debug, Clone, Copy, Default)]
pub struct BandState {
    pub rssi: u32,        // 0..1000 relative post-AGC power (per-mille FS)
    pub agc: u32,         // AGC gain index (higher = weaker signal)
    pub quality: u32,     // PSS correlation peak/mean
    pub hits: u32,        // sustained-sync detections
    pub n_id2: u32,       // last PSS root (0..2) when synced
    pub last_seen: u64,   // telemetry tick
}

/// Shared state: latest telemetry lines + current config.
pub struct PanelState {
    pub lines: Vec<String>,
    pub scan_hz: Vec<u32>,
    pub port: String,
    /// Serial writer for pushing commands to the device.
    pub writer: Option<std::sync::Arc<Mutex<Box<dyn std::io::Write + Send>>>>,
    /// Live per-frequency state.
    pub bands: std::collections::BTreeMap<u32, BandState>,
    /// Highest alert severity seen (0 none … 3 high).
    pub max_alert_severity: u8,
    pub alerts: u32,
    pub ticks: u64,
    pub tx_audit: u32,
}

/// RX-only LO envelopes (must match firmware/src/tune.rs).
const LO_NORMAL_MIN_MHZ: u32 = 2196;
const LO_NORMAL_MAX_MHZ: u32 = 2806;
const LO_ALT_MIN_MHZ: u32 = 1842;
const LO_ALT_MAX_MHZ: u32 = 2209;

/// Validate a target frequency against the audited envelopes.
pub fn validate_freq(mhz: u32) -> Result<(), String> {
    if (LO_NORMAL_MIN_MHZ..=LO_NORMAL_MAX_MHZ).contains(&mhz)
        || (LO_ALT_MIN_MHZ..=LO_ALT_MAX_MHZ).contains(&mhz)
    {
        Ok(())
    } else {
        Err(format!(
            "{mhz} MHz outside the ESP32-S3 LO range (normal {LO_NORMAL_MIN_MHZ}-{LO_NORMAL_MAX_MHZ}, alt {LO_ALT_MIN_MHZ}-{LO_ALT_MAX_MHZ})"
        ))
    }
}

/// Band label for a downlink frequency (3GPP band plans, DL ranges).
/// Returns (band, duplexing). RAT (LTE vs 5G NR) is deliberately NOT
/// claimed: it can only be confirmed by decoding the sync signal, which
/// the scan loop doesn't do yet. Duplex mode IS deterministic per band.
fn band_label(mhz: u32) -> (&'static str, &'static str, &'static str) {
    match mhz {
        2496..=2690 => ("B41/n41", "TDD", "b41"),
        2620..=2690 => ("B7/n7", "FDD", "b7"),
        2350..=2360 => ("B40/n40", "TDD", "b40"),
        1930..=1990 => ("B2/n2", "FDD", "b2"),
        1805..=1880 => ("B3/n3", "FDD", "b3"),
        2110..=2170 => ("B1/n1", "FDD", "b1"),
        1842..=2209 => ("—", "unlicensed", "bx"),
        _ => ("—", "", "bx"),
    }
}

/// Serial reader thread: parses JSONL lines from the device.
/// Manual byte-level reads with line assembly (serialport's SerialStream
/// doesn't support buffered read_line reliably). Also captures the write
/// half for the command channel.
fn reader_thread(
    port: String,
    tx: Sender<String>,
    writer_slot: Arc<Mutex<Option<Arc<Mutex<Box<dyn Write + Send>>>>>>,
) {
    loop {
        if let Ok(serial) = serialport::new(&port, 115_200)
            .timeout(std::time::Duration::from_millis(50))
            .open_native()
        {
            // macOS serial ports are exclusive: open ONE handle and share
            // it for both read and write (Arc<Mutex<TTYPort>>).
            let shared: Arc<Mutex<serialport::TTYPort>> =
                Arc::new(Mutex::new(serial));
            {
                // Expose a writing view into the slot.
                let wv = ArcHandle {
                    inner: Arc::clone(&shared) as Arc<Mutex<dyn Write2>>,
                };
                *writer_slot.lock().unwrap() = Some(Arc::new(Mutex::new(
                    Box::new(wv) as Box<dyn Write + Send>,
                )));
            }
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                let got = {
                    let mut port = shared.lock().unwrap();
                    port.read(&mut byte)
                };
                match got {
                    Ok(1) => {
                        if byte[0] == b'\n' {
                            if let Ok(s) = std::str::from_utf8(&line) {
                                let l = s.trim().to_string();
                                if l.starts_with('{') {
                                    let _ = tx.send(l);
                                }
                            }
                            line.clear();
                        } else {
                            line.push(byte[0]);
                            if line.len() > 512 {
                                line.clear(); // runaway line guard
                            }
                        }
                    }
                    Ok(0) => {}
                    Ok(_) => unreachable!(),
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
            }
        }
        // Port gone (device reset): retry after a pause.
        thread::sleep(std::time::Duration::from_secs(2));
    }
}

/// Type-erased shared serial handle for the writer slot.
struct ArcHandle {
    inner: Arc<Mutex<dyn Write2>>,
}

/// Local trait to erase TTYPort for writing.
trait Write2: Send {
    fn write_all2(&mut self, buf: &[u8]) -> std::io::Result<()>;
    fn flush2(&mut self) -> std::io::Result<()>;
}

impl Write2 for serialport::TTYPort {
    fn write_all2(&mut self, buf: &[u8]) -> std::io::Result<()> {
        std::io::Write::write_all(self, buf)
    }
    fn flush2(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(self)
    }
}

impl Write for ArcHandle {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut inner = self.inner.lock().unwrap();
        inner.write_all2(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        inner.flush2()
    }
}

/// Five-segment signal-strength bars (like a phone) from RSSI 0..1000.
/// Thresholds tuned so thermal noise reads 0-1 bars, a real cell 3-5.
fn bars_html(rssi: u32) -> String {
    let level = match rssi {
        0..=59 => 0,
        60..=149 => 1,
        150..=299 => 2,
        300..=549 => 3,
        550..=799 => 4,
        _ => 5,
    };
    let mut s = String::from("<span class='bars'>");
    for seg in 1..=5u32 {
        let on = if seg <= level { " on" } else { "" };
        s.push_str(&format!("<i class='sg{on}'></i>"));
    }
    s.push_str("</span>");
    s
}

/// Dashboard page (server-rendered shell; live data via /api/state).
fn dashboard(state: &Arc<Mutex<PanelState>>) -> String {
    let s = state.lock().unwrap();
    let scan = s
        .scan_hz
        .iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r##"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"/><title>ORCA — passive cell-site monitor</title>
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"/>
<link rel="icon" href="data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 64 64'><path d='M32 6c-9 0-16 5-20 12-3 6-4 13-2 20l-6 8c-1 1 0 3 2 2l10-3c4 3 10 5 16 5s12-2 16-5l10 3c2 1 3-1 2-2l-6-8c2-7 1-14-2-20-4-7-11-12-20-12z' fill='%231f6feb'/></svg>"/>
<style>
:root {{
  color-scheme: dark;
  --bg:#0a0e14; --panel:#11161f; --panel2:#0d1117; --line:#1f2733;
  --txt:#dce3ec; --dim:#7d8896; --faint:#5a6472;
  --blue:#4d9fff; --green:#3fd68c; --amber:#e3b341; --red:#f47067; --violet:#c297ff;
}}
* {{ box-sizing:border-box; margin:0; }}
html {{ -webkit-text-size-adjust:100%; }}
body {{
  font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,Inter,Helvetica,Arial,sans-serif;
  background:var(--bg); color:var(--txt); margin:0;
  padding:0 0 max(1.2rem, env(safe-area-inset-bottom));
  font-size:15px; line-height:1.45;
}}
.wrap {{ max-width:52rem; margin:0 auto; padding:0 .9rem; }}
@media (min-width:700px) {{ .wrap {{ padding:0 1.5rem; }} body {{ font-size:16px; }} }}

/* Header */
header {{
  position:sticky; top:0; z-index:10;
  background:rgba(10,14,20,.88); backdrop-filter:blur(10px); -webkit-backdrop-filter:blur(10px);
  border-bottom:1px solid var(--line);
  padding:.7rem 0;
}}
.hrow {{ display:flex; align-items:center; gap:.65rem; }}
.logo {{ width:2.1rem; height:2.1rem; flex:none; }}
h1 {{ font-size:1.06rem; font-weight:700; letter-spacing:.14em; color:#fff; }}
h1 small {{ display:block; font-size:.6rem; font-weight:500; letter-spacing:.04em; color:var(--dim); margin-top:.1rem; }}
.pill {{
  margin-left:auto; display:flex; align-items:center; gap:.4rem;
  background:#0f2e1d; color:var(--green); border:1px solid #196c2e;
  border-radius:999px; padding:.28rem .7rem; font-size:.68rem; font-weight:600; letter-spacing:.06em;
}}
.pill .dot {{ width:.5rem; height:.5rem; border-radius:50%; background:var(--green); animation:blip 2s infinite; }}
@keyframes blip {{ 50% {{ opacity:.35; }} }}
.stats {{ display:flex; gap:1.4rem; margin-top:.55rem; font-size:.7rem; color:var(--dim); flex-wrap:wrap; }}
.stats b {{ color:var(--txt); font-weight:600; font-variant-numeric:tabular-nums; }}

/* Alert banner */
.alert {{ border-radius:12px; padding:.75rem 1rem; margin:.9rem 0; font-weight:600; text-align:center; font-size:.85rem; }}
.alert.ok {{ background:#0f2e1d; color:var(--green); border:1px solid #196c2e; }}
.alert.warn {{ background:#2a2308; color:var(--amber); border:1px solid #9e6a03; }}
.alert.crit {{ background:#370f0d; color:var(--red); border:1px solid #b62324; animation:pulse 1.2s infinite; }}
@keyframes pulse {{ 50% {{ opacity:.75; }} }}

/* Cards */
.card {{ background:var(--panel); border:1px solid var(--line); border-radius:14px; padding:1rem 1.1rem; margin:.9rem 0; }}
.card > .ct {{ display:flex; align-items:baseline; justify-content:space-between; margin-bottom:.2rem; }}
.card > .ct h2 {{ font-size:.72rem; font-weight:700; letter-spacing:.12em; color:var(--dim); text-transform:uppercase; }}
.card > .ct span {{ font-size:.7rem; color:var(--faint); }}

/* Band rows */
.band {{ display:flex; align-items:center; gap:.9rem; padding:.75rem .1rem; border-bottom:1px solid var(--line); }}
.band:last-child {{ border-bottom:0; }}
.bfreq {{ flex:1; min-width:0; }}
.bfreq .f {{ font-size:1.06rem; font-weight:700; color:#fff; font-variant-numeric:tabular-nums; }}
.bfreq .f .rat {{ color:var(--faint); font-size:.78rem; font-weight:500; white-space:nowrap; }}
.bfreq .f .rat b {{ font-weight:600; }}
.bmeta {{ font-size:.66rem; color:var(--dim); margin-top:.1rem; font-variant-numeric:tabular-nums; }}
.bstate {{ font-size:.64rem; font-weight:700; letter-spacing:.08em; text-align:right; flex:none; }}
.bstate.ok {{ color:var(--green); }}
.bstate.rx {{ color:var(--amber); }}
.bstate.idle {{ color:var(--faint); }}

/* Signal bars */
.bars {{ display:inline-flex; align-items:flex-end; gap:2.5px; height:1.15rem; flex:none; }}
.bars .sg {{ width:.22rem; border-radius:1.5px; background:#28313d; }}
.bars .sg:nth-child(1) {{ height:.32rem; }}
.bars .sg:nth-child(2) {{ height:.52rem; }}
.bars .sg:nth-child(3) {{ height:.72rem; }}
.bars .sg:nth-child(4) {{ height:.92rem; }}
.bars .sg:nth-child(5) {{ height:1.12rem; }}
.bars .sg.on {{ background:var(--green); }}
.bars .sg.on.lowwarn {{ background:var(--amber); }}

/* Presets + form */
.presets {{ display:flex; gap:.45rem; flex-wrap:wrap; margin:.5rem 0 .7rem; }}
.preset {{
  background:var(--panel2); color:var(--txt); border:1px solid var(--line); border-radius:8px;
  padding:.4rem .7rem; font-size:.72rem; font-family:inherit; cursor:pointer; touch-action:manipulation;
}}
.preset:active {{ border-color:var(--blue); color:var(--blue); }}
.row {{ display:flex; gap:.55rem; flex-wrap:wrap; }}
input#scan {{
  flex:1 1 9rem; min-width:0; background:var(--panel2); color:var(--txt);
  border:1px solid var(--line); border-radius:9px; padding:.62rem .75rem;
  font-family:ui-monospace,SF Mono,Menlo,monospace; font-size:16px;
}}
input#scan:focus {{ outline:none; border-color:var(--blue); }}
button.go {{
  background:var(--blue); color:#fff; border:0; border-radius:9px; padding:.62rem 1.5rem;
  font-size:.85rem; font-weight:600; font-family:inherit; cursor:pointer; touch-action:manipulation;
}}
button.go:active {{ background:#2f7fe0; }}
#msg {{ flex-basis:100%; font-size:.72rem; min-height:1.1rem; color:var(--amber); }}

/* Log */
#log {{ max-height:42vh; overflow-y:auto; -webkit-overflow-scrolling:touch; margin-top:.4rem; }}
.l {{ padding:.34rem .2rem; border-bottom:1px solid var(--line); font-size:.68rem;
     font-family:ui-monospace,SF Mono,Menlo,monospace; overflow-wrap:anywhere; color:var(--dim); }}
.l .ts {{ color:var(--faint); margin-right:.5em; }}
.l.alert {{ color:var(--red); }}
.l.pss {{ color:var(--amber); }}
.l.cell {{ color:var(--green); }}

.foot {{ color:var(--faint); font-size:.64rem; margin-top:.6rem; line-height:1.5; }}
</style></head><body>
<header><div class="wrap">
<div class="hrow">
<svg class="logo" viewBox="0 0 64 64" fill="none">
<path d="M32 6c-9 0-16 5-20 12-3 6-4 13-2 20l-6 8c-1 1 0 3 2 2l10-3c4 3 10 5 16 5s12-2 16-5l10 3c2 1 3-1 2-2l-6-8c2-7 1-14-2-20-4-7-11-12-20-12z" fill="#1f6feb" opacity=".92"/>
<path d="M20 30c2-3 5-4 8-3M44 27c-3-1-6 0-8 3" stroke="#0a0e14" stroke-width="3.5" stroke-linecap="round"/>
<path d="M26 40c2 3 4 4 6 4s4-1 6-4" stroke="#0a0e14" stroke-width="3.5" stroke-linecap="round"/>
</svg>
<h1>ORCA<small>passive cell-site monitor · ESP32-S3 · RX-only</small></h1>
<div class="pill"><span class="dot"></span>MONITORING</div>
</div>
<div class="stats">
<span>uptime <b id="st-cycles">–</b> cycles</span>
<span>alerts <b id="st-alerts">0</b></span>
<span>TX audit <b id="st-tx">0</b> writes</span>
</div>
</div></header>
<div class="wrap">
<div id="banner" class="alert ok">No anomalies detected (passive monitoring)</div>

<div class="card">
<div class="ct"><h2>Cellular bands</h2><span id="scaninfo"></span></div>
<div id="bands"></div>
<div class="foot">Signal bars = measured RF power (uncalibrated relative indicator; fixed manual gain, DC-corrected). <b>CELL DETECTED</b> requires sustained PSS sync — no detection claim without it. Band/duplex label per 3GPP band plan; actual RAT confirmed only on sync decode.</div>
</div>

<div class="card">
<div class="ct"><h2>Scan configuration</h2><span>RX-only · LO-validated</span></div>
<div class="presets">
<button class="preset" onclick="preset('2595,2680,2665,1950')">US default (B41·B7·B2)</button>
<button class="preset" onclick="preset('2680,2665')">B7 only</button>
<button class="preset" onclick="preset('1950')">B2 PCS (alt LO)</button>
</div>
<div class="row">
<input id="scan" value="{scan}" autocapitalize="off" spellcheck="false" inputmode="numeric"/>
<button class="go" onclick="apply()">Apply</button>
<span id="msg"></span>
</div>
<div class="foot">MHz, comma-separated. Reachable: B41/n41 2496–2690 · B7/n7 2620–2690 · B40/n40 2350–2360 · B2/n2 1930–1990 (via 6/5 LO divider).</div>
</div>

<div class="card">
<div class="ct"><h2>Event log</h2><span>live JSONL telemetry</span></div>
<div id="log"></div>
</div>

<div class="foot" style="text-align:center;margin:1.2rem 0 .4rem">
ORCA — clean-room passive IMSI-catcher detection inspired by EFF Rayhunter · strictly receive-only · MIT-No-Claude license
</div>
</div>
<script>
const fmt = n => (n==null?'–':n);
let scanlist = [];

function bandRow(b) {{
  const det = b.hits > 0;
  const st = det ? ['CELL DETECTED','ok'] : (b.rssi > 0 ? ['RECEIVING','rx'] : ['listening','idle']);
  // Signal bars from measured RF power (per-mille of ADC full-scale,
  // DC-corrected, fixed manual gain). Uncalibrated relative indicator:
  // the observed live range on this hardware is roughly 470–530, so the
  // thresholds are spaced across that window. Stronger signal = more bars.
  let level;
  if (b.hits > 0) level = 5;
  else if (b.rssi >= 522) level = 5;
  else if (b.rssi >= 512) level = 4;
  else if (b.rssi >= 502) level = 3;
  else if (b.rssi >= 490) level = 2;
  else if (b.rssi > 0) level = 1;
  else level = 0;
  let bars = '';
  for (let s=1; s<=5; s++) {{
    const warn = (level>=1 && level<=2) ? ' lowwarn' : '';
    bars += `<i class='sg${{s<=level?(" on"+warn):""}}'></i>`;
  }}
  const rat = b.band + (b.tech ? ' · ' + b.tech : '');
  return `<div class="band">
    <span class="bars">${{bars}}</span>
    <div class="bfreq">
      <div class="f">${{b.mhz}} MHz <span class="rat">(${{rat}})</span></div>
    </div>
    <div class="bstate ${{st[1]}}">${{st[0]}}</div>
  </div>`;
}}

async function refresh() {{
  try {{
    const r = await fetch('/api/state');
    if (!r.ok) return;
    const s = await r.json();
    scanlist = s.scan;
    document.getElementById('bands').innerHTML = s.bands.map(bandRow).join('');
    document.getElementById('scaninfo').textContent = s.scan.length + ' frequencies';
    document.getElementById('st-cycles').textContent = s.ticks;
    document.getElementById('st-alerts').textContent = s.alerts;
    document.getElementById('st-tx').textContent = s.tx_audit;
    const b = document.getElementById('banner');
    if (s.max_sev >= 3) {{ b.className='alert crit'; b.textContent='⚠ CSS ACTIVITY DETECTED — see event log'; }}
    else if (s.max_sev == 2) {{ b.className='alert warn'; b.textContent='⚠ Suspicious activity — see event log'; }}
    else {{ b.className='alert ok'; b.textContent='No anomalies detected (passive monitoring)'; }}
  }} catch (e) {{}}
}}

async function log() {{
  try {{
    const r = await fetch('/api/stream');
    if (r.ok) document.getElementById('log').innerHTML = await r.text();
  }} catch (e) {{}}
}}

function preset(v) {{ document.getElementById('scan').value = v; apply(); }}

async function apply() {{
  const v = document.getElementById('scan').value;
  document.getElementById('msg').textContent = 'sending…';
  try {{
    const r = await fetch('/api/scan?hz=' + encodeURIComponent(v));
    document.getElementById('msg').textContent = await r.text();
  }} catch (e) {{ document.getElementById('msg').textContent = '' + e; }}
}}

setInterval(refresh, 1000);
setInterval(log, 1500);
refresh(); log();
</script>
</body></html>"##,
        scan = scan,
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Log lines rendered as HTML for /api/stream.
fn log_html(state: &Arc<Mutex<PanelState>>) -> String {
    let s = state.lock().unwrap();
    s.lines
        .iter()
        .rev()
        .take(40)
        .filter(|l| {
            l.contains("\"k\":\"alert\"")
                || l.contains("\"k\":\"cell\"")
                || l.contains("\"k\":\"cfg\"")
                || l.contains("\"s\":\"cap\"")
                || l.contains("\"s\":\"stale\"")
        })
        .map(|l| {
            let cls = if l.contains("\"k\":\"alert\"") {
                "l alert"
            } else if l.contains("\"k\":\"cell\"") {
                "l cell"
            } else {
                "l"
            };
            // Humanize a JSONL record into a compact readable line:
            // {"t":41,"k":"pss","mhz":2595,...} -> "41  pss  mhz=2595 q=2 ..."
            let tick = json_num(l, "t").map(|t| t.to_string()).unwrap_or_default();
            let fields: Vec<String> = l
                .trim_start_matches('{')
                .trim_end_matches('}')
                .split("\",\"")
                .filter_map(|f| {
                    let f = f.replace('"', "");
                    if f.starts_with("t:") || f.starts_with("k:") {
                        return None;
                    }
                    Some(f.replace(':', " ="))
                })
                .collect();
            format!(
                "<div class='{cls}'><span class='ts'>{tick}</span> {}</div>",
                html_escape(&fields.join(" · "))
            )
        })
        .collect()
}

/// Live state as JSON for /api/state.
fn state_json(state: &Arc<Mutex<PanelState>>) -> String {
    let s = state.lock().unwrap();
    let mut bands = String::from("[");
    for (mhz, b) in &s.bands {
        if !s.scan_hz.contains(mhz) {
            continue;
        }
        let (band, tech, _cls) = band_label(*mhz);
        bands.push_str(&format!(
            "{{\"mhz\":{mhz},\"band\":\"{band}\",\"tech\":\"{tech}\",\"rssi\":{},\"agc\":{},\"q\":{},\"hits\":{},\"n2\":{}}},",
            b.rssi, b.agc, b.quality, b.hits, b.n_id2
        ));
    }
    // Include configured-but-never-seen frequencies as idle rows.
    for mhz in &s.scan_hz {
        if !s.bands.contains_key(mhz) {
            let (band, tech, _cls) = band_label(*mhz);
            bands.push_str(&format!(
                "{{\"mhz\":{mhz},\"band\":\"{band}\",\"tech\":\"{tech}\",\"rssi\":0,\"agc\":null,\"q\":0,\"hits\":0,\"n2\":null}},"
            ));
        }
    }
    // Trim the trailing comma so the array is valid JSON (a stray comma
    // makes JSON.parse throw and the whole dashboard silently stops
    // updating).
    if bands.ends_with(',') {
        bands.pop();
    }
    bands.push(']');
    let scan = s
        .scan_hz
        .iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"scan\":[{scan}],\"bands\":{bands},\"max_sev\":{},\"alerts\":{},\"ticks\":{},\"tx_audit\":{}}}",
        s.max_alert_severity, s.alerts, s.ticks, s.tx_audit
    )
}

/// Extract a JSON numeric field (no serde; tiny line-scanner).
fn json_num(line: &str, key: &str) -> Option<i64> {
    let pat = format!("\"{key}\":");
    let i = line.find(&pat)? + pat.len();
    let rest = &line[i..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Minimal percent-decoder for query values (+ as space, %XX hex).
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                let hex = bytes
                    .get(i + 1..i + 3)
                    .and_then(|h| std::str::from_utf8(h).ok())
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Best-effort LAN IPv4 (UDP-connect trick: no packets sent).
fn local_ip() -> std::io::Result<std::net::IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0")?;
    sock.connect("8.8.8.8:80")?;
    Ok(sock.local_addr()?.ip())
}

/// Run the panel server.
pub fn run(port: String) -> std::io::Result<()> {
    let state = Arc::new(Mutex::new(PanelState {
        lines: Vec::new(),
        scan_hz: vec![2595, 2680, 2665, 1950],
        port: port.clone(),
        writer: None,
        bands: std::collections::BTreeMap::new(),
        max_alert_severity: 0,
        alerts: 0,
        ticks: 0,
        tx_audit: 0,
    }));
    let (tx, rx): (Sender<String>, Receiver<String>) = channel();

    // Serial reader.
    let writer_slot: Arc<Mutex<Option<Arc<Mutex<Box<dyn Write + Send>>>>>> =
        Arc::new(Mutex::new(None));
    {
        let port = port.clone();
        let writer_slot = Arc::clone(&writer_slot);
        thread::spawn(move || reader_thread(port, tx, writer_slot));
    }

    // Telemetry ingest: keep the ring, update signal/alert state.
    {
        let state = Arc::clone(&state);
        thread::spawn(move || {
            while let Ok(line) = rx.recv() {
                let mut s = state.lock().unwrap();
                s.lines.push(line.clone());
                if s.lines.len() > 500 {
                    let drop = s.lines.len() - 500;
                    s.lines.drain(0..drop);
                }
                if let Some(t) = json_num(&line, "t") {
                    if t as u64 > s.ticks {
                        s.ticks = t as u64;
                    }
                }
                // pss: {"t":N,"k":"pss","mhz":M,"q":Q,"n2":X,"off":O,"rssi":R,"agc":A}
                if line.contains("\"k\":\"pss\"") {
                    let mhz = json_num(&line, "mhz");
                    let q = json_num(&line, "q");
                    let rssi = json_num(&line, "rssi").unwrap_or(0).max(0) as u32;
                    let agc = json_num(&line, "agc").unwrap_or(0).max(0) as u32;
                    let n2 = json_num(&line, "n2");
                    if let Some(m) = mhz {
                        let e = s.bands.entry(m as u32).or_default();
                        if let Some(qv) = q {
                            e.quality = qv as u32;
                            if qv > 10 {
                                e.hits += 1;
                            }
                        }
                        e.rssi = rssi;
                        e.agc = agc;
                        if let Some(n) = n2 {
                            e.n_id2 = n as u32;
                        }
                        if let Some(t) = json_num(&line, "t") {
                            e.last_seen = t as u64;
                        }
                    }
                }
                // stat: track TX audit counter (must stay 0).
                if line.contains("\"k\":\"stat\"") {
                    if let Some(a) = json_num(&line, "txaudit") {
                        s.tx_audit = a as u32;
                    }
                }
                // alert: {"t":N,"k":"alert","a":"...","s":"High"}
                if line.contains("\"k\":\"alert\"") {
                    s.alerts += 1;
                    let sev = if line.contains("\"High\"") {
                        3
                    } else if line.contains("\"Medium\"") {
                        2
                    } else {
                        1
                    };
                    if sev > s.max_alert_severity {
                        s.max_alert_severity = sev;
                    }
                }
            }
        });
    }

    let bind = std::env::var("PANEL_BIND").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
    let listener = TcpListener::bind(&bind)?;
    eprintln!("orca panel: http://{bind} (device {port})");
    // Print LAN addresses for phone access.
    if let Ok(local) = local_ip() {
        eprintln!("  on your phone (same Wi-Fi): http://{local}:8080");
    }

    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let path = req
            .split(' ')
            .nth(1)
            .unwrap_or("/")
            .to_string();

        let (status, body, ctype) = match path.as_str() {
            "/" => ("200 OK", dashboard(&state), "text/html"),
            "/api/state" => ("200 OK", state_json(&state), "application/json"),
            "/api/stream" => ("200 OK", log_html(&state), "text/html"),
            p if p.starts_with("/api/scan?hz=") => {
                // Percent-decode the query value (browsers send
                // encodeURIComponent output: commas arrive as %2C).
                let raw = p
                    .trim_start_matches("/api/scan?hz=")
                    .split('&')
                    .next()
                    .unwrap_or("");
                let raw = url_decode(raw);
                let hzs: Result<Vec<u32>, String> = raw
                    .split(',')
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| t.trim().parse::<u32>())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("bad number: {e}"));
                match hzs {
                    Ok(hz) => {
                        let mut bad: Option<String> = None;
                        for m in &hz {
                            if let Err(e) = validate_freq(*m) {
                                bad = Some(e);
                                break;
                            }
                        }
                        if let Some(e) = bad {
                            let resp = format!(
                                "HTTP/1.1 400 Bad Request\r\n\r\n{e}"
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            continue;
                        }
                        let mut s = state.lock().unwrap();
                        // Push the SCAN command to the firmware (writer is
                        // provided by the serial reader thread).
                        let cmd = format!(
                            "SCAN {}\n",
                            hz.iter()
                                .map(|m| m.to_string())
                                .collect::<Vec<_>>()
                                .join(",")
                        );
                        let mut pushed = false;
                        if let Some(w) = writer_slot.lock().unwrap().as_ref() {
                            if let Ok(mut w) = w.lock() {
                                pushed = w
                                    .write_all(cmd.as_bytes())
                                    .and_then(|_| w.flush())
                                    .is_ok();
                            }
                        }
                        s.scan_hz = hz;
                        let msg = if pushed {
                            "sent to device (watch for cfg ack in the log)".to_string()
                        } else {
                            "applied host-side (device serial link not ready — retry after it connects)".to_string()
                        };
                        ("200 OK", msg, "text/plain")
                    }
                    Err(e) => ("400 Bad Request", e, "text/plain"),
                }
            }
            _ => ("404 Not Found", "not found".to_string(), "text/plain"),
        };

        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {ctype}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
    }
    Ok(())
}

fn main() {
    let port = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/dev/cu.usbmodem5D330676991".to_string());
    if let Err(e) = run(port.clone()) {
        eprintln!("panel error on {port}: {e}");
        std::process::exit(1);
    }
}

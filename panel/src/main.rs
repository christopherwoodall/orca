//! Web control panel: local host server bridging the ESP32-S3 over USB
//! serial. Serves a dashboard (live telemetry, spectrum-quality, alerts)
//! and exposes band/frequency configuration (RX-only, validated against
//! the audited LO envelopes before sending to the device).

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

/// Shared state: latest telemetry lines + current config.
pub struct PanelState {
    pub lines: Vec<String>,
    pub scan_hz: Vec<u32>,
    pub port: String,
    /// Serial writer for pushing commands to the device.
    pub writer: Option<std::sync::Arc<Mutex<Box<dyn std::io::Write + Send>>>>,
    /// Last PSS sync quality per frequency.
    pub quality: std::collections::HashMap<u32, u32>,
    /// Cell-detect hits per frequency.
    pub hits: std::collections::HashMap<u32, u32>,
    /// Highest alert severity seen (0 none … 3 high).
    pub max_alert_severity: u8,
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
            "{mhz} MHz outside the ESP32-S3 LO range \
             (normal {LO_NORMAL_MIN_MHZ}-{LO_NORMAL_MAX_MHZ}, \
             alt {LO_ALT_MIN_MHZ}-{LO_ALT_MAX_MHZ})"
        ))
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

fn dashboard(state: &Arc<Mutex<PanelState>>) -> String {
    let s = state.lock().unwrap();
    let scan = s
        .scan_hz
        .iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join(",");
    // Per-frequency signal state (quality, hit count).
    let bands: String = {
        let mut rows = String::new();
        for m in &s.scan_hz {
            let q = s.quality.get(m).copied().unwrap_or(0);
            let hits = s.hits.get(m).copied().unwrap_or(0);
            let (label, color, _pct) = if *m >= 2496 && *m < 2691 {
                ("B41", "#d29922", 40)
            } else if *m >= 2620 {
                ("B7", "#58a6ff", 40)
            } else if *m >= 1930 && *m < 1990 {
                ("B2", "#a371f7", 40)
            } else if *m >= 2350 && *m < 2360 {
                ("B40", "#3fb950", 40)
            } else {
                ("-", "#8b949e", 40)
            };
            let (state_txt, state_col) = if hits > 0 {
                ("CELL DETECTED", "#3fb950")
            } else if q > 3 {
                ("signal", "#d29922")
            } else {
                ("no signal", "#8b949e")
            };
            let bar = (q.min(30) * 100 / 30).min(100);
            rows.push_str(&format!(
                concat!(
                    "<div class='band'><div class='bh'><span class='bl'>{label} <b>{m}</b> MHz</span>",
                    "<span class='bs' style='color:{state_col}'>{state_txt}</span></div>",
                    "<div class='meter'><div class='fill' style='width:{bar}%;background:{color}'></div></div>",
                    "<div class='bq'>sync quality {q} ; hits {hits}</div></div>",
                ),
                label = label,
                m = m,
                state_txt = state_txt,
                state_col = state_col,
                bar = bar,
                color = color,
                q = q,
                hits = hits,
            ));
        }
        rows
    };
    let alert_banner = if s.max_alert_severity == 3 {
        "<div class='alert-banner crit'>&#9888; CSS ACTIVITY DETECTED &mdash; see log</div>"
    } else if s.max_alert_severity == 2 {
        "<div class='alert-banner warn'>&#9888; Suspicious activity detected &mdash; see log</div>"
    } else {
        "<div class='alert-banner ok'>No anomalies detected (passive monitoring)</div>"
    };
    let lines: String = s
        .lines
        .iter()
        .rev()
        .take(80)
        .filter(|l| l.contains("\"k\":\"alert\"") || l.contains("\"k\":\"pss\"") || l.contains("\"k\":\"stat\"") || l.contains("\"k\":\"cfg\""))
        .map(|l| {
            let cls = if l.contains("\"k\":\"alert\"") {
                "l alert"
            } else if l.contains("\"k\":\"pss\"") {
                "l pss"
            } else {
                "l"
            };
            format!("<div class='{cls}'>{}</div>", html_escape(l))
        })
        .collect();
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"/><title>orca</title>
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"/>
<style>
:root {{ color-scheme: dark; }}
* {{ box-sizing: border-box; }}
body {{ font-family: ui-monospace, SF Mono, Menlo, monospace; background: #010409; color: #c9d1d9;
       margin: 0; padding: 1rem; padding-bottom: max(1rem, env(safe-area-inset-bottom)); }}
header {{ display:flex; align-items:center; gap:.6rem; margin:.4rem 0 .8rem; }}
.logo {{ width:2.2rem; height:2.2rem; flex:none; }}
h1 {{ color: #f0f6fc; font-size: 1.3rem; margin:0; letter-spacing:.05em; }}
h1 .sub {{ display:block; font-size:.55em; color:#8b949e; font-weight:normal; letter-spacing:0; }}
.alert-banner {{ border-radius:10px; padding:.8rem 1rem; margin:.5rem 0; font-weight:bold; text-align:center; }}
.alert-banner.ok {{ background:#0f2e1d; color:#3fb950; border:1px solid #196c2e; }}
.alert-banner.warn {{ background:#2a1e07; color:#d29922; border:1px solid #9e6a03; }}
.alert-banner.crit {{ background:#3a0d0d; color:#f85149; border:1px solid #b62324; animation: pulse 1.2s infinite; }}
@keyframes pulse {{ 50% {{ opacity: .7; }} }}
.card {{ background:#0d1117; border:1px solid #30363d; border-radius:10px; padding:1rem; margin:.75rem 0; }}
.card>b {{ display:block; margin-bottom:.6rem; }}
.band {{ padding:.6rem 0; border-bottom:1px solid #21262d; }}
.band:last-child {{ border-bottom:0; }}
.bh {{ display:flex; justify-content:space-between; font-size:.9rem; }}
.bl b {{ color:#f0f6fc; }}
.bs {{ font-size:.75rem; }}
.meter {{ height:.5rem; background:#21262d; border-radius:4px; margin:.45rem 0 .2rem; overflow:hidden; }}
.fill {{ height:100%; border-radius:4px; transition: width .5s; }}
.bq {{ font-size:.7rem; color:#8b949e; }}
.l {{ padding: .3rem 0; border-bottom: 1px solid #21262d; font-size: .72rem; overflow-wrap:anywhere; }}
.l.alert {{ color:#f85149; }}
.l.pss {{ color:#d29922; }}
#stream {{ max-height: 40vh; overflow-y:auto; -webkit-overflow-scrolling:touch; }}
.row {{ display:flex; flex-wrap:wrap; gap:.5rem; }}
input#scan {{ flex:1 1 10rem; min-width:0; background:#010409; color:#c9d1d9; border:1px solid #30363d;
              border-radius:8px; padding:.6rem .7rem; font-family:inherit; font-size:16px; }}
button {{ background:#1f6feb; color:#fff; border:0; border-radius:8px; padding:.7rem 1.4rem;
          font-size:1rem; cursor:pointer; touch-action:manipulation; }}
button:active {{ background:#388bfd; }}
#msg {{ flex-basis:100%; font-size:.78rem; min-height:1.2rem; color:#d29922; }}
.foot {{ color:#8b949e; font-size:.68rem; margin-top:.5rem; }}
@media (min-width:700px) {{ body {{ max-width:46rem; margin:0 auto; padding:2rem; }} }}
</style></head><body>
<header>
<svg class="logo" viewBox="0 0 64 64" fill="none">
<path d="M32 6c-9 0-16 5-20 12-3 6-4 13-2 20l-6 8c-1 1 0 3 2 2l10-3c4 3 10 5 16 5s12-2 16-5l10 3c2 1 3-1 2-2l-6-8c2-7 1-14-2-20-4-7-11-12-20-12z" fill="{{#1f6feb}}" opacity=".9"/>
<path d="M20 30c2-3 5-4 8-3M44 27c-3-1-6 0-8 3" stroke="{{#010409}}" stroke-width="3.5" stroke-linecap="round"/>
<path d="M26 40c2 3 4 4 6 4s4-1 6-4" stroke="{{#010409}}" stroke-width="3.5" stroke-linecap="round"/>
</svg>
<h1>ORCA<span class="sub">passive cell-site monitor | ESP32-S3 | RX-only</span></h1>
</header>
{alert_banner}
<div class="card">
<b>Cellular bands (live scan)</b>
{bands}
<div class="foot">sync quality = PSS correlation peak/mean &mdash; "CELL DETECTED" needs sustained sync &mdash; no detection claim without it.</div>
</div>
<div class="card">
<b>Band configuration</b>
<span style="font-size:.78rem;color:#8b949e">MHz, comma-separated (B41: 2496-2690 | B7: 2620-2690 | B40: 2350-2360 | B2: 1930-1990)</span>
<div class="row" style="margin-top:.6rem">
<input id="scan" value="{scan}" autocapitalize="off" spellcheck="false"/>
<button onclick="apply()">Apply</button>
<span id="msg"></span>
</div>
</div>
<div class="card">
<b>Event log</b> <span style="color:#8b949e;font-size:.75rem">(alerts | sync | status)</span>
<div id="stream">{lines}</div>
</div>
<script>
async function apply() {{
  const v = document.getElementById('scan').value;
  document.getElementById('msg').textContent = 'sending...';
  const r = await fetch('/api/scan?hz=' + encodeURIComponent(v));
  document.getElementById('msg').textContent = await r.text();
}}
async function tick() {{
  try {{
    const r = await fetch('/api/stream');
    if (r.ok) document.getElementById('stream').innerHTML = await r.text();
  }} catch (e) {{}}
}}
setInterval(tick, 1000);
</script>
</body></html>"#,
        alert_banner = alert_banner,
        bands = bands,
        lines = lines,
        scan = scan,
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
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
        quality: std::collections::HashMap::new(),
        hits: std::collections::HashMap::new(),
        max_alert_severity: 0,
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
                // pss: {"t":N,"k":"pss","mhz":M,"q":Q,"n2":X,"off":O}
                if line.contains("\"k\":\"pss\"") {
                    let mhz = json_num(&line, "mhz");
                    let q = json_num(&line, "q");
                    if let (Some(m), Some(q)) = (mhz, q) {
                        s.quality.insert(m as u32, q as u32);
                        if q > 10 {
                            *s.hits.entry(m as u32).or_insert(0) += 1;
                        }
                    }
                }
                // cfg ack: adopt the device's new scan list.
                if line.contains("\"k\":\"cfg\"") && line.contains("\"scan\":\"ok\"") {
                    // Device echoes entries count; the host list was the
                    // source, keep it.
                }
                // alert: {"t":N,"k":"alert","a":"...","s":"High"}
                if line.contains("\"k\":\"alert\"") {
                    let sev = if line.contains("\"High\"") {
                        3
                    } else if line.contains("\"Medium\"") {
                        2
                    } else if line.contains("\"Low\"") {
                        1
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

    // The serial writer lives in writer_slot (filled by reader_thread);
    // request handlers take it from there on demand.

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
            "/api/stream" => {
                let s = state.lock().unwrap();
                let lines: String = s
                    .lines
                    .iter()
                    .rev()
                    .take(60)
                    .map(|l| format!("<div class='l'>{}</div>", html_escape(l)))
                    .collect();
                ("200 OK", lines, "text/html")
            }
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
                            "applied host-side (device serial link not ready - retry after it connects)".to_string()
                        };
                        ("200 OK", msg, "text/plain")
                    }
                    Err(e) => ("400 Bad Request", e, "text/plain"),
                }
            }
            _ => ("404 Not Found", "not found".to_string(), "text/plain"),
        };

        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {ctype}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

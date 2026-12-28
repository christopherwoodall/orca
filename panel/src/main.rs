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
    pub rssi: u32,      // 0..1000 relative post-AGC power (per-mille FS)
    pub agc: u32,       // AGC gain index (higher = weaker signal)
    pub quality: u32,   // PSS correlation peak/mean
    pub hits: u32,      // sustained-sync detections
    pub n_id2: u32,     // last PSS root (0..2) when synced
    pub last_seen: u64, // telemetry tick
    pub sync: bool,     // PSS correlation above detection threshold
    pub live: bool,     // DMA ring advanced this cycle (capture healthy)
    /// Sustained sync: consecutive high-q hits at the SAME root+offset
    /// (a real cell repeats; noise doesn't). Used for CELL DETECTED.
    pub streak: u32,
    pub last_sig: (u32, usize), // (root n2, offset) of last above-threshold hit
}

/// Shared state: latest telemetry lines + current config.
pub struct PanelState {
    pub lines: Vec<String>,
    pub scan_hz: Vec<u32>,
    pub port: String,
    /// Serial writer for pushing commands to the device.
    pub writer: Option<SerialWriter>,
    /// Live per-frequency state.
    pub bands: std::collections::BTreeMap<u32, BandState>,
    /// Highest alert severity seen (0 none … 3 high).
    pub max_alert_severity: u8,
    pub alerts: u32,
    pub ticks: u64,
    pub tx_audit: u32,
    /// Latest raw IQ capture for the scope tab: (mhz, tick, hex words).
    pub iq: Option<(u32, u32, String)>,
    /// Recent alert records for the Alerts tab: (tick, analyzer, severity, raw line).
    pub alert_log: Vec<(u32, String, u8, String)>,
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
#[allow(clippy::match_overlapping_arm)]
fn band_label(mhz: u32) -> (&'static str, &'static str, &'static str) {
    // NOTE: overlapping DL ranges are resolved by match ORDER — B7's
    // 2620–2690 must come BEFORE B41's 2496–2690 or every B7 frequency
    // is labeled B41 (the audit's shadowing bug). The overlap is
    // real spectrum reality (the bands share spectrum); order is the
    // documented precedence.
    match mhz {
        2620..=2690 => ("B7/n7", "FDD", "b7"),
        2496..=2690 => ("B41/n41", "TDD", "b41"),
        2350..=2360 => ("B30·B40/n40", "TDD·FDD", "b40"),
        2110..=2155 => ("B4/66·n66", "FDD", "b4"),
        2156..=2200 => ("B1/n1", "FDD", "b1"),
        1930..=1995 => ("B2/25·n25", "FDD", "b2"),
        1805..=1880 => ("B3/n3", "FDD", "b3"),
        1842..=2209 => ("—", "unlicensed", "bx"),
        _ => ("—", "", "bx"),
    }
}

/// Serial reader thread: parses JSONL lines from the device.
/// Manual byte-level reads with line assembly (serialport's SerialStream
/// doesn't support buffered read_line reliably). Also captures the write
/// half for the command channel.
fn reader_thread(port: String, tx: Sender<String>, writer_slot: WriterSlot) {
    loop {
        if let Ok(serial) = serialport::new(&port, 115_200)
            .timeout(std::time::Duration::from_millis(50))
            .open_native()
        {
            // macOS serial ports are exclusive: open ONE handle and share
            // it for both read and write (Arc<Mutex<TTYPort>>).
            let shared: Arc<Mutex<serialport::TTYPort>> = Arc::new(Mutex::new(serial));
            {
                // Expose a writing view into the slot.
                let wv = ArcHandle {
                    inner: Arc::clone(&shared) as Arc<Mutex<dyn Write2>>,
                };
                *writer_slot.lock().unwrap() =
                    Some(Arc::new(Mutex::new(Box::new(wv) as Box<dyn Write + Send>)));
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
                            if line.len() > 5200 {
                                line.clear(); // runaway line guard (IQ dumps are ~4.3 KB)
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

/// Shared serial-writer handle chain (the reader thread owns the port;
/// the HTTP handlers borrow a writer view).
pub type SerialWriter = Arc<Mutex<Box<dyn Write + Send>>>;
pub type WriterSlot = Arc<Mutex<Option<SerialWriter>>>;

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
/* Tabs */
.tabs {{ display:flex; gap:.4rem; margin:.9rem 0; }}
.tab {{
  background:var(--panel); color:var(--dim); border:1px solid var(--line); border-radius:9px;
  padding:.5rem 1.1rem; font-size:.8rem; font-weight:600; font-family:inherit;
  cursor:pointer; touch-action:manipulation;
}}
.tab.on {{ color:#fff; border-color:var(--blue); background:#12233c; }}

/* Scope */
canvas {{ width:100%; display:block; background:#07090d; border:1px solid var(--line);
         border-radius:8px; margin:.4rem 0 .2rem; }}
.scope-label {{ font-size:.66rem; color:var(--faint); margin:.2rem 0 .9rem; }}

/* Collapsible footnotes */
details.foot {{
  color:var(--faint); font-size:.64rem; line-height:1.5;
  margin-top:.6rem; border:1px solid var(--line); border-radius:8px;
  background:#0b0f16; padding:0;
}}
details.foot summary {{
  cursor:pointer; padding:.45rem .7rem; font-weight:600; color:var(--dim);
  list-style:none; user-select:none; touch-action:manipulation;
}}
details.foot summary::before {{ content:'ⓘ '; }}
details.foot[open] summary {{ border-bottom:1px solid var(--line); color:var(--txt); }}
details.foot[open] {{ padding-bottom:.5rem; }}
details.foot > div {{ padding:.5rem .8rem 0; }}

/* Sync badge */
.badge {{ display:inline-block; font-size:.58rem; font-weight:700; letter-spacing:.06em;
         border-radius:4px; padding:.1rem .35rem; margin-left:.45rem; vertical-align:middle; }}
.badge.sync {{ background:#0f2e1d; color:var(--green); border:1px solid #196c2e; }}
.badge.dead {{ background:#3a0d0d; color:var(--red); border:1px solid #b62324; }}

.about p {{ margin:.6rem 0; font-size:.85rem; color:var(--txt); line-height:1.55; }}
#alertglossary p {{ margin:.55rem 0; font-size:.8rem; line-height:1.5; color:var(--txt); }}
.pkt-tools, .pkt-filters {{ display:flex; gap:.45rem; margin:.4rem 0 .6rem; flex-wrap:wrap; }}
#pktlist {{ max-height:52vh; overflow-y:auto; scrollbar-width:thin; }}
.pkt {{ cursor:pointer; }}
.pkt:hover {{ background:#10161f; }}
.pkt-sum {{ flex:1; }}
.pkt-detail {{ display:none; border-left:2px solid var(--line); margin:0 0 .4rem 1.2rem;
               padding:.5rem .8rem; background:#0b0f16; border-radius:0 6px 6px 0; }}
.pkt-field {{ display:flex; gap:1rem; font-size:.72rem; padding:.18rem 0; }}
.pf-k {{ min-width:180px; color:var(--faint); font-family:ui-monospace,Menlo,monospace; }}
.pf-v {{ color:var(--txt); }}
.pkt-rawblock {{ margin-top:.4rem; border-top:1px solid var(--line); padding-top:.4rem; }}
.pkt-sampledump {{ margin-top:.4rem; }}
.pkt-sampledump pre {{ margin:.3rem 0 0; font-size:.62rem; line-height:1.35; color:var(--faint);
                       max-height:180px; overflow-y:auto; font-family:ui-monospace,Menlo,monospace;
                       border:1px solid var(--line); border-radius:6px; padding:.4rem .5rem; background:#080c12; }}
.pkt-rawblock pre {{ margin:.3rem 0 0; font-size:.64rem; color:var(--faint);
                     overflow-wrap:anywhere; white-space:pre-wrap; font-family:ui-monospace,Menlo,monospace; }}
.pl {{ font-weight:700; font-size:.66rem; letter-spacing:.04em; }}
.pl-phy {{ color:var(--dim); }}
.pl-sync {{ color:var(--amber); }}
.pl-l1 {{ color:var(--green); }}
.pl-mgmt {{ color:var(--blue); }}
.pl-detect {{ color:var(--red); }}
#alertglossary b {{ color:#fff; }}
.noalerts {{ padding:1.4rem .6rem; color:var(--dim); font-size:.82rem; text-align:center; }}
.alertrec {{ border:1px solid var(--line); border-left:3px solid var(--dim); border-radius:8px;
            padding:.6rem .8rem; margin:.5rem 0; background:var(--panel2); }}
.alertrec.sv-high {{ border-left-color:var(--red); }}
.alertrec.sv-med {{ border-left-color:var(--amber); }}
.alertrec.sv-low {{ border-left-color:var(--blue); }}
.alertrec.sv-info {{ border-left-color:var(--dim); }}
.ar-head {{ display:flex; gap:.8rem; align-items:baseline; }}
.ar-t {{ color:var(--faint); font-size:.66rem; font-family:ui-monospace,Menlo,monospace; }}
.ar-name {{ font-weight:700; font-size:.85rem; color:#fff; }}
.ar-sev {{ margin-left:auto; font-size:.62rem; font-weight:700; letter-spacing:.05em;
          text-transform:uppercase; padding:.12rem .5rem; border-radius:4px; }}
.sv-high .ar-sev {{ background:#3a0d0d; color:var(--red); }}
.sv-med .ar-sev {{ background:#2a2308; color:var(--amber); }}
.sv-low .ar-sev {{ background:#0d1f33; color:var(--blue); }}
.sv-info .ar-sev {{ background:#141a24; color:var(--dim); }}
.ar-meaning {{ font-size:.78rem; color:var(--dim); margin-top:.35rem; line-height:1.45; }}
.ar-raw {{ margin-top:.35rem; }}
.ar-raw summary {{ cursor:pointer; font-size:.64rem; color:var(--faint); }}
.ar-raw div {{ font-family:ui-monospace,Menlo,monospace; font-size:.66rem; color:var(--faint);
               overflow-wrap:anywhere; padding-top:.25rem; }}
.cap-tools {{ display:flex; gap:.45rem; margin:.4rem 0 .6rem; flex-wrap:wrap; }}
.cap-filters {{ display:flex; gap:.4rem; flex-wrap:wrap; margin-bottom:.6rem; }}
.chip {{
  font-size:.64rem; font-weight:600; font-family:ui-monospace,Menlo,monospace;
  border:1px solid var(--line); background:var(--panel2); color:var(--dim);
  border-radius:999px; padding:.22rem .6rem; cursor:pointer; touch-action:manipulation;
}}
.chip.on {{ color:#fff; border-color:var(--blue); background:#12233c; }}
.chip .n {{ color:var(--blue); margin-left:.3em; }}
.cap-table {{ border:1px solid var(--line); border-radius:8px; overflow:hidden; }}
.cap-tr {{ display:grid; grid-template-columns:3.4rem 5.2rem 1fr; font-size:.72rem;
          font-family:ui-monospace,SF Mono,Menlo,monospace; }}
.cap-tr > span {{ padding:.42rem .55rem; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }}
.cap-h {{ background:#141a24; color:var(--dim); font-weight:700; font-size:.64rem;
         letter-spacing:.08em; text-transform:uppercase; }}
.cap-h > span {{ padding:.35rem .55rem; }}
#caplist {{ max-height:46vh; overflow-y:auto; -webkit-overflow-scrolling:touch; }}
.cap-tr:not(.cap-h):nth-child(odd) {{ background:#0e131b; }}
.cap-tr .rk {{ font-weight:700; }}
.cap-tr .rk.alert {{ color:var(--red); }}
.cap-tr .rk.cell {{ color:var(--green); }}
.cap-tr .rk.pss {{ color:var(--amber); }}
.cap-tr .rk.iq {{ color:var(--violet); }}
.cap-tr .rk.cfg, .cap-tr .rk.tune, .cap-tr .rk.stat {{ color:var(--blue); }}
.cap-tr .rmeta {{ color:var(--dim); }}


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
<div class="tabs" role="tablist">
<button class="tab on" id="tab-mon" onclick="showTab('mon')" role="tab">Monitor</button>
<button class="tab" id="tab-scope" onclick="showTab('scope')" role="tab">RF Scope</button>
<button class="tab" id="tab-packets" onclick="showTab('packets')" role="tab">Packets</button>
<button class="tab" id="tab-alerts" onclick="showTab('alerts')" role="tab">Alerts</button>
<button class="tab" id="tab-cap" onclick="showTab('cap')" role="tab">Capture</button>
<button class="tab" id="tab-about" onclick="showTab('about')" role="tab">About</button>
</div>

<div id="pane-mon">
<div id="banner" class="alert ok">No anomalies detected (passive monitoring)</div>

<div class="card">
<div class="ct"><h2>Cellular bands</h2><span id="scaninfo"></span></div>
<!-- per-band rows: 4G LTE / 5G NR scan -->
<div id="bands"></div>
<details class="foot"><summary>What am I looking at?</summary><div>Signal bars = measured RF power (uncalibrated relative indicator; hardware AGC, DC-corrected). <b>CELL DETECTED</b> requires sustained PSS sync — no detection claim without it. Band/duplex label per 3GPP band plan; actual RAT confirmed only on sync decode.</div></details>
</div>

<div class="card">
<div class="ct"><h2>Band power history</h2><span id="histinfo">live</span></div>
<canvas id="hist" height="160"></canvas>
<details class="foot"><summary>About this chart</summary><div>Received RF power per band over time (last 5 min). Pick up your phone, key a Wi-Fi scan, or walk toward the window — the traces respond to real RF.</div></details>
</div>

<div class="card">
<div class="ct"><h2>Scan configuration</h2><span>RX-only · LO-validated</span></div>
<div class="presets">
<button class="preset" onclick="preset('2595,2680,2665,1950')">US default (B41·B7·B2)</button>
<button class="preset" onclick="preset('2550,2600,2650')">B41/n41 5G mid-band</button>
<button class="preset" onclick="preset('2680,2665')">B7 only</button>
<button class="preset" onclick="preset('2355')">B30 WCS (SiriusXM fringe)</button>
<button class="preset" onclick="preset('2130,2115')">B4/66 AWS (6/5 LO)</button>
<button class="preset" onclick="preset('1950,1975')">B2/25 PCS</button>
</div>
<div class="row">
<input id="scan" value="{scan}" autocapitalize="off" spellcheck="false" inputmode="numeric"/>
<button class="go" onclick="apply()">Apply</button>
<span id="msg"></span>
</div>
<details class="foot"><summary>Band reference</summary><div>MHz, comma-separated. Reachable downlinks: B41/n41 2496–2690 (US 5G mid-band) · B7/n7 2620–2690 · B30/B40 2350–2360 (WCS, next to SiriusXM satellite radio) · B2/25 1930–1995 (PCS) · B4/66 2110–2155 and B1 2110–2200 (AWS, via the 6/5 LO divider — 1842–2209 MHz envelope).</div></details>
</div>

<div class="card">
<div class="ct"><h2>Event log</h2><span>live JSONL telemetry</span></div>
<div id="log"></div>
</div>
</div><!-- /pane-mon -->

<div id="pane-scope" style="display:none">
<div class="card">
<div class="ct"><h2>RF Scope</h2><span id="scopeinfo">live 4G/5G I/Q from the ESP32-S3 dump engine</span></div>
<div class="row" style="margin-bottom:.7rem">
<button class="go" id="listen" onclick="toggleListen()">&#9654; Listen</button>
<span id="listenmsg" style="font-size:.7rem;color:var(--dim);align-self:center">FM-demodulated audio of the tuned 4G/5G band</span>
</div>
<canvas id="wave" height="140"></canvas>
<div class="scope-label">I/Q waveform — latest 512 samples (16 MS/s, tuned 4G/5G band)</div>
<canvas id="spec" height="160"></canvas>
<div class="scope-label">Spectrum — 256-bin power vs frequency offset from LO</div>
<canvas id="wf" height="180"></canvas>
<div class="scope-label">Waterfall — spectrum history (newest at top)</div>
<canvas id="const" height="200"></canvas>
<div class="scope-label">I/Q constellation — each dot is one sample of the live capture (cloud = noise; shapes = modulation)</div>
<details class="foot"><summary>How the scope works</summary><div>Raw samples streamed from the undocumented Wi-Fi dump engine (DMA ring over 2×64 KB SRAM) on the currently tuned 4G LTE / 5G NR band. Waveform shows the downlink signal; the spectrum and waterfall reveal carriers, interference and bursts across the captured bandwidth. Receive-only; no transmission ever occurs (tx_audit stays 0).</div></details>
</div>
</div><!-- /pane-scope -->

<div id="pane-packets" style="display:none">
<div class="card">
<div class="ct"><h2>Air interface</h2><span id="pktinfo">0 packets</span></div>
<div class="pkt-tools">
<button class="preset" id="pkt-pause" onclick="pktPause()">Pause</button>
<button class="preset" id="pkt-follow" onclick="pktFollowToggle()" style="border-color:var(--blue)">Follow ✓</button>
<button class="preset" id="pkt-clear" onclick="pktClear()">Clear</button>
<button class="preset" id="pkt-pcap" onclick="pcapDownload()">Download .pcap</button>
</div>
<div class="pkt-filters" id="pktfilters"></div>
<div class="cap-table">
<div class="cap-tr cap-h"><span>time</span><span>layer</span><span>summary</span></div>
<div id="pktlist"></div>
</div>
<details class="foot"><summary>What is a "packet" here?</summary><div>
Each row is one decoded event from the air interface, presented Wireshark-style (time · protocol layer · summary). LTE downlink channels broadcast continuously; as the decode chain grows (PSS sync → SSS → PCI → PBCH/MIB → paging), each decoded element appears here as its own row. Phones are never identified by IMSI on the air — LTE uses temporary identities (S-TMSI/GUTI) — so device activity shows up as paging and RRC events per cell. The .pcap export opens in Wireshark/tshark for offline analysis.
</div></details>
</div>
</div><!-- /pane-packets -->

<div id="pane-alerts" style="display:none">
<div class="card">
<div class="ct"><h2>Detection alerts</h2><span id="alertinfo">no alerts</span></div>
<div id="alertlist"></div>
<details class="foot"><summary>What do these alerts mean?</summary><div id="alertglossary">
<p><b>IMSI Requested</b> — the network asked a phone for its raw identity (IMSI) after it had already authenticated. Legitimate networks almost never need this; IMSI catchers use it to enumerate subscribers. <i>Severity: High when it happens outside attach; Low otherwise.</i></p>
<p><b>2G Downgrade Redirect</b> — a connection was steered to a 2G/GERAN cell (or released with a redirect). 2G has weak encryption and no network authentication of the tower — the classic downgrade attack used by stingrays. <i>Severity: High.</i></p>
<p><b>SIB6/7 Downgrade</b> — the broadcast system information priorities were changed to prefer 3G/2G over 4G, pushing phones onto weaker legacy networks. <i>Severity: High.</i></p>
<p><b>Null Cipher</b> — traffic was moved to EEA0/NEA0, i.e. <i>unencrypted</i> on an otherwise encrypted network. Sometimes used legitimately by operators, but also the simplest interception enabler. <i>Severity: High.</i></p>
<p><b>Incomplete SIB</b> — a cell broadcast system information block with missing/zeroed entries. Cheap fake cells often emit malformed SIBs. <i>Severity: Medium.</i></p>
<p><b>Unexpected Cell Change</b> — the serving cell's PCI or TAC changed while the phone stayed put (and not at a handover boundary). A deployed catcher typically appears as a brand-new cell ID. <i>Severity: Medium.</i></p>
<p><b>RF Anomaly</b> — power spikes or sustained saturation outside normal patterns. Corroborating evidence, not proof on its own. <i>Severity: Low.</i></p>
<p><b>Diagnostic</b> — information from the diagnostic watch-list (identity requests, suspicious reject causes). <i>Severity: Informational.</i></p>
<p>Passive-capable detections (cell changes, SIB anomalies, RF patterns) run on live captures. Active-UE-dependent detections (identity requests, null cipher, downgrades) require the UE-side event stream and run in simulation/replay until that hardware path exists.</p>
</div></details>
</div>
</div><!-- /pane-alerts -->

<div id="pane-cap" style="display:none">
<div class="card">
<div class="ct"><h2>Packet capture</h2><span id="capinfo">0 records</span></div>
<div class="cap-tools">
<button class="preset" id="cap-pause" onclick="capPause()">Pause</button>
<button class="preset" id="cap-clear" onclick="capClear()">Clear</button>
<button class="preset" id="cap-dl" onclick="capDownload()">Download .jsonl</button>
</div>
<div class="cap-filters" id="capfilters"></div>
<div class="cap-table">
<div class="cap-tr cap-h"><span>t</span><span>kind</span><span>detail</span></div>
<div id="caplist"></div>
</div>
<details class="foot"><summary>Record kinds &amp; export</summary><div>Full-fidelity record of every telemetry frame the device has sent since page load. Filter by kind with the chips above; click Download for newline-delimited JSON suitable for offline analysis. pss = per-band 4G/5G sync search, iq = raw capture window, tune = LO retune, cell/alert = detection engine output.</div></details>
</div>
</div><!-- /pane-cap -->

<div id="pane-about" style="display:none">
<div class="card">
<div class="ct"><h2>About ORCA</h2><span>how it works</span></div>
<div class="about">
<p><b>ORCA</b> is a passive cell-site simulator (CSS / IMSI-catcher) detector built on an ESP32-S3's undocumented Wi-Fi radio, driven as a receive-only SDR. It scans LTE bands, searches for Primary Sync Signals, and runs the same class of detection heuristics EFF's Rayhunter pioneered — entirely without a baseband.</p>
<p><b>RX-only guarantee:</b> three layers — the TX control register is never written, TX PHY functions are never linked, and a runtime audit counter must stay 0. The ESP32-S3 LO tunes 2196–2806 MHz directly and 1842–2209 MHz via the 6/5 divider path (clean-roomed from esp-sdr).</p>
<p><b>Signal chain:</b> dump-engine DMA ring → 10-bit I/Q unpack → DC correction → fixed-gain power (bars) → 3-root PSS correlation (sync + PCI root) → detection engine (9 analyzers). Full 4G LTE SSS/PBCH decode and SIB parsing run in the host sim harness.</p>
<p><b>Tools:</b> <b>Monitor</b> — per-band 4G/5G scan state. <b>RF Scope</b> — oscilloscope, spectrum and waterfall of the raw captures, plus <b>Listen</b> (FM-demodulated audio of the tuned band: on-channel signals are audible; the periodic retunes sweep the band plan). <b>Capture</b> — full telemetry record with filters and JSONL export.</p>
<p><b>Credits:</b> Rayhunter (EFF) — detection heuristics · newmodem — ESP32-S3 RX engine bring-up · esp-sdr / ESPARGOS — LO divider & capture registers · esp32-space-observatory — SDR techniques. See the README for full citations.</p>
</div>
</div>
</div><!-- /pane-about -->

<div class="foot" style="text-align:center;margin:1.2rem 0 .4rem">
ORCA — clean-room passive IMSI-catcher detection inspired by EFF Rayhunter · strictly receive-only · MIT-No-Claude license
</div>
</div>
<script>
const fmt = n => (n==null?'–':n);
let scanlist = [];

function bandRow(b) {{
  // Sustained sync = 3+ consecutive hits at the same root+offset.
  const det = (b.streak || 0) >= 3;
  const st = det ? ['CELL DETECTED','ok'] : (b.live ? ['RECEIVING','rx'] : ['listening','idle']);
  // Signal bars from measured RF power (per-mille of ADC full-scale,
  // DC-corrected, hardware AGC). Uncalibrated relative indicator:
  // observed live range on this hardware is ~10 (noise floor) to ~250
  // (strong nearby transmitter), so thresholds span that window.
  // Stronger signal = more bars.
  let level;
  if ((b.streak || 0) >= 3) level = 5;
  else if (b.rssi >= 180) level = 5;
  else if (b.rssi >= 90) level = 4;
  else if (b.rssi >= 45) level = 3;
  else if (b.rssi >= 20) level = 2;
  else if (b.rssi > 0) level = 1;
  else level = 0;
  let bars = '';
  for (let s=1; s<=5; s++) {{
    const warn = (level>=1 && level<=2) ? ' lowwarn' : '';
    bars += `<i class='sg${{s<=level?(" on"+warn):""}}'></i>`;
  }}
  const rat = b.band + (b.tech ? ' · ' + b.tech : '');
  const badge = b.live === false ? '<span class="badge dead">CAPTURE STALLED</span>' : '';
  return `<div class="band">
    <span class="bars">${{bars}}</span>
    <div class="bfreq">
      <div class="f">${{b.mhz}} MHz <span class="rat">(${{rat}})</span>${{badge}}</div>
    </div>
    <div class="bstate ${{st[1]}}">${{st[0]}}</div>
  </div>`;
}}

function showTab(t) {{
  for (const k of ['mon','scope','packets','alerts','cap','about']) {{
    document.getElementById('pane-'+k).style.display = (k===t) ? '' : 'none';
    document.getElementById('tab-'+k).classList.toggle('on', k===t);
  }}
}}

// ---- Band power history chart ----
const hist = new Map();  // mhz -> rssi samples
const HIST_COLORS = ['#4d9fff', '#3fd68c', '#e3b341', '#c297ff', '#f47067', '#79c0ff', '#7ee787'];
function drawHist(state) {{
  const c = document.getElementById('hist');
  if (!c || document.getElementById('pane-mon').style.display === 'none') return;
  const x = fitCanvas(c);
  const W = c.clientWidth, H = c.height;
  x.fillStyle = '#07090d'; x.fillRect(0, 0, W, H);
  // grid
  x.strokeStyle = '#1f2733'; x.lineWidth = 1;
  for (let g = 1; g < 4; g++) {{
    x.beginPath(); x.moveTo(0, H*g/4); x.lineTo(W, H*g/4); x.stroke();
  }}
  let maxV = 10;
  for (const h of hist.values()) maxV = Math.max(maxV, ...h);
  const nice = Math.ceil(maxV / 50) * 50;
  let i = 0;
  for (const [mhz, h] of hist) {{
    const col = HIST_COLORS[i % HIST_COLORS.length];
    x.strokeStyle = col; x.lineWidth = 1.6; x.beginPath();
    for (let k = 0; k < h.length; k++) {{
      const px = k / 319 * W;
      const py = H - Math.min(1, h[k] / nice) * (H - 6) - 3;
      k === 0 ? x.moveTo(px, py) : x.lineTo(px, py);
    }}
    x.stroke();
    // legend dot + label at the right end
    if (h.length) {{
      const ly = H - Math.min(1, h[h.length-1] / nice) * (H - 6) - 3;
      x.fillStyle = col;
      x.beginPath(); x.arc(W - 34, ly.clamp(8, H-8), 3, 0, 6.3); x.fill();
      x.font = '10px ui-monospace,Menlo,monospace';
      x.fillText(mhz, W - 28, ly.clamp(8, H-8) + 3);
    }}
    i++;
  }}
  // scale label
  x.fillStyle = '#5a6472'; x.font = '10px ui-monospace,Menlo,monospace';
  x.fillText('0', 4, H - 4);
  x.fillText(String(nice), 4, 12);
  document.getElementById('histinfo').textContent = hist.size + ' bands · last ' +
    Math.round([...hist.values()][0]?.length * (state ? 4 : 4)) + ' samples';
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

    // Per-band power history (for the live chart).
    for (const bd of s.bands) {{
      let h = hist.get(bd.mhz);
      if (!h) {{ h = []; hist.set(bd.mhz, h); }}
      h.push(bd.rssi);
      if (h.length > 320) h.shift();
    }}
    drawHist(s);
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

// ---- RF Scope: waveform + FFT + waterfall over /api/iq ----
const N = 512, BINS = 256;
function hexWords(hex) {{
  const out = new Uint32Array(hex.length / 8);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.substr(i*8, 8), 16);
  return out;
}}
function unpack(w) {{
  // 10-bit fields, I in [0:10), Q in [10:20) — signed, scaled to i16 <<6 (matches firmware unpack_word)
  const i10 = w & 0x3FF, q10 = (w >> 10) & 0x3FF;
  const si = (i10 << 22) >> 22, sq = (q10 << 22) >> 22;
  return [si << 6, -(sq << 6)];
}}
function fitCanvas(c) {{
  const dpr = window.devicePixelRatio || 1;
  const w = c.clientWidth, h = c.height;
  if (c.width !== w * dpr) {{ c.width = w * dpr; c.style.height = h + 'px'; }}
  const x = c.getContext('2d');
  x.setTransform(dpr, 0, 0, dpr, 0, 0);
  return x;
}}
let wfRows = [];
let peakHold = new Float64Array(BINS);
async function scope() {{
  if (document.getElementById('pane-scope').style.display === 'none') return;
  try {{
    // Ask for a fresh capture, then read it (the record lands one poll
    // later via the reader thread).
    fetch('/api/iq/refresh').catch(() => {{}});
    const r = await fetch('/api/iq');
    if (!r.ok) return;
    const j = await r.json();
    if (!j.hex) return;
    const words = hexWords(j.hex);
    if (words.length < N) return;
    feedAudio(words);
    // Waveform
    const wc = document.getElementById('wave');
    const wx = fitCanvas(wc);
    const W = wc.clientWidth, H = wc.height;
    wx.fillStyle = '#07090d'; wx.fillRect(0, 0, W, H);
    wx.strokeStyle = '#1f2733'; wx.beginPath(); wx.moveTo(0, H/2); wx.lineTo(W, H/2); wx.stroke();
    for (const [col, sign] of [['#4d9fff', 1], ['#e3b341', -1]]) {{
      wx.strokeStyle = col; wx.lineWidth = 1.2; wx.beginPath();
      for (let k = 0; k < N; k++) {{
        const v = unpack(words[k])[sign > 0 ? 0 : 1] / 32768;
        const y = H/2 - v * H * 0.45;
        const x = k / N * W;
        k === 0 ? wx.moveTo(x, y) : wx.lineTo(x, y);
      }}
      wx.stroke();
    }}
    // FFT (radix-2, real inputs packed as complex, Hann window)
    const re = new Float64Array(BINS), im = new Float64Array(BINS);
    for (let k = 0; k < BINS; k++) {{
      const [i, q] = unpack(words[k]);
      const hann = 0.5 * (1 - Math.cos(2 * Math.PI * k / (BINS - 1)));
      re[k] = i / 32768 * hann; im[k] = q / 32768 * hann;
    }}
    // in-place iterative FFT
    for (let len = 2; len <= BINS; len <<= 1) {{
      const ang = -2 * Math.PI / len;
      for (let i = 0; i < BINS; i += len) {{
        for (let j = 0; j < len/2; j++) {{
          const c = Math.cos(ang*j), s = Math.sin(ang*j);
          const tr = re[i+j+len/2]*c - im[i+j+len/2]*s;
          const ti = re[i+j+len/2]*s + im[i+j+len/2]*c;
          re[i+j+len/2] = re[i+j] - tr; im[i+j+len/2] = im[i+j] - ti;
          re[i+j] += tr; im[i+j] += ti;
        }}
      }}
    }}
    const mag = new Float64Array(BINS);
    let mx = 1e-9;
    for (let k = 0; k < BINS; k++) {{ mag[k] = Math.hypot(re[k], im[k]); if (mag[k] > mx) mx = mag[k]; }}
    // Spectrum: shift so LO (DC) is centered
    const sc = document.getElementById('spec');
    const sx = fitCanvas(sc);
    const SW = sc.clientWidth, SH = sc.height;
    sx.fillStyle = '#07090d'; sx.fillRect(0, 0, SW, SH);
    // Peak-hold trace (max per bin since page load) — dim amber.
    if (peakHold.length !== BINS) peakHold = new Float64Array(BINS);
    for (let k = 0; k < BINS; k++) peakHold[k] = Math.max(peakHold[k], mag[k]);
    sx.strokeStyle = 'rgba(227,179,65,.35)'; sx.lineWidth = 1;
    sx.beginPath();
    for (let k = 0; k < BINS; k++) {{
      const kk = (k + BINS/2) % BINS;
      const db = 20 * Math.log10(peakHold[kk] / mx + 1e-12);
      const y = SH - Math.max(0, (db + 70) / 70) * SH;
      const x = k / BINS * SW;
      k === 0 ? sx.moveTo(x, y) : sx.lineTo(x, y);
    }}
    sx.stroke();
    // Live trace — bright blue on top.
    sx.strokeStyle = '#4d9fff'; sx.lineWidth = 1.2;
    sx.beginPath();
    for (let k = 0; k < BINS; k++) {{
      const kk = (k + BINS/2) % BINS; // fftshift
      const db = 20 * Math.log10(mag[kk] / mx + 1e-12);
      const y = SH - Math.max(0, (db + 70) / 70) * SH;
      const x = k / BINS * SW;
      k === 0 ? sx.moveTo(x, y) : sx.lineTo(x, y);
    }}
    sx.stroke();
    // Constellation: scatter the raw samples.
    {{
      const cc = document.getElementById('const');
      const cx = fitCanvas(cc);
      const CW = cc.clientWidth, CH = cc.height;
      cx.fillStyle = '#07090d'; cx.fillRect(0, 0, CW, CH);
      // axes
      cx.strokeStyle = '#1f2733';
      cx.beginPath(); cx.moveTo(CW/2, 0); cx.lineTo(CW/2, CH); cx.stroke();
      cx.beginPath(); cx.moveTo(0, CH/2); cx.lineTo(CW, CH/2); cx.stroke();
      // scale: max |I|,|Q| over the window (with floor)
      let m = 1;
      for (let k = 0; k < N; k++) {{
        const [iv, qv] = unpack(words[k]);
        m = Math.max(m, Math.abs(iv), Math.abs(qv));
      }}
      cx.fillStyle = 'rgba(77,159,255,.55)';
      for (let k = 0; k < N; k += 2) {{
        const [iv, qv] = unpack(words[k]);
        const px = CW/2 + (iv / m) * (CW/2 - 6);
        const py = CH/2 - (qv / m) * (CH/2 - 6);
        cx.fillRect(px - 1, py - 1, 2, 2);
      }}
    }}
    // Waterfall: push magnitudes (dB, normalized), draw last 90 rows.
    // IMPORTANT: putImageData bypasses the context transform, so the
    // ImageData must be built at DEVICE resolution (CSS px * dpr) —
    // otherwise it only fills the top-left 1/dpr of the canvas.
    const row = new Uint8Array(BINS);
    for (let k = 0; k < BINS; k++) {{
      const db = 20 * Math.log10(mag[k] / mx + 1e-12);
      row[k] = Math.max(0, Math.min(255, Math.round((db + 70) / 70 * 255)));
    }}
    wfRows.push(row);
    if (wfRows.length > 90) wfRows.shift();
    const fc = document.getElementById('wf');
    const fx = fitCanvas(fc);
    const dpr = window.devicePixelRatio || 1;
    const FW = Math.round(fc.clientWidth * dpr), FH = Math.round(fc.height * dpr);
    // Draw in device-pixel space (identity transform for putImageData).
    fx.setTransform(1, 0, 0, 1, 0, 0);
    fx.fillStyle = '#07090d'; fx.fillRect(0, 0, FW, FH);
    const img = fx.createImageData(FW, FH);
    // nearest-neighbor map: x -> bin (fftshifted), y -> row
    for (let y = 0; y < FH; y++) {{
      const ri = Math.min(wfRows.length - 1, Math.floor(y / FH * wfRows.length));
      const r = wfRows[wfRows.length - 1 - ri]; // newest at top
      for (let x = 0; x < FW; x++) {{
        const bin = ((Math.floor(x / FW * BINS) + BINS/2) % BINS) | 0;
        const v = r[bin] / 255;
        // inferno-like colormap
        const o = (y * FW + x) * 4;
        img.data[o]   = Math.round(255 * Math.min(1, 1.5 * v));
        img.data[o+1] = Math.round(255 * Math.min(1, v * v));
        img.data[o+2] = Math.round(255 * Math.min(1, Math.max(0, 1.4 * v - 0.4)));
        img.data[o+3] = 255;
      }}
    }}
    fx.putImageData(img, 0, 0);
    document.getElementById('scopeinfo').textContent =
      'live I/Q · ' + j.mhz + ' MHz · capture t=' + j.t;
  }} catch (e) {{}}
}}
setInterval(scope, 1200);

// ---- Packets tab: Wireshark-style air-interface event list ----
// Layer model (grows as the decode chain lands):
//   PHY  = radio/front-end events (tune, capture health, power)
//   SYNC = PSS/SSS correlation results
//   L1   = decoded transport bits (PBCH/MIB once wired)
//   L3/NAS = RRC/NAS events (paging, identity — future)
const PKT_LAYERS = {{  tune: 'PHY', stat: 'PHY', pss: 'SYNC', cell: 'L1', iq: 'PHY',
  cfg: 'Mgmt', alert: 'Detect'
}};
// Client-side band plan (mirrors the panel's band_label match order).
function bandOf(mhz) {{
  if (mhz >= 2620 && mhz <= 2690) return 'B7/n7 FDD downlink';
  if (mhz >= 2496 && mhz <= 2690) return 'B41/n41 TDD (US 5G mid-band)';
  if (mhz >= 2350 && mhz <= 2360) return 'B30 WCS / B40 — next to SiriusXM satellite radio';
  if (mhz >= 2110 && mhz <= 2155) return 'B4/66 AWS FDD downlink';
  if (mhz >= 2156 && mhz <= 2200) return 'B1/n1 FDD downlink';
  if (mhz >= 1930 && mhz <= 1995) return 'B2/25 PCS FDD downlink';
  if (mhz >= 1805 && mhz <= 1880) return 'B3/n3 FDD downlink';
  return 'outside the known band plan';
}}
const PKT_SUMMARY = {{
  tune: r => 'Tune → ' + (r.mhz ?? '?') + ' MHz',
  stat: r => 'Status: tx_audit=' + (r.txaudit ?? '?') + (r.mon === false ? ' (monitoring off)' : ''),
  pss: r => 'PSS search @ ' + (r.mhz ?? '?') + ' MHz — q=' + (r.q ?? '?') +
            (r.sync === true ? ' SYNC (root ' + (r.n2 ?? '?') + ')' : ' no sync'),
  cell: r => 'Cell: PCI-root ' + (r.n2 ?? '?') + ' q=' + (r.q ?? '?'),
  iq: r => 'IQ capture (' + (r.mhz ?? '?') + ' MHz, ' + (r.n ?? 0) + ' words)',
  cfg: r => 'Config: ' + (r.scan ?? r.err ?? '?'),
  alert: r => 'Detection: ' + (r.a ?? '?')
}};
let pktPaused = false;
function pktPause() {{
  pktPaused = !pktPaused;
  document.getElementById('pkt-pause').textContent = pktPaused ? 'Resume' : 'Pause';
}}
function pktClear() {{ renderPackets(); }}
async function pcapDownload() {{
  try {{
    const r = await fetch('/api/pcap');
    if (!r.ok) return;
    const blob = await r.blob();
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = 'orca-session-' + Date.now() + '.pcap';
    a.click();
    URL.revokeObjectURL(a.href);
  }} catch (e) {{}}
}}
// Human labels + formatting for every known record field.
const PKT_FIELDS = {{
  t:   ['tick', v => v],
  k:   ['kind', v => v],
  mhz: ['freq', v => v + ' MHz'],
  q:   ['PSS peak/mean', v => v],
  n2:  ['PSS root idx', v => v],
  off: ['sample offset', v => v],
  rssi:['RSSI (per-mille FS)', v => v + ' / 1000'],
  agc: ['AGC index', v => v],
  sync:['PSS sync', v => v === true ? 'yes' : 'no'],
  live:['capture live', v => v === true ? 'yes' : 'no'],
  sv:  ['severity', v => ['info','low','medium','high'][v] ?? v],
  a:   ['analyzer', v => v],
  mon: ['monitoring', v => v === true ? 'on' : 'off'],
  txaudit: ['TX audit (writes to TX reg)', v => v],
  n:   ['samples', v => v],
  hex: ['IQ payload', v => 'IQ payload', true],
  scan:['scan list', v => v],
  err: ['error', v => v],
  s:   ['sub', v => v],
  c:   ['control reg', v => '0x' + (v >>> 0).toString(16)],
  src: ['source reg', v => '0x' + (v >>> 0).toString(16)],
  mu:  ['memory-use', v => '0x' + (v >>> 0).toString(16)],
  wi:  ['write index', v => v],
  g:   ['gain reg', v => '0x' + (v >>> 0).toString(16)],
  d:   ['data len', v => v],
  w0:  ['word[0]', v => '0x' + (v >>> 0).toString(16)],
  w1:  ['word[1]', v => '0x' + (v >>> 0).toString(16)],
  w2:  ['word[2]', v => '0x' + (v >>> 0).toString(16)],
  band:['band', v => v],
  msg: ['message', v => v]
}};
let pktOpen = new Set();   // expanded row keys (tick+kind)
let pktCache = {{}};         // row key -> raw line (client-side buffer)
function pktToggle(key) {{
  const wasOpen = pktOpen.has(key);
  if (wasOpen) pktOpen.delete(key); else pktOpen.add(key);
  const det = document.getElementById('pdt-' + key);
  const row = document.querySelector('.pkt[data-key="' + key + '"]');
  if (det) det.style.display = pktOpen.has(key) ? 'block' : 'none';
  if (row) row.querySelector('.pkt-sum').textContent =
    row.querySelector('.pkt-sum').textContent.replace(/[▸▾]/, pktOpen.has(key) ? '▾' : '▸');
  if (pktOpen.has(key)) {{
    // Expanding a row = inspecting: freeze the view so the detail pane
    // stays put instead of being carried away by follow mode.
    if (pktFollow) pktFollowToggle();
    row?.scrollIntoView({{ block: 'center' }});
    renderPktDetail(key);
  }}
}}
function renderPktDetail(key) {{
  const el = document.getElementById('pdt-' + key);
  if (!el) return;
  const line = pktCache[key];
  {{
    if (!line) {{ el.innerHTML = '<div class="pkt-field">record scrolled out of the buffer</div>'; return; }}
    let o; try {{ o = JSON.parse(line); }} catch (e) {{ el.innerHTML = '<div class="pkt-field">unparseable</div>'; return; }}
    let rows = '';
    for (const [fkey, val] of Object.entries(o)) {{
      const spec = PKT_FIELDS[fkey];
      const [label, fmt, isHex] = spec || [fkey, v => v, false];
      if (isHex && typeof val === 'string' && val.length > 128) {{
        // IQ payload — SUPER VERBOSE: decode every sample, compute
        // stats and a real 512-point FFT power spectrum (client-side).
        const n = val.length / 8;
        const re = [], im = [];
        let minI = 1e9, maxI = -1e9, sumI = 0, minQ = 1e9, maxQ = -1e9, sumQ = 0;
        for (let i = 0; i < n; i++) {{
          const w = parseInt(val.substr(i * 8, 8), 16);
          const q = w & 0xfff, iv = (w >> 16) & 0xfff;
          re.push(iv); im.push(q);
          if (iv < minI) minI = iv; if (iv > maxI) maxI = iv; sumI += iv;
          if (q < minQ) minQ = q; if (q > maxQ) maxQ = q; sumQ += q;
        }}
        // 512-point radix-2 FFT (client-side, for the spectrum summary)
        const N = 512;
        const bitrev = x => {{ let r = 0; for (let b = 1; b < N; b <<= 1) {{ r = (r << 1) | (x & 1); x >>= 1; }} return r; }};
        const fr = [], fi = [];
        for (let i = 0; i < N; i++) {{ const j = bitrev(i); fr.push(re[j]); fi.push(im[j]); }}
        // DIT butterflies on the reversed order
        for (let len = 2; len <= N; len <<= 1) {{
          const half = len >> 1, ang = -2 * Math.PI / len;
          for (let i = 0; i < N; i += len) {{
            for (let j = 0; j < half; j++) {{
              const wr = Math.cos(ang * j), wi = Math.sin(ang * j);
              const tr = fr[i + j + half] * wr - fi[i + j + half] * wi;
              const ti = fr[i + j + half] * wi + fi[i + j + half] * wr;
              fr[i + j + half] = fr[i + j] - tr; fi[i + j + half] = fi[i + j] - ti;
              fr[i + j] += tr; fi[i + j] += ti;
            }}
          }}
        }}
        const pow = [];
        for (let i = 0; i < N; i++) pow.push(fr[i] * fr[i] + fi[i] * fi[i]);
        const binHz = 16e6 / N;   // 16 MS/s capture
        const top = pow.map((p, i) => ({{ p, i }})).sort((a, b) => b.p - a.p).slice(0, 6);
        const maxP = top[0].p || 1;
        const spec = top.map(t =>
          `${{((t.i * binHz) / 1e6).toFixed(2)}} MHz ${{t.i < N / 2 ? '+' : '-'}}offset` +
          ` (${{(100 * t.p / maxP).toFixed(0)}}%)`).join(' · ');
        rows += `<div class="pkt-field"><span class="pf-k">IQ payload — full decode</span>` +
          `<span class="pf-v">${{n}} samples · ${{val.length / 2}} bytes · ~${{Math.round(n / 16)}} µs @ 16 MS/s<br>` +
          `I: min ${{minI}} max ${{maxI}} mean ${{(sumI / n).toFixed(1)}} · Q: min ${{minQ}} max ${{maxQ}} mean ${{(sumQ / n).toFixed(1)}} (12-bit each)<br>` +
          `<b>FFT (512-pt): strongest bins</b> — ${{spec}}</span></div>`;
        rows += `<div class="pkt-sampledump"><div class="pf-k">all ${{n}} samples (idx · I · Q · |mag|)</div>` +
          `<pre>${{Array.from({{length: n}}, (_, i) =>
            String(i).padStart(3) + '  I=' + String(re[i]).padStart(4) + '  Q=' + String(im[i]).padStart(4) +
            '  |' + Math.round(Math.hypot(re[i] - 2048, im[i] - 2048))).join(String.fromCharCode(10))}}</pre></div>`;
      }} else {{
        rows += `<div class="pkt-field"><span class="pf-k">${{label}}</span><span class="pf-v">${{fmt(val)}}</span></div>`;
      }}
    }}
    // Context block: size + per-kind decoded extras
    let extra = '';
    if (o.k === 'pss') {{
      extra = `<div class="pkt-field"><span class="pf-k">sync decision</span>` +
              `<span class="pf-v">threshold q&gt;60 (noise floor measured: median 9, p99 19) — ${{o.sync === true ? 'ABOVE threshold' : 'below threshold'}}${{o.sync === true ? '' : ', no sync claimed'}}</span></div>`;
    }}
    if (o.k === 'tune') {{
      extra = `<div class="pkt-field"><span class="pf-k">band plan</span>` +
              `<span class="pf-v">${{bandOf(o.mhz)}}${{(o.mhz >= 1842 && o.mhz <= 2209) ? ' · tuned via the 6/5 LO divider (alt envelope)' : ' · normal LO envelope'}}</span></div>`;
    }}
    el.innerHTML =
      `<div class="pkt-field"><span class="pf-k">record size</span><span class="pf-v">${{line.length}} bytes on the wire</span></div>` +
      rows + extra +
      `<div class="pkt-rawblock"><div class="pf-k">raw record</div><pre>${{line.replace(/</g,'&lt;')}}</pre></div>`;
  }}
}}
function pktRow(l) {{
  let o; try {{ o = JSON.parse(l); }} catch (e) {{ return ''; }}
  const kind = o.k || '?';
  const layer = PKT_LAYERS[kind] || kind;
  const sum = (PKT_SUMMARY[kind] || (() => kind))(o);
  const cls = layer === 'Detect' ? 'pl-detect' : layer === 'SYNC' ? 'pl-sync' :
              layer === 'L1' ? 'pl-l1' : layer === 'Mgmt' ? 'pl-mgmt' : 'pl-phy';
  const t = o.t ?? '';
  const key = t + '-' + kind;      // unique within a tick (one record per kind)
  pktCache[key] = l;
  const isOpen = pktOpen.has(key);
  return `<div class="cap-tr pkt" data-key="${{key}}" onclick="pktToggle('${{key}}')"><span class="rmeta">${{t}}</span>` +
         `<span class="pl ${{cls}}">${{layer}}</span>` +
         `<span class="rmeta pkt-sum">${{sum}} ${{isOpen ? '▾' : '▸'}}</span></div>` +
         `<div class="pkt-detail" id="pdt-${{key}}" style="display:${{isOpen ? 'block' : 'none'}}"></div>`;
}}
// Follow mode: like a terminal — while ON the list auto-scrolls to the
// newest row; scrolling up manually turns it off (and back on if you
// return to the bottom).
let pktFollow = true;
let pktProg = 0;   // guard: programmatic scrolls must not touch follow mode
function pktScrollTo(list, top) {{
  pktProg = 1;
  list.scrollTop = top;
  requestAnimationFrame(() => {{ pktProg = 0; }});
}}
async function pktTick() {{
  if (document.getElementById('pane-packets').style.display === 'none') return;
  if (pktPaused) return;
  try {{
    const r = await fetch('/api/all');
    if (!r.ok) return;
    const j = await r.json();
    const list = document.getElementById('pktlist');
    const atBottom = list.scrollHeight - list.scrollTop - list.clientHeight < 48;
    // Anchor: first VISIBLE row when following is off, so the rebuild
    // (which trims the head of the buffer) doesn't yank the view.
    let anchorKey = null, anchorViewTop = 0, anchorContentTop = 0;
    if (!pktFollow) {{
      const lrect = list.getBoundingClientRect();
      for (const r of list.querySelectorAll('.pkt')) {{
        if (r.getBoundingClientRect().bottom > lrect.top) {{
          anchorKey = r.dataset.key;
          // Clamp: a row clipped at the top edge has a negative offset;
          // leaving it negative nudges the view down on every refresh.
          anchorViewTop = Math.max(0, r.getBoundingClientRect().top - lrect.top);
          anchorContentTop = anchorViewTop + list.scrollTop;
          break;
        }}
      }}
    }}
    const shown = j.lines.slice(-300);   // chronological: oldest first
    pktCache = {{}};
    list.innerHTML = shown.map(pktRow).join('');
    document.getElementById('pktinfo').textContent =
      j.n + ' packets' + (pktPaused ? ' (paused)' : '') + (pktFollow ? '' : ' · paused scroll');
    if (pktFollow && atBottom) {{
      pktScrollTo(list, list.scrollHeight);
    }} else if (anchorKey) {{
      // Keep the anchored row at the same viewport position.
      const a = list.querySelector('.pkt[data-key="' + anchorKey + '"]');
      if (a) {{
        const lrect = list.getBoundingClientRect();
        const nowContentTop = a.getBoundingClientRect().top - lrect.top + list.scrollTop;
        pktScrollTo(list, nowContentTop - anchorViewTop);
      }}
    }}
    // Re-populate any rows the user has expanded (the list rebuild
    // wipes their detail panes).
    for (const key of pktOpen) renderPktDetail(key);
  }} catch (e) {{}}
}}
function pktFollowToggle() {{
  pktFollow = !pktFollow;
  const b = document.getElementById('pkt-follow');
  b.textContent = pktFollow ? 'Follow ✓' : 'Follow';
  b.style.borderColor = pktFollow ? 'var(--blue)' : 'var(--line)';
  if (pktFollow) {{
    const list = document.getElementById('pktlist');
    pktScrollTo(list, list.scrollHeight);
  }}
}}
setInterval(pktTick, 1200);
document.addEventListener('DOMContentLoaded', () => {{
  const list = document.getElementById('pktlist');
  list.addEventListener('scroll', () => {{
    if (pktPaused || pktProg) return;   // ignore our own scroll writes
    const atBottom = list.scrollHeight - list.scrollTop - list.clientHeight < 48;
    if (atBottom !== pktFollow) pktFollowToggle();
  }}, {{ passive: true }});
}});

// ---- Alerts tab ----
const SEV_NAMES = ['Informational', 'Low', 'Medium', 'High'];
const SEV_CLASS = ['sv-info', 'sv-low', 'sv-med', 'sv-high'];
const ALERT_MEANING = {{
  'ImsiRequested': 'The network asked for a raw subscriber identity (IMSI) — the classic catcher move. Legitimate networks rarely need it after authentication.',
  'ConnectionRedirect2gDowngrade': 'Connection steered toward 2G — weak encryption, no tower authentication. Classic downgrade attack.',
  'LteSib6And7Downgrade': 'Broadcast priorities changed to prefer legacy (3G/2G) over 4G — pushing phones onto weaker networks.',
  'NullCipher': 'Traffic moved to unencrypted mode (EEA0/NEA0) on an encrypted network.',
  'NasNullCipher': 'Signaling (NAS) moved to null cipher — unencrypted control plane.',
  'IncompleteSib': 'Malformed/missing broadcast system information — cheap fake cells often emit these.',
  'CellChange': 'Serving cell identity changed without a handover — a new (possibly rogue) cell appeared.',
  'RfAnomaly': 'Unusual RF power pattern — corroborating evidence, not proof alone.',
  'Diagnostic': 'Diagnostic watch-list event (identity request type or suspicious reject cause).'
}};
async function alertsTick() {{
  if (document.getElementById('pane-alerts').style.display === 'none') return;
  try {{
    const r = await fetch('/api/alerts');
    if (!r.ok) return;
    const list = await r.json();
    const el = document.getElementById('alertlist');
    document.getElementById('alertinfo').textContent =
      list.length === 0 ? 'no alerts — monitoring is quiet' : list.length + ' alerts';
    if (list.length === 0) {{
      el.innerHTML = '<div class="noalerts">No alerts. The detection engine is armed; any cell-site-simulator behavior in the captured control plane will appear here with severity and an explanation.</div>';
      return;
    }}
    el.innerHTML = list.map(a => {{
      const meaning = ALERT_MEANING[a.a] || 'See the glossary below.';
      const sev = a.sv ?? 1;
      return `<div class="alertrec ${{SEV_CLASS[sev] || 'sv-low'}}">
        <div class="ar-head"><span class="ar-t">t=${{a.t}}</span>
          <span class="ar-name">${{a.a}}</span>
          <span class="ar-sev">${{SEV_NAMES[sev] || '?'}}</span></div>
        <div class="ar-meaning">${{meaning}}</div>
        <details class="ar-raw"><summary>raw record</summary><div>${{a.raw}}</div></details>
      </div>`;
    }}).join('');
  }} catch (e) {{}}
}}
setInterval(alertsTick, 2000);

// ---- Capture tab: full-fidelity telemetry record ----
let capRecords = [];   // raw JSON strings, newest last
let capPaused = false;
function capPause() {{
  capPaused = !capPaused;
  document.getElementById('cap-pause').textContent = capPaused ? 'Resume' : 'Pause';
}}
function capClear() {{ capRecords = []; renderCap(); }}
function capDownload() {{
  const blob = new Blob([capRecords.join('\n') + '\n'], {{type:'application/jsonl'}});
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = 'orca-capture-' + Date.now() + '.jsonl';
  a.click();
  URL.revokeObjectURL(a.href);
}}
let capFilter = new Set();   // empty = show all
function capToggleFilter(k) {{
  if (capFilter.has(k)) capFilter.delete(k); else capFilter.add(k);
  renderFilters(); renderCap();
}}
function renderFilters() {{
  const counts = {{}};
  for (const r of capRecords) {{
    try {{ const k = JSON.parse(r).k || '?'; counts[k] = (counts[k]||0)+1; }} catch (e) {{}}
  }}
  const kinds = Object.keys(counts).sort();
  document.getElementById('capfilters').innerHTML = kinds.map(k =>
    `<span class="chip ${{capFilter.size===0 || capFilter.has(k) ? 'on':''}}" onclick="capToggleFilter('${{k}}')">${{k}}<span class="n">${{counts[k]}}</span></span>`
  ).join('');
}}
function renderCap() {{
  const list = document.getElementById('caplist');
  renderFilters();
  const shown = capRecords.slice(-400).reverse().filter(r => {{
    if (capFilter.size === 0) return true;
    try {{ return capFilter.has(JSON.parse(r).k); }} catch (e) {{ return false; }}
  }});
  list.innerHTML = shown.map(r => {{
    let kind = '?', t = '', meta = '';
    try {{
      const o = JSON.parse(r);
      kind = o.k || '?';
      t = o.t != null ? o.t : '';
      const parts = [];
      for (const [key, v] of Object.entries(o)) {{
        if (key === 'k' || key === 'hex' || key === 't') continue;
        parts.push(key + '=' + v);
      }}
      meta = parts.join(' ');
    }} catch (e) {{ meta = r.slice(0, 80); }}
    return `<div class="cap-tr"><span class="rmeta">${{t}}</span><span class="rk ${{kind}}">${{kind}}</span><span class="rmeta">${{meta}}</span></div>`;
  }}).join('');
  document.getElementById('capinfo').textContent =
    capRecords.length + ' records' + (capPaused ? ' (paused)' : '') + (capFilter.size ? ' (filtered)' : '');
}}
async function capTick() {{
  if (document.getElementById('pane-cap').style.display === 'none') return;
  if (capPaused) return;
  try {{
    const r = await fetch('/api/all');
    if (!r.ok) return;
    const j = await r.json();
    if (j.n > capRecords.length) {{
      capRecords = j.lines.slice();
      renderCap();
    }} else if (j.n < capRecords.length) {{
      capRecords = j.lines.slice();  // device reset: adopt new buffer
      renderCap();
    }}
  }} catch (e) {{}}
}}
// ---- Listen: FM-demodulated audio of the live IQ captures ----
let audioCtx = null, listenOn = false, audioBuf = null, srcNode = null;
let lastPhase = 0;
let pendingAudio = [];   // demodulated samples waiting for the next buffer fill
function demodulate(words) {{
  // Phase-discriminator FM demod: y[n] = angle(s[n] * conj(s[n-1])) / pi.
  // Each 512-sample capture at 16 MS/s is 32 µs of RF; the phase difference
  // signal is baseband FM audio (time-compressed by the capture ratio, but
  // audibly representative of on-channel energy).
  const out = [];
  for (let k = 0; k < words.length; k++) {{
    const w = words[k];
    const i10 = w & 0x3FF, q10 = (w >> 10) & 0x3FF;
    const si = ((i10 << 22) >> 22), sq = ((q10 << 22) >> 22);
    const re = si, im = -sq;  // (I, -Q) unpack convention
    const phase = Math.atan2(im, re);
    let d = phase - lastPhase;
    while (d > Math.PI) d -= 2 * Math.PI;
    while (d < -Math.PI) d += 2 * Math.PI;
    lastPhase = phase;
    out.push(Math.max(-1, Math.min(1, d / Math.PI)));
  }}
  return out;
}}
function toggleListen() {{
  listenOn = !listenOn;
  const btn = document.getElementById('listen');
  if (listenOn) {{
    btn.innerHTML = '&#9632; Stop';
    btn.style.background = 'var(--red)';
    if (!audioCtx) audioCtx = new (window.AudioContext || window.webkitAudioContext)();
    audioCtx.resume();
    // Continuous tone loop; the scope poll refills pendingAudio and we
    // schedule a fresh buffer whenever one is exhausted.
    scheduleAudio();
  }} else {{
    btn.innerHTML = '&#9654; Listen';
    btn.style.background = '';
    if (srcNode) {{ try {{ srcNode.stop(); }} catch (e) {{}} srcNode = null; }}
    pendingAudio = [];
  }}
  document.getElementById('listenmsg').textContent = listenOn
    ? 'listening — FM demod of live captures (headphones recommended)'
    : 'FM-demodulated audio of the tuned 4G/5G band';
}}
function scheduleAudio() {{
  if (!listenOn || !audioCtx) return;
  if (pendingAudio.length < 2048) {{
    // Not enough demodulated audio yet; retry shortly (captures arrive ~1.2 s).
    setTimeout(scheduleAudio, 400);
    return;
  }}
  const take = Math.min(pendingAudio.length, 16384);
  const chunk = pendingAudio.splice(0, take);
  const buf = audioCtx.createBuffer(1, chunk.length, audioCtx.sampleRate);
  const d = buf.getChannelData(0);
  for (let i = 0; i < chunk.length; i++) d[i] = chunk[i];
  srcNode = audioCtx.createBufferSource();
  srcNode.buffer = buf;
  srcNode.connect(audioCtx.destination);
  srcNode.onended = () => {{ if (listenOn) scheduleAudio(); }};
  srcNode.start();
}}
function feedAudio(words) {{
  if (!listenOn) return;
  for (const v of demodulate(words)) pendingAudio.push(v);
  if (pendingAudio.length > 65536) pendingAudio.splice(0, pendingAudio.length - 65536);
}}
setInterval(capTick, 1500);

setInterval(refresh, 1000);
setInterval(log, 1500);
refresh(); log();
</script>
</body></html>"##,
        scan = scan,
    )
}

/// JSON string escaping (the subset that matters for our telemetry lines:
/// quotes, backslash, and control chars).
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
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
            "{{\"mhz\":{mhz},\"band\":\"{band}\",\"tech\":\"{tech}\",\"rssi\":{},\"agc\":{},\"q\":{},\"hits\":{},\"n2\":{},\"sync\":{},\"live\":{},\"streak\":{}}},",
            b.rssi, b.agc, b.quality, b.hits, b.n_id2, b.sync, b.live, b.streak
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
        iq: None,
        alert_log: Vec::new(),
    }));
    let (tx, rx): (Sender<String>, Receiver<String>) = channel();

    // Serial reader.
    let writer_slot: WriterSlot = Arc::new(Mutex::new(None));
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
                // pss: {"t":N,"k":"pss","mhz":M,"q":Q,"n2":X,"off":O,"rssi":R,"agc":A,"sync":S,"live":L}
                if line.contains("\"k\":\"pss\"") {
                    let mhz = json_num(&line, "mhz");
                    let q = json_num(&line, "q");
                    let rssi = json_num(&line, "rssi").unwrap_or(0).max(0) as u32;
                    let agc = json_num(&line, "agc").unwrap_or(0).max(0) as u32;
                    let sync = line.contains("\"sync\":true");
                    let live = line.contains("\"live\":true");
                    let n2 = json_num(&line, "n2");
                    if let Some(m) = mhz {
                        let e = s.bands.entry(m as u32).or_default();
                        if let Some(qv) = q {
                            e.quality = qv as u32;
                            if sync {
                                e.hits += 1;
                            }
                        }
                        e.rssi = rssi;
                        e.agc = agc;
                        e.sync = sync;
                        e.live = live;
                        // Sustained-sync tracker: a hit counts only if it
                        // repeats at the same root+offset; resets otherwise.
                        if sync {
                            let sig = (
                                n2.unwrap_or(0) as u32,
                                json_num(&line, "off").unwrap_or(0) as usize,
                            );
                            if e.last_sig == sig {
                                e.streak += 1;
                            } else {
                                e.streak = 1;
                                e.last_sig = sig;
                            }
                        } else {
                            e.streak = 0;
                        }
                        if let Some(n) = n2 {
                            e.n_id2 = n as u32;
                        }
                        if let Some(t) = json_num(&line, "t") {
                            e.last_seen = t as u64;
                        }
                    }
                }
                // iq: {"k":"iq","mhz":M,"t":T,"n":512,"hex":"..."} — scope view.
                if line.contains("\"k\":\"iq\"") {
                    let mhz = json_num(&line, "mhz").unwrap_or(0) as u32;
                    let t = json_num(&line, "t").unwrap_or(0) as u32;
                    if let Some(hstart) = line.find("\"hex\":\"") {
                        let rest = &line[hstart + 7..];
                        if let Some(hend) = rest.find('"') {
                            s.iq = Some((mhz, t, rest[..hend].to_string()));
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
                    // Numeric severity field (machine-stable); fall back
                    // to 1 if absent.
                    let sev = json_num(&line, "sv").unwrap_or(1).clamp(0, 3) as u8;
                    // Keep the record for the Alerts tab (bounded ring).
                    let tick = json_num(&line, "t").unwrap_or(0) as u32;
                    let mut analyzer = String::new();
                    if let Some(a0) = line.find("\"a\":\"") {
                        let rest = &line[a0 + 5..];
                        if let Some(a1) = rest.find('"') {
                            analyzer = rest[..a1].to_string();
                        }
                    }
                    s.alert_log.push((tick, analyzer, sev, line.clone()));
                    if s.alert_log.len() > 200 {
                        s.alert_log.remove(0);
                    }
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
        let path = req.split(' ').nth(1).unwrap_or("/").to_string();

        let (status, body, ctype) = match path.as_str() {
            "/" => ("200 OK", dashboard(&state), "text/html"),
            "/api/state" => ("200 OK", state_json(&state), "application/json"),
            "/api/iq" => {
                // Serve the latest stored capture only (pure GET, no side
                // effects — the device poke lives at /api/iq/refresh).
                let s = state.lock().unwrap();
                match &s.iq {
                    Some((mhz, t, hex)) => (
                        "200 OK",
                        format!("{{\"mhz\":{mhz},\"t\":{t},\"hex\":\"{hex}\"}}"),
                        "application/json",
                    ),
                    None => ("200 OK", "{}".to_string(), "application/json"),
                }
            }
            "/api/iq/refresh" => {
                // Explicit refresh: ask the device for a fresh IQ dump;
                // the reader thread ingests the record and the next
                // /api/iq poll serves it.
                if let Some(w) = writer_slot.lock().unwrap().as_ref() {
                    if let Ok(mut w) = w.lock() {
                        let _ = w.write_all(b"DUMPIQ\n").and_then(|_| w.flush());
                    }
                }
                ("200 OK", "ok".to_string(), "text/plain")
            }
            "/api/pcap" => {
                // Wireshark-openable capture of the session's telemetry
                // records: classic pcap global header + per-record packet
                // headers, DLT_USER0 (147), payload = the raw JSONL line.
                let s = state.lock().unwrap();
                let mut pcap: Vec<u8> = Vec::with_capacity(4096);
                // pcap global header (little-endian): magic, v2.4, tz=0,
                // sigfigs=0, snaplen, network=147 (DLT_USER0).
                pcap.extend_from_slice(&0xa1b2c3d4u32.to_le_bytes());
                pcap.extend_from_slice(&2u16.to_le_bytes());
                pcap.extend_from_slice(&4u16.to_le_bytes());
                pcap.extend_from_slice(&0i32.to_le_bytes());
                pcap.extend_from_slice(&0u32.to_le_bytes());
                pcap.extend_from_slice(&65535u32.to_le_bytes());
                pcap.extend_from_slice(&147u32.to_le_bytes());
                let mut cap = 0u32;
                for l in &s.lines {
                    if l.contains("\"k\":\"dbg\"") || l.len() > 65_000 {
                        continue;
                    }
                    cap = cap.wrapping_add(1);
                    let b = l.as_bytes();
                    // Packet header: ts_sec, ts_usec, incl_len, orig_len.
                    // Use the record's tick where parseable as pseudo-time.
                    let t = json_num(l, "t").unwrap_or(cap as i64) as u64;
                    pcap.extend_from_slice(&(t as u32).to_le_bytes());
                    pcap.extend_from_slice(&0u32.to_le_bytes());
                    pcap.extend_from_slice(&(b.len() as u32).to_le_bytes());
                    pcap.extend_from_slice(&(b.len() as u32).to_le_bytes());
                    pcap.extend_from_slice(b);
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.tcpdump.pcap\r\nContent-Length: {}\r\nConnection: close\r\nContent-Disposition: attachment; filename=\"orca-session.pcap\"\r\n\r\n",
                    pcap.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&pcap);
                continue;
            }
            "/api/alerts" => {
                let s = state.lock().unwrap();
                let items: Vec<String> = s
                    .alert_log
                    .iter()
                    .rev()
                    .take(100)
                    .map(|(t, a, sv, raw)| {
                        format!(
                            "{{\"t\":{t},\"a\":\"{}\",\"sv\":{sv},\"raw\":\"{}\"}}",
                            json_escape(a),
                            json_escape(raw)
                        )
                    })
                    .collect();
                (
                    "200 OK",
                    format!("[{}]", items.join(",")),
                    "application/json",
                )
            }
            "/api/stream" => ("200 OK", log_html(&state), "text/html"),
            "/api/all" => {
                let s = state.lock().unwrap();
                let lines: Vec<String> = s
                    .lines
                    .iter()
                    .filter(|l| !l.contains("\"k\":\"dbg\""))
                    .cloned()
                    .collect();
                let body = format!(
                    "{{\"n\":{},\"lines\":[{}]}}",
                    lines.len(),
                    lines
                        .iter()
                        .map(|l| format!("\"{}\"", json_escape(l)))
                        .collect::<Vec<_>>()
                        .join(",")
                );
                ("200 OK", body, "application/json")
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
                            let resp = format!("HTTP/1.1 400 Bad Request\r\n\r\n{e}");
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
                                pushed =
                                    w.write_all(cmd.as_bytes()).and_then(|_| w.flush()).is_ok();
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

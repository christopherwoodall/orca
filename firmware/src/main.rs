//! Main firmware: single-core RX-only cellular monitor.
//!
//! One polling loop on the PRO core: UART command poll → LO tune →
//! one-shot I/Q capture → PSS search → power estimate → heuristics →
//! telemetry. (The capture + analysis split onto the second core is a
//! planned extension; the dump-engine one-shot path must move to an
//! interrupt/DMA driver first.)
//!
//! Telemetry format (newline-delimited, over USB-CDC/UART):
//!   {t:<tick>,k:"boot",...}    — boot stages
//!   {t:<tick>,k:"tune",mhz}    — LO retune
//!   {t:<tick>,k:"stat",...}    — status incl. "txaudit" (must stay 0)
//!   {t:<tick>,k:"pss",...}     — per-band sync search + rssi/live flags
//!   {t:<tick>,k:"cell",...}    — decoded cell metadata
//!   {t:<tick>,k:"alert",...}   — heuristic alerts (numeric severity "sv")
//!   {k:"iq",...}               — DUMPIQ hex capture for the scope view
//!   {k:"cfg",...}              — SCAN command acks
//!   {k:"dbg",...}              — diagnostics (filtered from the panel)
//!
//! STRICTLY RX-ONLY: the TX control register is never written; the tune
//! module refuses frequencies outside the audited LO envelopes.

#![no_std]
#![no_main]

mod rx;
mod tune;
mod phy_init;
mod uart_cmd;

// Build-time-generated PSS templates (no runtime f64).
include!(concat!(env!("OUT_DIR"), "/pss_templates.rs"));

use esp_hal::main as entry;

/// Latest capture window for the host scope view. Written by the scan
/// loop (single producer), read by the UART command handler on request
/// (DUMPIQ) — same core, so plain atomics for metadata suffice.
static IQ_SNAPSHOT: [core::sync::atomic::AtomicU32; 512] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 512];
static IQ_SNAPSHOT_MHZ: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);
static IQ_SNAPSHOT_TICK: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

/// Integer PSS search over the const templates (no f64, no alloc).
/// `window` is the DECIMATED stream (2 MS/s after /8 from the 16 MS/s
/// dump rate); templates are 128-sample LTE PSS symbols at that rate.
fn pss_search(window: &[dsp_phy::iq::Sample]) -> (usize, usize, i64, i64) {
    const SCALE: i64 = 1 << 16;
    let l = window.len().min(PSS_TEMPLATES[0].len());
    let mut best = (0usize, 0usize, 0i64);
    let mut total = 0i64;
    let mut n = 0i64;
    for (ri, tmpl) in PSS_TEMPLATES.iter().enumerate() {
        for off in 0..=(window.len().saturating_sub(l)) {
            let mut acc_i = 0i64;
            let mut acc_q = 0i64;
            for k in 0..l {
                let s = window[off + k];
                let (ti, tq) = tmpl[k];
                acc_i += s.i as i64 * ti as i64 + s.q as i64 * tq as i64;
                acc_q += s.q as i64 * ti as i64 - s.i as i64 * tq as i64;
            }
            let p = (acc_i / SCALE) * (acc_i / SCALE) + (acc_q / SCALE) * (acc_q / SCALE);
            total += p;
            n += 1;
            if p > best.2 {
                best = (ri, off, p);
            }
        }
    }
    (best.0, best.1, best.2, total / n.max(1))
}

/// Panic handler: print and halt (zero-panic discipline — hot paths are
/// panic-free by construction; this is the last resort).
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    esp_println::println!("{{\"k\":\"panic\",\"msg\":\"{}\"}}", info);
    loop {}
}

#[entry]
fn main() -> ! {
    esp_println::println!("{{\"k\":\"boot\",\"stage\":\"entry\"}}");
    // HAL init: default clocks (static buffers only, no heap).
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let _ = peripherals;
    esp_println::println!("{{\"k\":\"boot\",\"stage\":\"hal-init-done\"}}");

    // Bring the radio up in RX-only mode.
    let engine = rx::RxEngine::take();

    // PHY init: raw power-on (in RxEngine::take) then direct libphy init
    // with PHY_RF_CAL_NONE (efuse defaults — avoids the hang-prone full RF
    // calibration), then the ROM pbus config: work mode, TX off, RX on, RX clk.
    let monitoring = engine.is_some();
    if monitoring {
        esp_println::println!("{{\"k\":\"dbg\",\"s\":\"phy-init\"}}");
        // Direct libphy init: no calibration data, CAL_NONE mode.
        // SAFETY: single-threaded init; PHY powered on by radio_init.
        unsafe {
            esp_wifi_sys_esp32s3::include::register_chipv7_phy(
                &crate::phy_init::PHY_INIT_DATA,
                &raw mut crate::phy_init::PHY_CAL_SCRATCH,
                esp_wifi_sys_esp32s3::include::esp_phy_calibration_mode_t_PHY_RF_CAL_NONE,
            );
        }
        esp_println::println!("{{\"k\":\"dbg\",\"s\":\"phy-enabled\"}}");
        // Enable the Wi-Fi RF subsystem (newmodem's step after PHY init;
        // feeds the RX ADC pipeline — without it the dump engine emits a
        // stale repeating pattern instead of live samples).
        unsafe { rx::wifi_rf_enable() };
        rx::rom::work_mode();
        rx::rom::transmitter_off();
        rx::rom::receiver(true);
        rx::rom::receive_clock(true);
        // Stack-below-aperture guard: the engine's DMA bank at
        // 0x3fcc_0000 must stay above every static/stack allocation.
        // (Note: newmodem's MODE both-off hold is NOT applied — it also
        // gates the RX front-end; our RX-only posture rests on the TX
        // register never being written, pbus_xpd_tx_off after every
        // tune, and the audit counter.)
        rx::assert_layout();
        // (Ring mode retained in rx.rs; the scan loop now uses the
        // newmodem-exact one-shot path.)
        esp_println::println!("{{\"k\":\"dbg\",\"s\":\"rom-config-done\"}}");
    }

    // Detection engine + cell database (static, heap-free).
    let mut detector = rayhunter_core::Engine::new();
    let mut cell_db = rayhunter_core::cell_db::CellDb::new();
    esp_println::println!("{{\"k\":\"dbg\",\"s\":\"engine-built\"}}");

    let mut tick: u32 = 0;
    let mut scan_idx: usize = 0;
    loop {
        // Host command channel (panel pushes scan-list changes here).
        uart_cmd::poll();

        // Tune to the current scan frequency (RX-only; refuses OOR).
        // Remember the tuned frequency so the pss record is attributed to
        // the band we ACTUALLY captured on (scan_idx advances past it).
        let mut tuned_mhz: u32 = 0;
        if monitoring {
            let (scan_hz, scan_len) = uart_cmd::scan();
            let target = scan_hz[scan_idx % scan_len];
            match unsafe { crate::tune::tune(target) } {
                crate::tune::TuneResult::Ok { mhz, .. } => {
                    tuned_mhz = mhz;
                    scan_idx = (scan_idx + 1) % scan_len;
                    // Re-run the ROM RX-path config after EVERY tune (the
                    // reference receivers do this in their tune(): the
                    // channel/Frequency programming resets the RX pipeline,
                    // and without it the dump engine freezes on its last
                    // capture — every later snapshot replays stale data).
                    rx::rom::work_mode();
                    rx::rom::transmitter_off();
                    rx::rom::receiver(true);
                    rx::rom::receive_clock(true);
                    // Let the hardware AGC own the gain (newmodem's mode):
                    // esp-sdr documents that the forced-index field is
                    // COPIED INTO DUMP SAMPLES even when the gain did not
                    // latch — a manual index can poison the sample stream.
                    // Power telemetry is DC-corrected either way; per-band
                    // honesty comes from the sync detector, not raw power.
                    rx::release_gain();
                    // Settle time after retune (newmodem uses 3 ms; the RX
                    // pipeline needs it before captures are valid).
                    let settle = esp_hal::time::Instant::now();
                    while settle.elapsed() < esp_hal::time::Duration::from_millis(3) {}
                    esp_println::println!(
                        "{{\"t\":{},\"k\":\"tune\",\"mhz\":{}}}",
                        tick,
                        mhz
                    );
                }
                crate::tune::TuneResult::OutOfRange { requested } => {
                    esp_println::println!(
                        "{{\"t\":{},\"k\":\"tune-err\",\"mhz\":{}}}",
                        tick, requested
                    );
                    scan_idx = (scan_idx + 1) % scan_len;
                }
            }
        }
        esp_println::println!("{{\"k\":\"dbg\",\"s\":\"loop:top\",\"n\":{}}}", tick);
        // Busy-wait 1 s on the stable Instant API.
        let start = esp_hal::time::Instant::now();
        while start.elapsed() < esp_hal::time::Duration::from_millis(1000) {}
        esp_println::println!("{{\"k\":\"dbg\",\"s\":\"loop:waited\",\"n\":{}}}", tick);
        tick += 1;

        let audit = rx::tx_audit();
        if monitoring {
            // Snapshot via the CONTINUOUS ring: the dump engine runs in
            // circular mode across both banks and never needs re-arming
            // (the one-shot trigger path latches DONE after the first
            // capture and freezes; the ring keeps streaming). Read the
            // current write position, then copy the most recent window.
            // Capture 4096 words at 16 MS/s and decimate by 8 → 512
            // samples at 2 MS/s ≈ the LTE sync rate (1.92 MS/s nominal;
            // the PSS correlator tolerates the 4% rate difference, which
            // appears as a residual CFO the search absorbs).
            const SNAP: usize = 4096;
            let mut words = [0u32; SNAP];
            words.fill(0xA5A0_055A);
            // newmodem-exact one-shot capture (proven path): timer-aligned
            // trigger, per-capture SOURCE poke, MEMORY_USE restore.
            let done = rx::record_oneshot(SNAP);
            let ring_live = done;
            if done {
                for k in 0..SNAP {
                    words[k] = unsafe { rx::BANK0.add(k).read_volatile() };
                }
            }
            // Stash the latest capture for the panel's /api/iq scope view
            // (single producer: the scan loop; the UART command reader only
            // reads the snapshot under the same core).
            for (k, &w) in words.iter().take(IQ_SNAPSHOT.len()).enumerate() {
                IQ_SNAPSHOT[k].store(w, core::sync::atomic::Ordering::Relaxed);
            }
            IQ_SNAPSHOT_MHZ.store(tuned_mhz, core::sync::atomic::Ordering::Relaxed);
            IQ_SNAPSHOT_TICK.store(tick, core::sync::atomic::Ordering::Relaxed);
            {
                let mut distinct = 1u32;
                for k in 1..words.len() {
                    if words[k] != words[0] {
                        distinct += 1;
                    }
                }
                esp_println::println!(
                    "{{\"t\":{},\"k\":\"dbg\",\"s\":\"cap\",\"d\":{},\"pos\":{},\"w0\":{:#x},\"w1\":{:#x}}}",
                    tick,
                    distinct,
                    rx::ring_pos(),
                    words[0],
                    words[1]
                );
                // Aperture probe: sample the candidate engine-write regions
                // (cached aliases + the 0x40820000 uncached alias esp-sdr's
                // ring uses) to find where live noise actually lands.
                esp_println::println!(
                    "{{\"t\":{},\"k\":\"dbg\",\"s\":\"probe\",\"a\":{:#x},\"b\":{:#x},\"c\":{:#x}}}",
                    tick,
                    unsafe { (0x3fcc_0000 as *const u32).add(100).read_volatile() },
                    unsafe { (0x3fcd_0000 as *const u32).add(100).read_volatile() },
                    unsafe { (0x4082_0000 as *const u32).add(100).read_volatile() },
                );
            }
            // Unpack, then DECIMATE by 8 (16 MS/s dump rate → 2 MS/s
            // sync rate) ahead of the PSS search. The RSSI estimate uses
            // the RAW samples (full-rate power measurement).
            let mut raw = [dsp_phy::iq::Sample::ZERO; SNAP];
            for (k, &w) in words.iter().enumerate() {
                raw[k] = dsp_phy::iq::unpack_word(w);
            }
            // Simple 8-tap boxcar + /8 decimator: fixed-point, no_std.
            let mut decimated = [dsp_phy::iq::Sample::ZERO; SNAP / 8];
            {
                let mut wi = 0usize;
                let mut acc_i = 0i64;
                let mut acc_q = 0i64;
                for (k, s) in raw.iter().enumerate() {
                    acc_i += s.i as i64;
                    acc_q += s.q as i64;
                    if (k + 1) % 8 == 0 && wi < decimated.len() {
                        decimated[wi] = dsp_phy::iq::Sample {
                            i: (acc_i / 8) as i16,
                            q: (acc_q / 8) as i16,
                        };
                        acc_i = 0;
                        acc_q = 0;
                        wi += 1;
                    }
                }
            }
                let (n_id2, off, peak, mean) = pss_search(&decimated);
                let quality = if mean > 0 { peak / mean } else { 0 };
                // DC-corrected mean absolute magnitude: a real RF-power proxy
                // (0..~32767 per component) that varies with signal strength.
                // The dump engine's raw words carry a large DC offset; remove
                // the per-component mean first or every band reads identical.
                // Scaled to 0..1000 for the host UI (per-mille of full-scale
                // — NOT dBm; documented as a relative indicator).
                let n = raw.len() as i64;
                let sum_i: i64 = raw.iter().map(|s| s.i as i64).sum();
                let sum_q: i64 = raw.iter().map(|s| s.q as i64).sum();
                let (dc_i, dc_q) = (sum_i / n, sum_q / n);
                let mag_sum: u64 = raw
                    .iter()
                    .map(|s| {
                        let ai = (s.i as i64 - dc_i).abs();
                        let aq = (s.q as i64 - dc_q).abs();
                        ((ai + aq) / 2) as u64
                    })
                    .sum();
                let rssi = (mag_sum / raw.len() as u64 / 33) as u32;
                // Always report the measurement, not just hits: the host
                // UI shows per-frequency signal state honestly.
                esp_println::println!(
                    "{{\"t\":{},\"k\":\"pss\",\"mhz\":{},\"q\":{},\"n2\":{},\"off\":{},\"rssi\":{},\"agc\":{},\"sync\":{},\"live\":{}}}",
                    tick,
                    tuned_mhz,
                    quality,
                    n_id2,
                    off,
                    rssi,
                    rx::agc_index(),
                    // Noise-calibrated sync threshold: the measured
                    // decimated noise floor is median q≈9, p99≈19; a real
                    // PSS correlation must exceed it by a wide margin.
                    // (Sustained-sync confirmation happens host-side.)
                    quality > 60,
                    ring_live
                );
                if quality > 60 {
                    // Cell found: derive PCI from PSS (SSS pending) and
                    // emit a CellBroadcast event into the heuristics.
                    let cell = rayhunter_core::event::CellIdentity {
                        pci: n_id2 as u16,
                        cell_id: None,
                        plmn: None,
                        tac: None,
                        arfcn: 0, // filled by the tune layer in later tiers
                        band: None,
                        sib_count: 0,
                        lte_priority: None,
                        legacy_priority: None,
                    };
                    let idx = cell_db.observe(cell);
                    let _ = idx;
                    let mut alerts: rayhunter_core::heuristic::AlertVec =
                        [const { None }; 16];
                    let event = rayhunter_core::event::ControlPlaneEvent::CellBroadcast {
                        cell,
                    };
                    detector.feed(&event, &mut alerts);
                    for a in alerts.into_iter().flatten() {
                        // Machine-stable numeric severity (0=info..3=high):
                        // the panel parses this, not the Debug string.
                        let sv = match a.severity {
                            rayhunter_core::event::Severity::Informational => 0,
                            rayhunter_core::event::Severity::Low => 1,
                            rayhunter_core::event::Severity::Medium => 2,
                            rayhunter_core::event::Severity::High => 3,
                        };
                        esp_println::println!(
                            "{{\"t\":{},\"k\":\"alert\",\"a\":\"{:?}\",\"sv\":{},\"s\":\"{:?}\"}}",
                            tick,
                            a.analyzer,
                            sv,
                            a.severity
                        );
                    }
                    esp_println::println!(
                        "{{\"t\":{},\"k\":\"cell\",\"n2\":{},\"off\":{},\"q\":{}}}",
                        tick,
                        n_id2,
                        off,
                        quality
                    );
                }
            esp_println::println!(
                "{{\"t\":{},\"k\":\"stat\",\"mon\":true,\"txaudit\":{}}}",
                tick,
                audit
            );
        } else {
            esp_println::println!("{{\"t\":{},\"k\":\"stat\",\"mon\":false}}", tick);
        }
    }
}

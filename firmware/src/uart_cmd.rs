//! UART command channel: lets the host panel reconfigure the scan list at
//! runtime (line-based commands, same UART0 that carries telemetry).
//!
//! Commands (newline-terminated):
//!   SCAN 2595,2680,2665     — set the scan frequency list (MHz, RX-only
//!                              validated against the LO envelopes)
//!   SCAN?                    — print the current list

use crate::tune;

/// Maximum scan entries.
pub const MAX_SCAN: usize = 16;

/// Runtime scan configuration (defaults to the B41/B7/B2 bench list).
pub struct ScanConfig {
    pub hz: [u32; MAX_SCAN],
    pub len: usize,
}

pub static mut SCAN: ScanConfig = ScanConfig {
    hz: [2595, 2680, 2665, 1950, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    len: 4,
};

/// Get the current scan list (safe snapshot).
pub fn scan() -> ([u32; MAX_SCAN], usize) {
    unsafe { (SCAN.hz, SCAN.len.min(MAX_SCAN)) }
}

/// Parse and apply a SCAN command. Returns Err(reason) on bad input;
/// every frequency is RX-only validated before committing.
pub fn apply_scan(line: &str) -> Result<usize, &'static str> {
    let body = line.strip_prefix("SCAN").unwrap_or(line).trim();
    if body.is_empty() || body == "?" {
        return Err("empty");
    }
    let mut parsed: [u32; MAX_SCAN] = [0; MAX_SCAN];
    let mut n = 0usize;
    for tok in body.split(',') {
        if n >= MAX_SCAN {
            return Err("too many entries");
        }
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let mhz: u32 = parse_dec(t).ok_or("bad number")?;
        // RX-only validation: refuse anything outside the audited LO
        // envelopes (never mistune onto an arbitrary frequency).
        if tune::resolve(mhz).is_none() {
            return Err("frequency outside S3 LO range");
        }
        parsed[n] = mhz;
        n += 1;
    }
    if n == 0 {
        return Err("no entries");
    }
    unsafe {
        SCAN.hz = parsed;
        SCAN.len = n;
    }
    Ok(n)
}

/// Tiny no_std decimal parser.
fn parse_dec(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 10 {
        return None;
    }
    let mut v: u32 = 0;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(v)
}

// ---- UART0 register access (block 0x6000_0000, PAC-verified layout) ----

const UART0: usize = 0x6000_0000;
const REG_FIFO: usize = UART0 + 0x00; // RX/TX byte FIFO
const REG_STATUS: usize = UART0 + 0x1C; // rxfifo_cnt bits 0..=7

#[inline]
fn peek(at: usize) -> u32 {
    unsafe { core::ptr::read_volatile(at as *const u32) }
}

/// Bytes waiting in the UART RX FIFO.
pub fn rx_available() -> usize {
    (peek(REG_STATUS) & 0xFF) as usize
}

/// Read one byte from the RX FIFO (call only when rx_available() > 0).
pub fn rx_byte() -> u8 {
    (peek(REG_FIFO) & 0xFF) as u8
}

/// Line-buffered command processor: feed bytes as they arrive; a complete
/// newline-terminated command is applied and acknowledged on return.
/// Must be called periodically from the main loop.
pub fn poll() {
    let mut line: [u8; 96] = [0; 96];
    let mut n = 0usize;
    while rx_available() > 0 {
        let b = rx_byte();
        if b == b'\r' {
            continue;
        }
        if b == b'\n' {
            if n > 0 {
                let s = core::str::from_utf8(&line[..n]).unwrap_or("");
                handle(s);
            }
            return; // one command per poll; telemetry continues
        }
        if n < line.len() {
            line[n] = b;
            n += 1;
        }
    }
}

fn handle(cmd: &str) {
    if cmd.starts_with("SCAN") {
        match apply_scan(cmd) {
            Ok(n) => esp_println::println!(
                "{{\"k\":\"cfg\",\"scan\":\"ok\",\"entries\":{}}}",
                n
            ),
            Err(e) => esp_println::println!(
                "{{\"k\":\"cfg\",\"scan\":\"err\",\"why\":\"{}\"}}",
                e
            ),
        }
    } else if cmd == "DUMPIQ" {
        // Emit the latest capture window as a compact hex blob the panel
        // can parse into I/Q pairs (scope view). Format:
        //   {"k":"iq","mhz":M,"t":T,"n":512,"hex":"..."}
        // 512 words = 4096 hex chars — one long line, cheap to parse.
        let mut hexbuf = [0u8; 4096];
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for (k, w) in crate::IQ_SNAPSHOT.iter().enumerate() {
            let v = w.load(core::sync::atomic::Ordering::Relaxed);
            let base = k * 8;
            for b in 0..4 {
                let byte = (v >> (b * 8)) as u8;
                hexbuf[base + b * 2] = HEX[(byte >> 4) as usize];
                hexbuf[base + b * 2 + 1] = HEX[(byte & 0xF) as usize];
            }
        }
        let hex = core::str::from_utf8(&hexbuf).unwrap_or("");
        esp_println::println!(
            "{{\"k\":\"iq\",\"mhz\":{},\"t\":{},\"n\":512,\"hex\":\"{}\"}}",
            crate::IQ_SNAPSHOT_MHZ.load(core::sync::atomic::Ordering::Relaxed),
            crate::IQ_SNAPSHOT_TICK.load(core::sync::atomic::Ordering::Relaxed),
            hex
        );
    } else {
        esp_println::println!(
            "{{\"k\":\"cfg\",\"err\":\"unknown command\"}}"
        );
    }
}

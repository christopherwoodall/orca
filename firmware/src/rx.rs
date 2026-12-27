//! RX engine: ESP32-S3 Wi-Fi radio dump-engine register driver.
//!
//! Clean-room from audited facts (register addresses/bit layouts are
//! hardware facts; no GPL code copied). STRICTLY RECEIVE-ONLY: the TX
//! control register (0x6003_3d64) is never written by this driver, and the
//! PHY-library TX functions are never linked.

#![allow(dead_code)]

/// Dump-engine CONTROL register (enable, count, rate, done, trigger;
/// circular mode bit pattern).
pub const CONTROL: *mut u32 = 0x6003_3d5c as *mut u32;
/// Sample-source select: receiver I/Q from both converters.
pub const SOURCE: *mut u32 = 0x6003_3d90 as *mut u32;
/// SRAM bank ownership (low nibble = bank bits handed to the engine).
pub const MEMORY_USE: *mut u32 = 0x600c_101c as *mut u32;
/// Circular-mode ring write index.
pub const WRITE_INDEX: *mut u32 = 0x6003_3d60 as *mut u32;
/// RX gain register (index in bits 24–31, force bits 0b11<<22).
pub const GAIN: *mut u32 = 0x6001_c02c as *mut u32;

// Control bit fields (facts).
pub const CTRL_ENABLE: u32 = 1 << 31;
pub const CTRL_TRIGGER: u32 = 1 << 19;
pub const CTRL_DONE: u32 = 1 << 18;
pub const CTRL_RATE_16M: u32 = 1 << 16; // 16 MS/s path select
pub const CTRL_DIV_40M: u32 = 1 << 15; // 80->40 MS/s divide
pub const CTRL_CIRCULAR: u32 = 0x0002_4000;

/// SOURCE value for receiver I/Q.
pub const SOURCE_RX_IQ: u32 = 0x000c_2040;

/// Capture banks (64 KiB each) and word counts.
pub const BANK0: *mut u32 = 0x3fcc_0000 as *mut u32;
pub const BANK1: *mut u32 = 0x3fcd_0000 as *mut u32;
pub const BANK_WORDS: usize = 16_384;
/// One-shot snapshot ceiling.
pub const MAX_SNAPSHOT: usize = 16_380;

/// Wi-Fi force-off / power management registers (bring-up).
const WIFI_FORCE_OFF: *mut u32 = 0x6000_8090 as *mut u32;
const RADIO_CLOCK: *mut u32 = 0x6002_6014 as *mut u32;
const RADIO_RESET: *mut u32 = 0x6002_6018 as *mut u32;
const ISO_CTRL: *mut u32 = 0x6000_8094 as *mut u32;

/// Sample rates we expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rate {
    Msps80,
    Msps40,
    Msps16,
}

/// Read-modify-write helper (volatile).
fn rmw(reg: *mut u32, mask: u32, value: u32) {
    unsafe {
        let v = reg.read_volatile();
        reg.write_volatile((v & !mask) | value);
    }
}

fn write(reg: *mut u32, value: u32) {
    unsafe { reg.write_volatile(value) };
}

fn read(reg: *mut u32) -> u32 {
    unsafe { reg.read_volatile() }
}

/// RX-only safety record: TX control register address, for the audit trail.
pub const TX_CONTROL_ADDR: u32 = 0x6003_3d64;
/// TX-audit counter: increments if TX_CONTROL is ever observed non-idle.
static TX_AUDIT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Check the TX control register stays idle (audit; never written by us).
pub fn tx_audit() -> u32 {
    let v = read(0x6003_3d64 as *mut u32);
    if v & CTRL_ENABLE != 0 {
        TX_AUDIT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    TX_AUDIT.load(core::sync::atomic::Ordering::Relaxed)
}

/// Bring the radio up in RX-only mode (the audited power-on sequence):
/// clear force-off → clocks → RESET PULSE (set then clear!) → de-isolate.
/// TX stays off. Must run BEFORE esp_phy::enable_phy().
pub fn radio_init() {
    esp_println::println!("{{\"k\":\"dbg\",\"s\":\"radio_init:start\"}}");
    // Clear Wi-Fi force-off (bit 17).
    rmw(WIFI_FORCE_OFF, 1 << 17, 0);
    // Settle.
    busy_micros(10);
    // Radio clocks on (OR in; bit 6 for the dump-engine domain).
    write(RADIO_CLOCK, read(RADIO_CLOCK) | 0x0078_078f | (1 << 6));
    // Reset pulse: ASSERT the radio resets, then RELEASE them.
    let resets = 0b10_1010_0001_1111u32;
    write(RADIO_RESET, read(RADIO_RESET) | resets);
    write(RADIO_RESET, read(RADIO_RESET) & !resets);
    // De-isolate.
    rmw(ISO_CTRL, 1 << 28, 0);
    esp_println::println!("{{\"k\":\"dbg\",\"s\":\"radio_init:done\"}}");
}

/// ROM pbus/rxclk functions (fixed addresses in the ESP32-S3 mask ROM).
pub mod rom {
    type Plain = unsafe extern "C" fn();
    type Switch = unsafe extern "C" fn(u32);

    /// rom_pbus_workmode: configure the radio's pbus for RX work.
    pub fn work_mode() {
        unsafe { core::mem::transmute::<usize, Plain>(0x4000_5e2c)() }
    }
    /// rom_pbus_xpd_rx_on: power the receiver path.
    pub fn receiver(on: bool) {
        unsafe { core::mem::transmute::<usize, Switch>(0x4000_5e44)(on as u32) }
    }
    /// rom_pbus_xpd_tx_off: power DOWN the transmitter (RX-only!).
    pub fn transmitter_off() {
        unsafe { core::mem::transmute::<usize, Plain>(0x4000_5e50)() }
    }
    /// rom_set_rxclk_en: enable the receiver clock.
    pub fn receive_clock(on: bool) {
        unsafe { core::mem::transmute::<usize, Switch>(0x4000_5f10)(on as u32) }
    }
}

/// Busy-wait ~`us` microseconds (rough spin loop; conservative).
fn busy_micros(us: u32) {
    // ~4 cycles per iteration at 240 MHz → ~60 iterations/us.
    let iterations = us as u64 * 60;
    let mut i = 0u64;
    while i < iterations {
        core::hint::spin_loop();
        i += 1;
    }
}

/// Arm a one-shot snapshot of `samples` words into `bank` (0 or 1).
/// Caller must not touch the bank until [`snapshot_done`] returns true.
pub fn snapshot_start(bank: usize, samples: usize, rate: Rate) {
    let n = samples.min(MAX_SNAPSHOT) as u32;
    let bank_bit = 1u32 << bank;
    // Stop any running capture.
    write(CONTROL, 0);
    // Hand the bank to the engine.
    rmw(MEMORY_USE, 0xF, bank_bit);
    // Receiver I/Q source.
    write(SOURCE, SOURCE_RX_IQ);
    // Rate selection.
    let rate_bits = match rate {
        Rate::Msps80 => 0,
        Rate::Msps40 => CTRL_DIV_40M,
        Rate::Msps16 => CTRL_RATE_16M,
    };
    let go = CTRL_ENABLE | rate_bits | n;
    // Trigger sequence: go; go|TRIGGER; go.
    write(CONTROL, go);
    write(CONTROL, go | CTRL_TRIGGER);
    write(CONTROL, go);
}

/// Poll the done bit (call in a bounded loop; returns elapsed spins).
pub fn snapshot_done() -> bool {
    read(CONTROL) & CTRL_DONE != 0
}

/// Read `samples` words out of a bank into the caller's buffer.
/// SAFETY: bank must have completed capture; buf must be large enough.
pub fn read_bank(bank: usize, samples: usize, buf: &mut [u32]) {
    let base = if bank == 0 { BANK0 } else { BANK1 };
    let n = samples.min(buf.len());
    for k in 0..n {
        buf[k] = unsafe { base.add(k).read_volatile() };
    }
}

/// Set manual RX gain index (0..=82; uncalibrated, NOT dB).
pub fn set_gain(index: u32) {
    let idx = index.min(82);
    write(GAIN, (idx << 24) | (0b11 << 22));
}

/// Continuous circular capture (Turbo-mode style): engine runs forever on
/// the given bank set. We use two banks.
pub fn ring_start(rate: Rate) {
    let rate_bits = match rate {
        Rate::Msps80 => 0,
        Rate::Msps40 => CTRL_DIV_40M,
        Rate::Msps16 => CTRL_RATE_16M,
    };
    write(CONTROL, 0);
    // Both banks to the engine.
    rmw(MEMORY_USE, 0xF, 0b0011);
    write(SOURCE, SOURCE_RX_IQ);
    write(WRITE_INDEX, 0);
    // Circular + enable + rate.
    write(CONTROL, CTRL_CIRCULAR | CTRL_ENABLE | rate_bits | 32_000);
}

/// Current ring write index (in words, wraps at 2×BANK_WORDS).
pub fn ring_pos() -> usize {
    (read(WRITE_INDEX) / 4) as usize % (2 * BANK_WORDS)
}

/// Stop the engine and return the banks to the CPU.
pub fn stop() {
    write(CONTROL, 0);
    rmw(MEMORY_USE, 0xF, 0);
}

// ---- unsafe Send wrapper for cross-core sharing ----

/// The RX engine is a singleton; the analysis core owns it after init.
pub struct RxEngine {
    _private: (),
}

impl RxEngine {
    /// Initialize the radio and take ownership of the engine.
    pub fn take() -> Option<Self> {
        // Simple singleton via a static flag (no heap).
        static TAKEN: core::sync::atomic::AtomicBool =
            core::sync::atomic::AtomicBool::new(false);
        if TAKEN.swap(true, core::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        // When esp-phy owns the bring-up, it still needs the raw power-on
        // sequence first (esp-phy leaves that to its caller).
        radio_init();
        Some(Self { _private: () })
    }
}

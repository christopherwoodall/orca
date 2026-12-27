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
/// newmodem documents 0x3fcc_0000 as "the second piece of 64 KB, as a bit
/// in MEMORY_USE" — i.e. the engine's region for 0x3fcc_0000 is selected
/// by MEMORY_USE bit 1, not bit 0. BANK1 (0x3fcd_0000) is the third piece
/// (bit 2).
pub const BANK0: *mut u32 = 0x3fcc_0000 as *mut u32;
pub const BANK1: *mut u32 = 0x3fcd_0000 as *mut u32;
pub const BANK_WORDS: usize = 16_384;

/// MEMORY_USE owner bit for a capture bank (region index + 1: 0x3fcc_0000
/// is the second 64 KB piece → bit 1; 0x3fcd_0000 is the third → bit 2).
fn bank_owner_bit(bank: usize) -> u32 {
    match bank {
        0 => 1 << 1,
        _ => 1 << 2,
    }
}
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

/// libphy: enable the Wi-Fi RF subsystem (newmodem calls this right after
/// PHY init, before any tuning — without it the RX ADC pipeline is not fed
/// and the dump engine re-emits a stale FIFO pattern).
/// Enable the Wi-Fi RF subsystem (safe wrapper over the libphy call).
/// SAFETY: call once after PHY init, before tuning/capture.
pub unsafe fn wifi_rf_enable() {
    phy_wifi_enable_set(1);
}

/// Layout guard (newmodem radio.rs:243 pattern): the dump engine's DMA
/// writes to the 0x3fcc_0000 aperture; the app's statics and stack must
/// stay BELOW it. A linker-script drift that violates this would corrupt
/// memory silently — so we check at init and refuse to monitor.
pub fn assert_layout() {
    // Extern the linker symbols (esp-bootloader layout provides them).
    unsafe extern "C" {
        static _stack_end_cpu0: u32;
        static _noinit_end: u32;
    }
    let stack_end = unsafe { &_stack_end_cpu0 } as *const u32 as usize;
    let noinit_end = unsafe { &_noinit_end } as *const u32 as usize;
    let limit = 0x3fcc_0000usize;
    if stack_end > limit || noinit_end > limit {
        esp_println::println!(
            "{{\"k\":\"panic\",\"msg\":\"layout: statics/stack collide with capture aperture\"}}"
        );
        // Refuse to monitor rather than corrupt memory: park in a
        // telemetry-only loop.
        loop {
            let t = esp_hal::time::Instant::now();
            while t.elapsed() < esp_hal::time::Duration::from_millis(10_000) {}
            esp_println::println!(
                "{{\"k\":\"dbg\",\"s\":\"layout-guard-failed\"}}"
            );
        }
    }
}

/// MODE register bits (newmodem's hold_transmitter): 0xf00 keeps BOTH TX
/// paths forced off regardless of the Wi-Fi hardware. This closes the
/// sub-second-TX-event blind spot of the 1 Hz audit sampling: the
/// front-end itself cannot transmit while held.
const TX_MODE_HOLD: *mut u32 = 0x6000_6110 as *mut u32;
const TX_BOTH_OFF: u32 = 0xf00;

/// Hold BOTH front-end paths off at the MODE register (newmodem's
/// pattern). CAUTION: this also gates the RX path — only valid inside an
/// explicit TX window (which this firmware never opens). Retained for
/// completeness; intentionally unused.
#[allow(dead_code)]
pub fn hold_tx_off() {
    let v = read(TX_MODE_HOLD);
    // Clear the mode-disable bits then set both-off (the register uses
    // set/clear semantics per the audited reference).
    write(TX_MODE_HOLD, (v & !0x3000) | TX_BOTH_OFF);
}

unsafe extern "C" {
    fn phy_wifi_enable_set(on: u32);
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
    let bank_bit = bank_owner_bit(bank);
    // Stop any running capture.
    write(CONTROL, 0);
    // The DONE bit can stay latched from a previous capture; make sure the
    // engine is fully stopped and the status is clean before re-arming
    // (otherwise the poll exits instantly on the stale DONE and we read
    // the previous bank).
    let mut guard = 0u32;
    while read(CONTROL) & CTRL_DONE != 0 && guard < 100_000 {
        // Re-pulse the trigger to acknowledge/consume the done state.
        write(CONTROL, CTRL_TRIGGER);
        write(CONTROL, 0);
        guard += 1;
    }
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

/// System-timer read (16 MHz, from the same crystal as the samples —
/// newmodem's clock()). Not for both processors at the same time.
fn clock_now() -> u64 {
    const ASK: *mut u32 = 0x6002_3004 as *mut u32;
    const HIGH: *mut u32 = 0x6002_3040 as *mut u32;
    const LOW: *mut u32 = 0x6002_3044 as *mut u32;
    unsafe {
        write_volatile(ASK, 1 << 30);
        while read_volatile(ASK) & (1 << 29) == 0 {}
        ((read_volatile(HIGH) as u64) << 32) | read_volatile(LOW) as u64
    }
}

use core::ptr::{read_volatile, write_volatile};

/// newmodem-exact one-shot capture into BANK0 (0x3fcc_0000):
/// stop → SOURCE poke → bank handoff → count → timer-aligned trigger →
/// bounded DONE poll → CONTROL=0 → restore MEMORY_USE. The proven path.
pub fn record_oneshot(count: usize) -> bool {
    let n = count.min(MAX_SNAPSHOT) as u32;
    let before = read(MEMORY_USE);
    write(CONTROL, 0);
    write(SOURCE, SOURCE_RX_IQ);
    rmw(MEMORY_USE, 0xF, 2); // BANK_BIT for 0x3fcc_0000
    let go = CTRL_ENABLE | CTRL_RATE_16M | n;
    // Timer-aligned trigger (newmodem's trigger(): the engine does not
    // finish if it has to wait for its trigger).
    write(CONTROL, go);
    write(CONTROL, go | CTRL_TRIGGER);
    write(CONTROL, go);
    // Bounded poll for DONE (~20 ms max).
    let start = esp_hal::time::Instant::now();
    while !snapshot_done() {
        if start.elapsed() > esp_hal::time::Duration::from_millis(20) {
            break;
        }
    }
    let done = snapshot_done();
    write(CONTROL, 0);
    rmw(MEMORY_USE, 0xF, before & 0xF);
    done
}

/// Release the engine after a completed snapshot (newmodem's record()
/// epilogue): stop the engine and hand the bank back to the CPU. Without
/// this the next capture can fail to re-arm and replay stale data.
pub fn snapshot_release() {
    write(CONTROL, 0);
    rmw(MEMORY_USE, 0xF, 0);
}

/// Debug: raw capture-path registers (CONTROL, SOURCE, MEMORY_USE,
/// WRITE_INDEX, GAIN) for diagnosing re-arm failures.
pub fn regs_debug() -> (u32, u32, u32, u32, u32) {
    (
        read(CONTROL),
        read(SOURCE),
        read(MEMORY_USE),
        read(WRITE_INDEX),
        read(GAIN),
    )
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

/// Fixed manual gain index used during scans (0..=82). Pinned so the
/// measured power is comparable across captures and actually reflects
/// received signal strength (the AGC would normalize it away).
/// 40 ≈ mid-range: headroom above strong cells, gain above the noise floor.
pub const MANUAL_GAIN_INDEX: u32 = 40;

/// Set manual RX gain index (0..=82; uncalibrated, NOT dB).
/// Matches the audited vendor pattern: preserve the low 22 bits of the
/// gain register and force the index field (bits 24–31) plus the manual
/// override bits (0b11 << 22).
pub fn set_gain(index: u32) {
    let idx = index.min(82);
    let held = (idx << 24) | (0b11 << 22);
    let preserved = read(GAIN) & 0x003F_FFFF;
    write(GAIN, preserved | held);
}

/// Release manual gain control back to the hardware AGC (newmodem's mode:
/// clear the force bits, keep the register's low bits intact).
pub fn release_gain() {
    let preserved = read(GAIN) & 0x003F_FFFF;
    write(GAIN, preserved);
}

/// Read the AGC's currently-chosen gain index. With no manual gain forced,
/// the hardware AGC re-picks per capture — a HIGHER index means the
/// front-end needed MORE gain, i.e. a WEAKER received signal.
///
/// Candidate fields (per the newmodem audit of the gain register and RF
/// front-end register): GAIN bits 8–14 ("the highest step"), FRONT bits
/// 18–25 (the choice the hardware itself made). We read both; the debug
/// telemetry prints the raw registers so the live field can be confirmed.
pub fn agc_index() -> u32 {
    const FRONT: *mut u32 = 0x6000_6000 as *mut u32;
    let front = read(FRONT);
    let choice = (front >> 18) & 0xFF;
    if choice != 0 {
        choice
    } else {
        (read(GAIN) >> 8) & 0x7F
    }
}

/// Raw gain/front-end registers for calibration debugging.
pub fn gain_debug() -> (u32, u32) {
    const FRONT: *mut u32 = 0x6000_6000 as *mut u32;
    (read(GAIN), read(FRONT))
}

/// Continuous circular capture. Mirrors the audited esp-sdr ring encoding:
/// CONTROL = RUN | CIRCULAR(0x00024000) | rate_bits — NO sample-count field
/// (the 16384-pair ring free-runs); the engine writes the selected SRAM bank,
/// and software rotates banks between reads. Our simplified single-bank
/// version: read the freshest window of the mod-16384-pair ring from the
/// selected bank each cycle (no bank rotation yet — see notes).
pub fn ring_start(rate: Rate) {
    let rate_bits = match rate {
        Rate::Msps80 => 0,
        Rate::Msps40 => CTRL_DIV_40M,
        Rate::Msps16 => CTRL_RATE_16M,
    };
    write(CONTROL, 0);
    // Single bank: the 0x3fcc_0000 aperture (newmodem's BANK_BIT = 1<<1;
    // owner value 2). The 0x3fcd_0000 aperture holds our stack
    // (_stack_start_cpu0 = 0x3fcdb700) and must NOT be handed to the engine.
    rmw(MEMORY_USE, 0xF, 2);
    write(SOURCE, SOURCE_RX_IQ);
    write(WRITE_INDEX, 0);
    // Circular + enable + rate (no count: the ring free-runs).
    // EXPERIMENT: also set bit 15 (esp-sdr's "rx_clock" dump-clock
    // select) — without it the ADC feed may be unclocked.
    write(CONTROL, CTRL_CIRCULAR | CTRL_ENABLE | rate_bits | (1 << 15));
}

/// Current ring write position in IQ pairs (mod 16384).
pub fn ring_pos() -> usize {
    (read(WRITE_INDEX) / 4) as usize % BANK_WORDS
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

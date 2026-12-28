//! Tuning: LO control via the Espressif PHY library (libphy.a, linked via
//! the esp-phy crate). Band plan is hardcoded RX-only and clamped to the
//! measured S3 LO envelope (normal divider 2196–2806 MHz; 5/6 divider
//! 1842–2209 MHz).
//!
//! The tuning symbols (set_chanfreq, set_rf_freq_offset, stop_tx_tone) are
//! NOT exported by the bindgen module (internal libphy functions) — we
//! declare them ourselves; the linker resolves them from libphy.a.

#![allow(dead_code)]

/// Measured S3 LO lock envelopes (facts from audits).
pub const LO_NORMAL_MIN_MHZ: u32 = 2196;
pub const LO_NORMAL_MAX_MHZ: u32 = 2806;
pub const LO_ALT_MIN_MHZ: u32 = 1842;
pub const LO_ALT_MAX_MHZ: u32 = 2209;

// PHY library FFI (linked from libphy.a via the esp-phy crate).
extern "C" {
    fn set_chanfreq(mhz: i32, bandwidth: i32);
    fn set_rf_freq_offset(a: i32, mhz: i32, khz: i32);
    fn stop_tx_tone(a: i32);
    // ROM I2C master register access (same family esp-sdr uses for its LO
    // divider select; block 0x65 host 1 reg 0 bit 4 = 6/5 divider on S3).
    fn rom_chip_i2c_readReg(block: u32, host: u32, reg: u32) -> u32;
    fn rom_chip_i2c_writeReg(block: u32, host: u32, reg: u32, val: u32);
}

/// esp-phy's bindgen exports we need for direct init.
use esp_phy as _;

/// Which LO divider to use for a target frequency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoDivider {
    /// Normal (2196–2806 MHz).
    Normal,
    /// 5/6 alternate divider (1842–2209 MHz requested → 2210–2651 PLL).
    Alt56,
}

/// A band-plan entry: LTE/NR band with its downlink range and name.
pub struct BandPlan {
    pub band: u8,
    pub name: &'static str,
    pub dl_low_mhz: u32,
    pub dl_high_mhz: u32,
}

/// Bands reachable on the bare ESP32-S3 (RX only).
pub const BANDS: [BandPlan; 8] = [
    BandPlan { band: 2, name: "B2 PCS", dl_low_mhz: 1930, dl_high_mhz: 1995 },
    BandPlan { band: 25, name: "B25 PCS", dl_low_mhz: 1930, dl_high_mhz: 1995 },
    BandPlan { band: 4, name: "B4 AWS", dl_low_mhz: 2110, dl_high_mhz: 2155 },
    BandPlan { band: 66, name: "B66 AWS", dl_low_mhz: 2110, dl_high_mhz: 2155 },
    BandPlan { band: 30, name: "B30 WCS", dl_low_mhz: 2350, dl_high_mhz: 2360 },
    BandPlan { band: 40, name: "B40", dl_low_mhz: 2350, dl_high_mhz: 2360 },
    BandPlan { band: 41, name: "B41", dl_low_mhz: 2496, dl_high_mhz: 2690 },
    BandPlan { band: 7, name: "B7", dl_low_mhz: 2620, dl_high_mhz: 2690 },
];

/// Resolve target MHz into (divider, mode) or None if unreachable
/// (refuses rather than mistuning — RX-only discipline).
pub fn resolve(target_mhz: u32) -> Option<LoDivider> {
    if (LO_NORMAL_MIN_MHZ..=LO_NORMAL_MAX_MHZ).contains(&target_mhz) {
        Some(LoDivider::Normal)
    } else if (LO_ALT_MIN_MHZ..=LO_ALT_MAX_MHZ).contains(&target_mhz) {
        Some(LoDivider::Alt56)
    } else {
        None
    }
}

/// LO plan for the requested receive frequency, mirroring esp-sdr's
/// `rx_lo_plan` (clean-room from the documented behavior): 1842..2209 MHz
/// is received by tuning the PLL to 1.2× the target (into the well-calibrated
/// 2210..2651 envelope) and selecting the 6/5 LO divider afterwards.
/// Returns (pll_mhz, offset_khz).
pub fn lo_plan(target_mhz: u32) -> (u32, i32) {
    match resolve(target_mhz) {
        Some(LoDivider::Alt56) => {
            let khz = target_mhz * 1200;
            (khz / 1000, (khz % 1000) as i32)
        }
        _ => (target_mhz, 0),
    }
}

/// Select normal vs 6/5 LO divider (esp-sdr `rx_lo_select`, S3 register
/// block 0x65 / host 1 / reg 0 / bit 4). Returns true if the divider
/// state changed.
fn lo_select(alternate: bool) -> bool {
    // SAFETY: ROM I2C accessor, single-core use after PHY init.
    unsafe {
        const BLOCK: u32 = 0x65;
        const HOST: u32 = 1;
        const REG: u32 = 0;
        const MASK: u32 = 0x10;
        let old = rom_chip_i2c_readReg(BLOCK, HOST, REG);
        let value = (old & !MASK) | if alternate { MASK } else { 0 };
        if value != old {
            rom_chip_i2c_writeReg(BLOCK, HOST, REG, value);
        }
        value != old
    }
}

/// Tuning result for telemetry.
pub enum TuneResult {
    Ok { mhz: u32, divider: LoDivider },
    OutOfRange { requested: u32 },
}

/// Tune the LO. MUST be called after PHY init. Returns the programmed state.
///
/// # Safety
/// PHY library functions are not thread-safe; call from one core only.
pub unsafe fn tune(target_mhz: u32) -> TuneResult {
    let Some(divider) = resolve(target_mhz) else {
        return TuneResult::OutOfRange { requested: target_mhz };
    };
    let (pll_mhz, offset_khz) = lo_plan(target_mhz);
    // 1. Calibrate on a known Wi-Fi channel first (always channel 1).
    set_chanfreq(2412, 0);
    // 2. Program the PLL (MHz + kHz grid; Alt56 targets the 1.2× envelope).
    set_rf_freq_offset(0, pll_mhz as i32, offset_khz);
    // 3. Ensure no TX tone is running (RX-only discipline).
    stop_tx_tone(1);
    // 4. Select the LO divider LAST, after RX setup (esp-sdr ordering:
    //    keep vendor calibration in normal mode, switch divider only after
    //    the rest of the RX path is configured).
    lo_select(divider == LoDivider::Alt56);
    TuneResult::Ok { mhz: target_mhz, divider }
}

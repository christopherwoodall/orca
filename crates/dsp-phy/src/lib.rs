//! dsp-phy: fixed-point no_std DSP for the ESP32-S3 RX pipeline.
//!
//! Pipeline: raw I/Q (8/10-bit from the radio debug path) -> DC removal ->
//! decimation -> CFO estimation/correction -> PSS/SSS sync -> PBCH/MIB/SIB1
//! decode -> cell metadata -> ControlPlaneEvent for rayhunter-core.

#![cfg_attr(not(feature = "std"), no_std)]

pub mod cfo;
pub mod decim;
pub mod decode;
pub mod iq;
mod math;
pub mod sync;

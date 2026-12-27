//! rayhunter-core: CSS/IMSI-catcher detection heuristics ported from EFF
//! Rayhunter, re-fed by a technology-agnostic control-plane event stream.
//!
//! Original Rayhunter consumes Qualcomm QCDM diagnostic logs from a cellular
//! modem. This port replaces that input with [`event::ControlPlaneEvent`],
//! produced either by the live ESP32-S3 SDR pipeline (dsp-phy) or by the
//! sim-harness replay/simulation adapters.

#![cfg_attr(not(feature = "std"), no_std)]

pub mod cell_db;
pub mod event;
pub mod heuristic;

pub use heuristic::Engine;

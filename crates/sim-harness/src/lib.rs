//! sim-harness: host CLI + golden tests. Generates synthetic LTE downlink
//! bursts (PSS/SSS/PBCH with CFO + noise), decodes them through the real
//! dsp-phy pipeline, and feeds ControlPlaneEvents into rayhunter-core.

pub mod gen;
pub mod replay;

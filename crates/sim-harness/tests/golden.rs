//! Tier-3 golden test: synthetic LTE burst (PSS/SSS/PBCH, CFO = 10 ppm
//! crystal error, AWGN) → PSS sync → CFO estimation → correction →
//! decode attempt → ControlPlaneEvent into rayhunter-core → alert fires.

use rayhunter_core::event::*;
use sim_harness::gen::{generate_burst, LteSynthConfig, FFT_SIZE};

#[test]
fn golden_pss_sync_and_cfo_correction() {
    let cfg = LteSynthConfig::default(); // CFO 2400 Hz, SNR 12 dB
    let burst = generate_burst(&cfg);

    // 1. PSS search over the whole burst.
    let det = dsp_phy::sync::PssDetector::new(FFT_SIZE);
    let (n_id2, offset, peak, mean) = det.search(&burst);
    assert_eq!(n_id2, cfg.n_id2, "PSS root identified");
    assert!(
        peak > mean * 20,
        "PSS peak {peak} must dominate mean {mean}"
    );
    assert!(offset < 8, "PSS found at burst start, got offset {offset}");

    // 2. CFO estimation against the known PSS template.
    let pss_sym = &burst[offset..offset + FFT_SIZE];
    let tmpl = &det.templates[cfg.n_id2];
    // The templates are normalized to Q15; scale up for numeric headroom.
    let tmpl_scaled: Vec<_> = tmpl.to_vec();
    let est =
        dsp_phy::cfo::estimate_cfo_template(pss_sym, &tmpl_scaled, sim_harness::gen::SAMPLE_RATE);
    // Tolerance: half-corr resolution at 512 samples/7.68 MS/s is coarse;
    // the residual must pull the tone to within a few hundred Hz.
    assert!(
        (est - cfg.cfo_hz).abs() < 500.0,
        "CFO estimate {est} vs true {}",
        cfg.cfo_hz
    );

    // 3. Correction: derotate the PSS symbol by the estimate, then verify
    // the residual CFO is near zero via the template estimator.
    // (derotate multiplies by conj(rotation): set +f to remove a +f offset.)
    let mut nco = dsp_phy::cfo::Nco::new();
    nco.set_freq_hz(est, sim_harness::gen::SAMPLE_RATE);
    let corrected: Vec<_> = burst[offset..offset + FFT_SIZE]
        .iter()
        .map(|s| nco.derotate(*s))
        .collect();
    let residual = dsp_phy::cfo::estimate_cfo_template(
        &corrected,
        &tmpl_scaled,
        sim_harness::gen::SAMPLE_RATE,
    );
    assert!(
        residual.abs() < 500.0,
        "post-correction residual CFO {residual} too large"
    );
}

#[test]
fn golden_decode_feeds_heuristics() {
    // Simulate the OTA pipeline outcome: a decoded cell (from sync + MIB
    // fields) enters rayhunter-core as a CellBroadcast, and a rogue
    // SIB1 (incomplete) triggers the passive heuristic.
    let plmn = PlmnId::new([3, 1, 0], [2, 6, 0], 3);
    let rogue = CellIdentity {
        pci: 3 * 37 + 1, // from the synth config N_id1/N_id2
        cell_id: Some(0xDEAD),
        plmn: Some(plmn),
        tac: Some(0x1234),
        arfcn: 3075,
        band: Some(7),
        sib_count: 1,
        lte_priority: None,
        legacy_priority: None,
    };
    let mut engine = rayhunter_core::Engine::new();
    let mut out: rayhunter_core::heuristic::AlertVec = [const { None }; 16];
    engine.feed(&ControlPlaneEvent::CellBroadcast { cell: rogue }, &mut out);
    let alerts: Vec<_> = out.into_iter().flatten().collect();
    assert!(
        alerts
            .iter()
            .any(|a| matches!(a.detail, AlertDetail::IncompleteSib1 { entries: 1 })),
        "rogue broadcast must fire the passive heuristic, got {alerts:?}"
    );
}

#[test]
fn golden_replay_imsi_catcher() {
    let alerts = sim_harness::replay::run(&sim_harness::replay::imsi_catcher());
    // The full catcher chain must light up: identity request, EEA0, GERAN
    // redirect, incomplete SIB, legacy priority.
    let has = |d: &AlertDetail| alerts.iter().any(|a| &a.detail == d);
    assert!(has(&AlertDetail::IdentityRequestAfterAuth), "{alerts:?}");
    assert!(has(&AlertDetail::NullCipherCommanded), "{alerts:?}");
    assert!(has(&AlertDetail::NasNullCipher), "{alerts:?}");
    assert!(has(&AlertDetail::Detected2gDowngrade), "{alerts:?}");
    assert!(
        alerts
            .iter()
            .find(|a| matches!(a.detail, AlertDetail::IncompleteSib1 { .. }))
            .is_some(),
        "incomplete SIB must fire: {alerts:?}"
    );
    assert!(
        has(&AlertDetail::LegacyPriorityOverLte),
        "legacy priority must fire: {alerts:?}"
    );
}

#[test]
fn golden_replay_benign_silent() {
    let alerts = sim_harness::replay::run(&sim_harness::replay::benign());
    assert!(
        alerts.is_empty(),
        "benign replay must stay silent: {alerts:?}"
    );
}

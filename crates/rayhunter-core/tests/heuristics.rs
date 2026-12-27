//! Tier-2 unit tests: benign cellular traffic vs injected CSS attack
//! vectors, across both the passive and active-replay heuristic sets.

use rayhunter_core::event::*;
use rayhunter_core::heuristic::AlertVec;
use rayhunter_core::Engine;

fn feed_all(engine: &mut Engine, events: &[ControlPlaneEvent]) -> Vec<Alert> {
    let mut all = Vec::new();
    for e in events {
        let mut out: AlertVec = [const { None }; 16];
        engine.feed(e, &mut out);
        all.extend(out.into_iter().flatten());
    }
    all
}

fn benign_sib1(pci: u16, tac: u16, arfcn: u32) -> ControlPlaneEvent {
    ControlPlaneEvent::Rrc {
        msg: RrcMsg::Sib1(CellIdentity {
            pci,
            cell_id: Some(0x1234_5678),
            plmn: Some(PlmnId::new([3, 1, 0], [2, 6, 0], 2)),
            tac: Some(tac),
            arfcn,
            band: Some(7),
            sib_count: 6,
            lte_priority: Some(4),
            legacy_priority: None,
        }),
        pci,
        arfcn,
    }
}

// ---------- benign: no alerts ----------

#[test]
#[allow(clippy::vec_init_then_push)]
fn benign_sibs_and_normal_registration() {
    let mut engine = Engine::new();
    let mut events = Vec::new();
    // Normal SIB1 + complete SI set with LTE priority above legacy.
    events.push(benign_sib1(301, 0x1234, 3000));
    events.push(ControlPlaneEvent::Rrc {
        msg: RrcMsg::SysInfo {
            lte_priority: Some(5),
            legacy_priority: Some(2),
        },
        pci: 301,
        arfcn: 3000,
    });
    events.push(benign_sib1(301, 0x1234, 3000));
    // Normal attach: request → auth → complete. No identity request.
    events.push(ControlPlaneEvent::Nas {
        msg: NasMsg::AttachRequest {
            plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
        },
        plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
    });
    events.push(ControlPlaneEvent::Nas {
        msg: NasMsg::SecurityModeCommand {
            cipher: CipherAlgo::Eea1,
        },
        plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
    });
    events.push(ControlPlaneEvent::Nas {
        msg: NasMsg::AuthenticationResponse,
        plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
    });
    events.push(ControlPlaneEvent::Nas {
        msg: NasMsg::AttachComplete,
        plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
    });

    let alerts = feed_all(&mut engine, &events);
    // Only the diagnostic informational on nothing: expect zero here since
    // no identity request, no reject, no EEA0, complete SIB, priorities sane.
    assert!(
        alerts.is_empty(),
        "benign traffic must not alert, got: {alerts:?}"
    );
}

#[test]
fn benign_cell_handover_on_different_carrier() {
    let mut engine = Engine::new();
    let events = vec![
        benign_sib1(100, 10, 3000),
        benign_sib1(200, 11, 3100), // different ARFCN — re-baseline
    ];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts.is_empty(),
        "carrier change is not an alert: {alerts:?}"
    );
}

#[test]
fn benign_stable_power() {
    let mut engine = Engine::new();
    let events: Vec<_> = (0..50)
        .map(|i| ControlPlaneEvent::RfPower {
            sample: RfPower {
                in_band: 1000 + (i % 7),
                spur: 10,
                saturated: false,
            },
            arfcn: 3000,
        })
        .collect();
    let alerts = feed_all(&mut engine, &events);
    assert!(alerts.is_empty(), "stable RF is not an alert: {alerts:?}");
}

// ---------- attack vectors: passive ----------

#[test]
fn attack_sib67_legacy_priority_over_lte() {
    let mut engine = Engine::new();
    let events = vec![
        benign_sib1(301, 0x1234, 3000),
        ControlPlaneEvent::Rrc {
            msg: RrcMsg::SysInfo {
                lte_priority: Some(2),
                legacy_priority: Some(7),
            },
            pci: 301,
            arfcn: 3000,
        },
        benign_sib1(301, 0x1234, 3000), // evaluation boundary
    ];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts
            .iter()
            .any(|a| a.analyzer == AnalyzerId::LteSib6And7Downgrade
                && a.severity == Severity::High
                && a.detail == AlertDetail::LegacyPriorityOverLte),
        "legacy-priority downgrade must fire High, got: {alerts:?}"
    );
}

#[test]
fn attack_incomplete_sib1() {
    let mut engine = Engine::new();
    let mut cell = match benign_sib1(5, 7, 3000) {
        ControlPlaneEvent::Rrc {
            msg: RrcMsg::Sib1(mut c),
            pci,
            arfcn,
        } => {
            c.sib_count = 1; // fake eNB: SIB1 only
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::Sib1(c),
                pci,
                arfcn,
            }
        }
        _ => unreachable!(),
    };
    if let ControlPlaneEvent::Rrc {
        msg: RrcMsg::Sib1(ref mut c),
        ..
    } = &mut cell
    {
        c.plmn = None; // and no PLMN decoded (bare minimum broadcast)
    }
    let alerts = feed_all(&mut engine, &[cell]);
    assert!(
        alerts
            .iter()
            .any(|a| a.analyzer == AnalyzerId::IncompleteSib
                && matches!(a.detail, AlertDetail::IncompleteSib1 { entries: 1 })),
        "incomplete SIB1 must fire, got: {alerts:?}"
    );
}

#[test]
fn attack_pci_flip_on_same_carrier() {
    let mut engine = Engine::new();
    let mut events = vec![benign_sib1(301, 0x1234, 3000)];
    // CSS takes over: same ARFCN, different PCI, repeated enough to clear
    // the debounce counter.
    for _ in 0..6 {
        events.push(benign_sib1(400, 0x4321, 3000));
    }
    let alerts = feed_all(&mut engine, &events);
    let flips: Vec<_> = alerts
        .iter()
        .filter(|a| {
            a.analyzer == AnalyzerId::CellChange
                && matches!(
                    a.detail,
                    AlertDetail::UnexpectedCellChange {
                        old_pci: 301,
                        new_pci: 400
                    }
                )
        })
        .collect();
    assert_eq!(
        flips.len(),
        1,
        "debounce must yield exactly one alert, got {}: {alerts:?}",
        flips.len()
    );
}

#[test]
fn attack_tac_change_same_pci() {
    let mut engine = Engine::new();
    let events = vec![
        benign_sib1(301, 0x1234, 3000),
        benign_sib1(301, 0xBEEF, 3000), // same PCI, new TAC
    ];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts.iter().any(|a| a.analyzer == AnalyzerId::CellChange
            && matches!(
                a.detail,
                AlertDetail::UnexpectedTacChange {
                    old_tac: 0x1234,
                    new_tac: 0xBEEF
                }
            )),
        "silent TAC change must alert from CellChange, got: {alerts:?}"
    );
}

#[test]
fn attack_rf_power_spike() {
    let mut engine = Engine::new();
    let mut events: Vec<ControlPlaneEvent> = (0..20)
        .map(|_| ControlPlaneEvent::RfPower {
            sample: RfPower {
                in_band: 1000,
                spur: 10,
                saturated: false,
            },
            arfcn: 3000,
        })
        .collect();
    // A catcher lights up next to us.
    events.push(ControlPlaneEvent::RfPower {
        sample: RfPower {
            in_band: 9000,
            spur: 100,
            saturated: false,
        },
        arfcn: 3000,
    });
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts.iter().any(|a| a.analyzer == AnalyzerId::RfAnomaly
            && matches!(a.detail, AlertDetail::PowerSpike { arfcn: 3000 })),
        "power spike must alert, got: {alerts:?}"
    );
}

#[test]
fn attack_rf_saturation_persistent() {
    let mut engine = Engine::new();
    let events: Vec<ControlPlaneEvent> = (0..4)
        .map(|_| ControlPlaneEvent::RfPower {
            sample: RfPower {
                in_band: 5000,
                spur: 500,
                saturated: true,
            },
            arfcn: 3000,
        })
        .collect();
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts.iter().any(|a| a.detail == AlertDetail::RfSaturation),
        "persistent saturation must alert, got: {alerts:?}"
    );
}

// ---------- attack vectors: active-UE (replay mode) ----------

#[test]
fn attack_imsi_requested_after_auth() {
    let mut engine = Engine::new();
    let home = PlmnId::new([3, 1, 0], [2, 6, 0], 2);
    let events = vec![
        benign_sib1(301, 0x1234, 3000),
        ControlPlaneEvent::Nas {
            msg: NasMsg::AttachRequest { plmn: home },
            plmn: home,
        },
        ControlPlaneEvent::Nas {
            msg: NasMsg::AuthenticationResponse,
            plmn: home,
        },
        // Catcher: identity request AFTER auth — the classic grab.
        ControlPlaneEvent::Nas {
            msg: NasMsg::IdentityRequest {
                id_type: IdentityType::Imsi,
            },
            plmn: home,
        },
    ];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts
            .iter()
            .any(|a| a.analyzer == AnalyzerId::ImsiRequested
                && a.severity == Severity::High
                && a.detail == AlertDetail::IdentityRequestAfterAuth),
        "post-auth identity request must fire High, got: {alerts:?}"
    );
}

#[test]
fn attack_imsi_requested_without_attach() {
    let mut engine = Engine::new();
    let home = PlmnId::new([3, 1, 0], [2, 6, 0], 2);
    let events = vec![
        benign_sib1(301, 0x1234, 3000),
        ControlPlaneEvent::Nas {
            msg: NasMsg::IdentityRequest {
                id_type: IdentityType::Imsi,
            },
            plmn: home,
        },
    ];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts
            .iter()
            .any(|a| a.detail == AlertDetail::IdentityRequestNoAttach),
        "identity request with no attach must fire High, got: {alerts:?}"
    );
}

#[test]
fn attack_null_cipher_rrc() {
    let mut engine = Engine::new();
    let events = vec![ControlPlaneEvent::Rrc {
        msg: RrcMsg::SecurityModeCommand {
            cipher: CipherAlgo::Eea0,
        },
        pci: 301,
        arfcn: 3000,
    }];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts
            .iter()
            .any(|a| a.analyzer == AnalyzerId::NullCipher && a.severity == Severity::High),
        "EEA0 SMC must fire High, got: {alerts:?}"
    );
}

#[test]
fn attack_null_cipher_nas() {
    let mut engine = Engine::new();
    let home = PlmnId::new([3, 1, 0], [2, 6, 0], 2);
    let events = vec![ControlPlaneEvent::Nas {
        msg: NasMsg::SecurityModeCommand {
            cipher: CipherAlgo::Eea0,
        },
        plmn: home,
    }];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts
            .iter()
            .any(|a| a.analyzer == AnalyzerId::NasNullCipher && a.severity == Severity::High),
        "NAS EEA0 must fire High, got: {alerts:?}"
    );
}

#[test]
fn attack_2g_downgrade_redirect() {
    let mut engine = Engine::new();
    let events = vec![
        ControlPlaneEvent::Nas {
            msg: NasMsg::AttachRequest {
                plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
            },
            plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
        },
        ControlPlaneEvent::Rrc {
            msg: RrcMsg::ConnectionRelease {
                redirected_rat: Some(Rat::Geran),
            },
            pci: 301,
            arfcn: 3000,
        },
    ];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts
            .iter()
            .any(|a| a.analyzer == AnalyzerId::ConnectionRedirect2gDowngrade
                && a.severity == Severity::High
                && a.detail == AlertDetail::Detected2gDowngrade),
        "GERAN redirect must fire High, got: {alerts:?}"
    );
}

// ---------- cell_db ----------

#[test]
fn cell_db_tracks_and_evicts() {
    let mut db = rayhunter_core::cell_db::CellDb::new();
    let c = match benign_sib1(42, 7, 3000) {
        ControlPlaneEvent::Rrc {
            msg: RrcMsg::Sib1(c),
            ..
        } => c,
        _ => unreachable!(),
    };
    db.observe(c);
    db.observe(c);
    assert_eq!(db.len(), 1);
    assert_eq!(db.get(0).unwrap().observations, 2);
    // Fill past capacity: 32 distinct cells + the original (33 > MAX_CELLS).
    // The stalest (first-observed, never re-touched) cell must be evicted.
    let stale_pci = c.pci; // observed at tick 1-2, never again
    for pci in 0..rayhunter_core::cell_db::MAX_CELLS as u16 {
        let mut c2 = c;
        c2.pci = 1000 + pci;
        db.observe(c2);
    }
    assert_eq!(db.len(), rayhunter_core::cell_db::MAX_CELLS);
    // The stale original is gone; the newest arrivals are present with
    // exactly one observation.
    assert!(
        db.iter().all(|r| r.identity.pci != stale_pci),
        "stalest cell (pci {stale_pci}) must be evicted"
    );
    let newest = db.iter().find(|r| r.identity.pci == 1000).unwrap();
    assert_eq!(newest.observations, 1);
}

// ---------- helpers ----------

#[test]
fn plmn_format_and_match() {
    let mut buf = [0u8; 8];
    let p = PlmnId::new([3, 1, 0], [2, 6, 0], 3);
    assert_eq!(p.write_str(&mut buf), "310-260");
    // 3-digit vs 2-digit MNC are different PLMNs (e.g. 310-26 vs 310-260):
    assert!(!p.matches(&PlmnId::new([3, 1, 0], [2, 6, 0], 2)));
    assert!(p.matches(&PlmnId::new([3, 1, 0], [2, 6, 0], 3)));
    assert!(!p.matches(&PlmnId::new([3, 1, 1], [2, 6, 0], 3)));
}

// ---------- diagnostic analyzer: coverage for the Marlin-list ----------
// Every IMSI-exposing NAS message and each suspicious reject cause must
// fire an informational alert; benign causes must stay silent.

#[test]
fn diagnostic_fires_on_identity_request_types() {
    let mut engine = Engine::new();
    for (id_type, name) in [
        (IdentityType::Imsi, "IMSI"),
        (IdentityType::Imei, "IMEI"),
        (IdentityType::Imeisv, "IMEISV"),
        (IdentityType::Tmsi, "TMSI"),
    ] {
        let mut out: AlertVec = [const { None }; 16];
        engine.reset();
        engine.feed(
            &ControlPlaneEvent::Nas {
                msg: NasMsg::IdentityRequest { id_type },
                plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
            },
            &mut out,
        );
        let fired = out.into_iter().flatten().any(|a| {
            a.analyzer == AnalyzerId::Diagnostic
                && matches!(a.detail, AlertDetail::NasExposed { id_type: t } if t == id_type)
        });
        assert!(fired, "diagnostic must fire for {name} identity request");
    }
}

#[test]
fn diagnostic_fires_on_suspicious_reject_causes() {
    // The Marlin-paper cause list mirrored from Rayhunter's diagnostic.rs.
    for cause in [2u8, 3, 7, 8, 9, 11, 12, 15] {
        let mut engine = Engine::new();
        let mut out: AlertVec = [const { None }; 16];
        engine.feed(
            &ControlPlaneEvent::Nas {
                msg: NasMsg::Reject { cause },
                plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
            },
            &mut out,
        );
        let fired = out.into_iter().flatten().any(|a| {
            a.analyzer == AnalyzerId::Diagnostic
                && matches!(a.detail, AlertDetail::NasRejectCause { cause: c } if c == cause)
        });
        assert!(fired, "cause {cause} must fire diagnostic");
    }
}

#[test]
fn diagnostic_silent_on_benign_reject_cause() {
    // Cause 16 (regular detach) and unknown codes: no alert.
    for cause in [16u8, 40, 100] {
        let mut engine = Engine::new();
        let mut out: AlertVec = [const { None }; 16];
        engine.feed(
            &ControlPlaneEvent::Nas {
                msg: NasMsg::Reject { cause },
                plmn: PlmnId::new([3, 1, 0], [2, 6, 0], 2),
            },
            &mut out,
        );
        assert!(
            out.into_iter().flatten().count() == 0,
            "benign cause {cause} must not alert"
        );
    }
}

#[test]
fn attack_2g_redirect_branches() {
    // UTRAN redirect: informational, not the GERAN High.
    let mut engine = Engine::new();
    let events = vec![ControlPlaneEvent::Rrc {
        msg: RrcMsg::ConnectionRelease {
            redirected_rat: Some(Rat::Utran),
        },
        pci: 301,
        arfcn: 3000,
    }];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts.iter().any(|a| matches!(
            a.detail,
            AlertDetail::RedirectedToOtherRat { rat: Rat::Utran }
        ) && a.severity == Severity::Informational),
        "UTRAN redirect must be informational: {alerts:?}"
    );
    // No redirect info at all: silent.
    let mut engine = Engine::new();
    let events = vec![ControlPlaneEvent::Rrc {
        msg: RrcMsg::ConnectionRelease {
            redirected_rat: None,
        },
        pci: 301,
        arfcn: 3000,
    }];
    let alerts = feed_all(&mut engine, &events);
    assert!(
        alerts
            .iter()
            .all(|a| !matches!(a.detail, AlertDetail::Detected2gDowngrade)),
        "plain release must not fire GERAN alert: {alerts:?}"
    );
}

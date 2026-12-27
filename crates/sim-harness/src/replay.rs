//! Replay adapter: feeds recorded/synthetic ControlPlaneEvent sequences into
//! rayhunter-core (deterministic testing of the active-UE heuristics that
//! cannot be exercised OTA).

use rayhunter_core::event::ControlPlaneEvent;

/// A scripted scenario: named event sequences.
pub struct Scenario {
    pub name: &'static str,
    pub events: Vec<ControlPlaneEvent>,
}

/// Build the "benign network day" scenario.
pub fn benign() -> Scenario {
    use rayhunter_core::event::*;
    let plmn = PlmnId::new([3, 1, 0], [2, 6, 0], 3);
    let cell = CellIdentity {
        pci: 301,
        cell_id: Some(0x00AB_1234),
        plmn: Some(plmn),
        tac: Some(0x1234),
        arfcn: 3075, // B7 DL center approx
        band: Some(7),
        sib_count: 6,
        lte_priority: Some(5),
        legacy_priority: None,
    };
    Scenario {
        name: "benign",
        events: vec![
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::Sib1(cell),
                pci: 301,
                arfcn: 3075,
            },
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::SysInfo {
                    lte_priority: Some(5),
                    legacy_priority: Some(1),
                },
                pci: 301,
                arfcn: 3075,
            },
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::Sib1(cell),
                pci: 301,
                arfcn: 3075,
            },
            ControlPlaneEvent::Nas {
                msg: NasMsg::AttachRequest { plmn },
                plmn,
            },
            ControlPlaneEvent::Nas {
                msg: NasMsg::SecurityModeCommand {
                    cipher: CipherAlgo::Eea2,
                },
                plmn,
            },
            ControlPlaneEvent::Nas {
                msg: NasMsg::AuthenticationResponse,
                plmn,
            },
            ControlPlaneEvent::Nas {
                msg: NasMsg::AttachComplete,
                plmn,
            },
        ],
    }
}

/// Build the "IMSI catcher attack" scenario (active-UE, replay only).
pub fn imsi_catcher() -> Scenario {
    use rayhunter_core::event::*;
    let plmn = PlmnId::new([3, 1, 0], [2, 6, 0], 3);
    let mut evil_cell = CellIdentity {
        pci: 66,
        cell_id: Some(0x00DE_AD01),
        plmn: Some(plmn),
        tac: Some(0x1234),
        arfcn: 3075,
        band: Some(7),
        sib_count: 1, // incomplete SIB — fake eNB tell
        lte_priority: Some(1),
        legacy_priority: Some(7),
    };
    evil_cell.legacy_priority = Some(7);
    Scenario {
        name: "imsi_catcher",
        events: vec![
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::Sib1(evil_cell),
                pci: 66,
                arfcn: 3075,
            },
            ControlPlaneEvent::Nas {
                msg: NasMsg::AttachRequest { plmn },
                plmn,
            },
            ControlPlaneEvent::Nas {
                msg: NasMsg::AuthenticationResponse,
                plmn,
            },
            // The grab:
            ControlPlaneEvent::Nas {
                msg: NasMsg::IdentityRequest {
                    id_type: IdentityType::Imsi,
                },
                plmn,
            },
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::SecurityModeCommand {
                    cipher: CipherAlgo::Eea0,
                },
                pci: 66,
                arfcn: 3075,
            },
            ControlPlaneEvent::Nas {
                msg: NasMsg::SecurityModeCommand {
                    cipher: CipherAlgo::Eea0,
                },
                plmn,
            },
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::ConnectionRelease {
                    redirected_rat: Some(Rat::Geran),
                },
                pci: 66,
                arfcn: 3075,
            },
        ],
    }
}

/// Run a scenario through the engine; returns all alerts.
pub fn run(scenario: &Scenario) -> Vec<rayhunter_core::event::Alert> {
    let mut engine = rayhunter_core::Engine::new();
    let mut all = Vec::new();
    for e in &scenario.events {
        let mut out: rayhunter_core::heuristic::AlertVec = [const { None }; 16];
        engine.feed(e, &mut out);
        all.extend(out.into_iter().flatten());
    }
    all
}

//! `diagnostic`: informational alerts on IMSI-exposing NAS messages and
//! suspicious reject causes (the "Marlin" paper list), mirroring Rayhunter's
//! diagnostic_analyzer.

use crate::event::{Alert, AlertDetail, AnalyzerId, ControlPlaneEvent, NasMsg, Severity};
use crate::heuristic::Analyzer;

#[derive(Default)]
pub struct Diagnostic;

impl Analyzer for Diagnostic {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::Diagnostic
    }
    fn key(&self) -> &'static str {
        "diagnostic"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        if let ControlPlaneEvent::Nas { msg, .. } = event {
            match msg {
                NasMsg::IdentityRequest { id_type } => {
                    return [
                        Some(Alert {
                            analyzer: AnalyzerId::Diagnostic,
                            severity: Severity::Informational,
                            detail: AlertDetail::NasExposed { id_type: *id_type },
                        }),
                        None,
                    ];
                }
                NasMsg::Reject { cause } => {
                    // Causes exposing UE state / forcing re-attach:
                    // 3 illegal UE, 7 EPS not allowed, 11 PLMN not allowed,
                    // 12 tracking area not allowed, 15 no suitable cells,
                    // 2 illegal ME, 8/9 variants.
                    let suspicious = matches!(cause, 2 | 3 | 7 | 8 | 9 | 11 | 12 | 15);
                    if suspicious {
                        return [
                            Some(Alert {
                                analyzer: AnalyzerId::Diagnostic,
                                severity: Severity::Informational,
                                detail: AlertDetail::NasRejectCause { cause: *cause },
                            }),
                            None,
                        ];
                    }
                }
                _ => {}
            }
        }
        [None, None]
    }
}

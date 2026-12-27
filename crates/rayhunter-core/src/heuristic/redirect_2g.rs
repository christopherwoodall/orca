//! `connection_redirect_2g_downgrade`: DL RRCConnectionRelease carrying
//! redirectedCarrierInfo pointing at GERAN → forced 2G downgrade (catcher
//! luring the UE to an interceptable 2G network).
//!
//! Based on Lin Huang, HITBSecConf: "Forcing a targeted LTE cellphone into
//! an eavesdropping network".

use crate::event::{Alert, AlertDetail, AnalyzerId, ControlPlaneEvent, RrcMsg, Severity};
use crate::heuristic::Analyzer;

#[derive(Default)]
pub struct ConnectionRedirect2gDowngrade;

impl Analyzer for ConnectionRedirect2gDowngrade {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::ConnectionRedirect2gDowngrade
    }
    fn key(&self) -> &'static str {
        "connection_redirect_2g_downgrade"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        if let ControlPlaneEvent::Rrc {
            msg: RrcMsg::ConnectionRelease { redirected_rat },
            ..
        } = event
        {
            match redirected_rat {
                Some(crate::event::Rat::Geran) => {
                    return [
                        Some(Alert {
                            analyzer: AnalyzerId::ConnectionRedirect2gDowngrade,
                            severity: Severity::High,
                            detail: AlertDetail::Detected2gDowngrade,
                        }),
                        None,
                    ];
                }
                Some(other) => {
                    return [
                        Some(Alert {
                            analyzer: AnalyzerId::ConnectionRedirect2gDowngrade,
                            severity: Severity::Informational,
                            detail: AlertDetail::RedirectedToOtherRat { rat: *other },
                        }),
                        None,
                    ];
                }
                None => {}
            }
        }
        [None, None]
    }
}

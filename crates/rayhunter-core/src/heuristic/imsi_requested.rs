//! `imsi_requested`: the flagship Rayhunter heuristic. State machine over
//! NAS EMM + RRC messages detecting an IMSI-catcher demanding identity.
//!
//! States: Unattached → AttachRequest → (AuthAccept) → IdentityRequest →
//! (Disconnect) — plus the no-attach variant.

use crate::event::{Alert, AlertDetail, AnalyzerId, ControlPlaneEvent, NasMsg, RrcMsg, Severity};
use crate::heuristic::Analyzer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    AttachRequest,
    AuthAccept,
    IdentityRequest,
    Disconnect,
}

#[derive(Default)]
pub struct ImsiRequested {
    state: Option<State>,
    timeout_ctr: u8,
    /// Home PLMN, when known from configuration (SIM EF_HPLMN equivalent).
    home_plmn: Option<crate::event::PlmnId>,
    /// PLMN of the current eNB (from SIB1 broadcasts).
    enb_plmn: Option<crate::event::PlmnId>,
}

impl Analyzer for ImsiRequested {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::ImsiRequested
    }
    fn key(&self) -> &'static str {
        "imsi_requested"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        match event {
            ControlPlaneEvent::Rrc { msg, .. } => match msg {
                // UL CCCH connection request ≈ attach attempt beginning.
                RrcMsg::ConnectionRequest => {
                    if self.state.is_none() {
                        self.state = Some(State::AttachRequest);
                    }
                }
                // SIB1 broadcast: collect eNB PLMN for roaming discrimination.
                RrcMsg::Sib1(cell) => {
                    if let Some(plmn) = cell.plmn {
                        self.enb_plmn = Some(plmn);
                    }
                }
                // DL release ends any connection.
                RrcMsg::ConnectionRelease { .. } => {
                    if self.state == Some(State::IdentityRequest) {
                        let enb_matches_home = match (self.enb_plmn, self.home_plmn) {
                            (Some(e), Some(h)) => e.matches(&h),
                            _ => false,
                        };
                        self.state = Some(State::Disconnect);
                        return [
                            Some(Alert {
                                analyzer: AnalyzerId::ImsiRequested,
                                severity: if enb_matches_home {
                                    Severity::High
                                } else {
                                    Severity::Low
                                },
                                detail: AlertDetail::IdentityRequestThenDisconnect {
                                    enb_matches_home,
                                },
                            }),
                            None,
                        ];
                    }
                    self.state = None;
                }
                _ => {}
            },
            ControlPlaneEvent::Nas { msg, .. } => match msg {
                NasMsg::AttachRequest { plmn } => {
                    self.state = Some(State::AttachRequest);
                    let _ = plmn;
                }
                NasMsg::AuthenticationResponse | NasMsg::AttachComplete => {
                    if self.state == Some(State::AttachRequest) {
                        self.state = Some(State::AuthAccept);
                    } else if self.state == Some(State::IdentityRequest) {
                        // auth after identity request — still suspicious but
                        // the classic pattern is identity-then-nothing.
                        self.state = Some(State::AuthAccept);
                    }
                }
                NasMsg::IdentityRequest { .. } => {
                    let prev = self.state;
                    self.state = Some(State::IdentityRequest);
                    self.timeout_ctr = 0;
                    return match prev {
                        // Identity requested after auth: classic catcher.
                        Some(State::AuthAccept) | Some(State::AttachRequest) => [
                            Some(Alert {
                                analyzer: AnalyzerId::ImsiRequested,
                                severity: Severity::High,
                                detail: AlertDetail::IdentityRequestAfterAuth,
                            }),
                            None,
                        ],
                        // No attach in progress at all.
                        None | Some(State::Disconnect) => [
                            Some(Alert {
                                analyzer: AnalyzerId::ImsiRequested,
                                severity: Severity::High,
                                detail: AlertDetail::IdentityRequestNoAttach,
                            }),
                            None,
                        ],
                        Some(State::IdentityRequest) => [None, None],
                    };
                }
                NasMsg::Reject { cause } => {
                    // Attach reject #8 (EPS not allowed) / #9 (no suitable
                    // cells): "likely valid" catcher prelude.
                    let likely_valid = *cause == 8 || *cause == 9;
                    self.state = Some(State::Disconnect);
                    if likely_valid {
                        return [
                            Some(Alert {
                                analyzer: AnalyzerId::ImsiRequested,
                                severity: Severity::Low,
                                detail: AlertDetail::LikelyValidAttachReject,
                            }),
                            None,
                        ];
                    }
                }
                NasMsg::Detach => {
                    self.state = Some(State::Disconnect);
                }
                NasMsg::SecurityModeCommand { .. } => {}
            },
            _ => {}
        }
        [None, None]
    }

    fn on_skip(&mut self) -> Option<Alert> {
        // 50 skipped packets in IdentityRequest state without auth followup
        // → informational timeout (Rayhunter semantics).
        if self.state == Some(State::IdentityRequest) {
            self.timeout_ctr += 1;
            if self.timeout_ctr >= 50 {
                self.timeout_ctr = 0;
                return Some(Alert {
                    analyzer: AnalyzerId::ImsiRequested,
                    severity: Severity::Informational,
                    detail: AlertDetail::IdentityRequestTimeout,
                });
            }
        }
        None
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

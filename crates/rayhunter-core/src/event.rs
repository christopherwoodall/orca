//! Control-plane event abstraction: the single input interface for all
//! detection heuristics. Fed by the live SDR pipeline or simulation/replay.
//!
//! Modeled on Rayhunter's InformationElement surface but technology-agnostic
//! and no_std/heap-free: Rayhunter consumes QCDM logs from a Qualcomm modem;
//! we consume decoded broadcast / RRC / NAS summaries from our own SDR
//! pipeline (dsp-phy) or from the sim-harness replay adapters.

/// Technology under observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tech {
    Lte,
    Nr,
}

/// PLMN identity: MCC (3 digits) + MNC (2–3 digits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlmnId {
    /// MCC digit triple, each 0–9; 0xFF filler marks "not decoded".
    pub mcc: [u8; 3],
    /// MNC digits, each 0–9; unused positions 0xFF.
    pub mnc: [u8; 3],
    /// 2 or 3 significant MNC digits.
    pub mnc_len: u8,
}

impl PlmnId {
    pub const UNKNOWN: Self = Self {
        mcc: [0xFF; 3],
        mnc: [0xFF; 3],
        mnc_len: 0,
    };

    pub fn new(mcc: [u8; 3], mnc: [u8; 3], mnc_len: u8) -> Self {
        Self { mcc, mnc, mnc_len }
    }

    /// Write "MCC-MNC" (e.g. "310-260") into `out`; returns the written
    /// sub-slice. No allocation, no_std-safe.
    pub fn write_str<'a>(&self, out: &'a mut [u8; 8]) -> &'a str {
        let mut n = 0;
        for d in self.mcc.iter() {
            if *d <= 9 && n < out.len() {
                out[n] = b'0' + *d;
                n += 1;
            }
        }
        if n < out.len() {
            out[n] = b'-';
            n += 1;
        }
        let mnc_len = self.mnc_len.min(3) as usize;
        for &d in self.mnc[..mnc_len].iter() {
            if d <= 9 && n < out.len() {
                out[n] = b'0' + d;
                n += 1;
            }
        }
        core::str::from_utf8(&out[..n]).unwrap_or("")
    }

    /// True if this PLMN is a plausible home PLMN match for `home`
    /// (compares all decoded digits).
    pub fn matches(&self, home: &PlmnId) -> bool {
        if self.mcc != home.mcc || home.mnc_len == 0 {
            return false;
        }
        let l = home.mnc_len.min(3) as usize;
        self.mnc_len == home.mnc_len && self.mnc[..l] == home.mnc[..l]
    }
}

/// A cell's broadcast identity, as decoded from PSS/SSS/PBCH/MIB/SIB1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellIdentity {
    /// Physical Cell Identifier (LTE: 0..=503, NR: 0..=1007).
    pub pci: u16,
    /// Global cell identity from SIB1, if decoded.
    pub cell_id: Option<u32>,
    /// PLMN list from SIB1 (primary entry).
    pub plmn: Option<PlmnId>,
    /// Tracking Area Code from SIB1.
    pub tac: Option<u16>,
    /// Absolute Radio Frequency Channel Number of the carrier.
    pub arfcn: u32,
    /// Band indicator if known.
    pub band: Option<u8>,
    /// Number of entries in the SIB1 scheduling info list.
    pub sib_count: u8,
    /// LTE cellReselectionPriority from SIB3/SIB5 (serving/inter-freq).
    pub lte_priority: Option<u8>,
    /// Legacy (UTRAN SIB6 / GERAN SIB7) cellReselectionPriority, if any.
    pub legacy_priority: Option<u8>,
}

/// Ciphering algorithm code points (LTE EEA / NR NEA).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CipherAlgo {
    Eea0,
    Eea1,
    Eea2,
    Eea3,
    Unknown(u8),
}

/// Identity types an IMSI-catcher may demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityType {
    Imsi,
    Imei,
    Imeisv,
    Tmsi,
}

/// NAS EMM message kinds the heuristics consume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NasMsg {
    AttachRequest {
        plmn: PlmnId,
    },
    IdentityRequest {
        id_type: IdentityType,
    },
    AttachComplete,
    AuthenticationResponse,
    /// Attach/TAU/Service reject with the given cause code.
    Reject {
        cause: u8,
    },
    Detach,
    SecurityModeCommand {
        cipher: CipherAlgo,
    },
}

/// RRC message kinds the heuristics consume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RrcMsg {
    /// BCCH_DL_SCH SIB1.
    Sib1(CellIdentity),
    /// BCCH_DL_SCH SystemInformation carrying reselection priorities.
    SysInfo {
        lte_priority: Option<u8>,
        legacy_priority: Option<u8>,
    },
    /// UL_CCCH RrcConnectionRequest / ReestablishmentRequest.
    ConnectionRequest,
    /// DL_DCCH RRCConnectionRelease with optional redirected carrier info.
    ConnectionRelease { redirected_rat: Option<Rat> },
    /// DL_DCCH SecurityModeCommand with the commanded cipher.
    SecurityModeCommand { cipher: CipherAlgo },
    /// DL_DCCH RRCConnectionReconfiguration with handover security config.
    ReconfigSecurity { cipher: CipherAlgo },
}

/// Radio access technology, for redirect classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rat {
    Geran,
    Utran,
    Lte,
    Nr,
}

/// RF power telemetry (passive anomaly detection input).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RfPower {
    /// Total in-band power, linear scale, uncalibrated.
    pub in_band: u32,
    /// Out-of-band / spur power (adjacent-channel + image rejection proxy).
    pub spur: u32,
    /// True if the front-end reported saturation (AGC pinned / ADC clip).
    pub saturated: bool,
}

/// The single input event for all heuristics.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlPlaneEvent {
    /// Serving/neighbor cell broadcast identity observed (SIB1 decode).
    CellBroadcast { cell: CellIdentity },
    /// RRC message (decoded summary).
    Rrc { msg: RrcMsg, pci: u16, arfcn: u32 },
    /// NAS EMM message (decoded summary).
    Nas { msg: NasMsg, plmn: PlmnId },
    /// RF power sample (from the live pipeline's energy tracker).
    RfPower { sample: RfPower, arfcn: u32 },
}

/// Alert severity, mirroring Rayhunter's EventType.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Informational,
    Low,
    Medium,
    High,
}

/// Which analyzer produced an alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyzerId {
    ImsiRequested,
    ConnectionRedirect2gDowngrade,
    LteSib6And7Downgrade,
    NullCipher,
    NasNullCipher,
    IncompleteSib,
    Diagnostic,
    CellChange,
    RfAnomaly,
}

/// Compact alert details, no heap strings.
#[derive(Debug, Clone, PartialEq)]
pub enum AlertDetail {
    IdentityRequestAfterAuth,
    IdentityRequestNoAttach,
    IdentityRequestThenDisconnect { enb_matches_home: bool },
    IdentityRequestTimeout,
    LikelyValidAttachReject,
    Detected2gDowngrade,
    RedirectedToOtherRat { rat: Rat },
    LegacyPriorityOverLte,
    LegacyNeighborsNoLte,
    NullCipherCommanded,
    NasNullCipher,
    IncompleteSib1 { entries: u8 },
    NasExposed { id_type: IdentityType },
    NasRejectCause { cause: u8 },
    NoNasActivity,
    UnexpectedCellChange { old_pci: u16, new_pci: u16 },
    UnexpectedTacChange { old_tac: u16, new_tac: u16 },
    UnexpectedPlmnChange,
    AbnormalNeighborList { count: u8 },
    PowerSpike { arfcn: u32 },
    RfSaturation,
}

/// A fired heuristic result.
#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub analyzer: AnalyzerId,
    pub severity: Severity,
    pub detail: AlertDetail,
}

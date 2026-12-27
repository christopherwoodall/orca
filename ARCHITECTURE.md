# esp32-rayhunter — Architecture

Port of EFF Rayhunter's cell-site-simulator (CSS / IMSI-catcher) detection to a
receive-only ESP32-S3 SDR platform, in Rust.

## 1. Mission summary

Rayhunter detects CSS attacks by analyzing cellular control-plane traffic that a
Qualcomm modem exposes over QCDM diagnostics. An ESP32-S3 has no cellular
baseband; instead, its Wi-Fi radio contains an undocumented receive debug path
("ADC dump engine") that delivers raw 10-bit I/Q at up to 80 MS/s to the CPU.
This project replaces the QCDM input with our own SDR pipeline and re-implements
Rayhunter's detection heuristics against a technology-agnostic
`ControlPlaneEvent` abstraction.

**Strict RX-only policy**: firmware never enables RF transmission on licensed
frequencies. TX paths are disabled at the driver level and wrapped so any
attempt is refused and counted (TXAUDIT pattern, see §7). Active-UE attack
scenarios run in simulation only.

## 2. Hardware platform (verified)

- Board: ESP32-S3 (QFN56, rev v0.2), 16 MB XMC quad flash, 8 MB octal PSRAM
  (AP_3v3), 40 MHz crystal. MAC cc:68:c7:83:8f:30. DevKitC-1 N16R8 class.
- Flash path: USB-UART bridge (`/dev/cu.usbmodem5D330676991`, DTR/RTS
  auto-reset — reliable). Native USB-Serial/JTAG (`usbmodem1234561`) used for
  high-rate telemetry; its download-mode handshake is unreliable while
  firmware streams text (esptool "Invalid head of packet").
- SRAM: 512 KB internal; PSRAM 8 MB @ 80 MHz for ring buffers.
- Dual-core Xtensa LX7 @ 240 MHz.

## 3. RF front-end facts (from static audits; GPL repos = facts only)

### 3.1 Raw I/Q capture engine (ESP32-S3)

The Wi-Fi PHY's factory-test "ADC dump" block, driven by direct register pokes
(no DMA engine API; the engine writes SRAM itself):

| Register | Address | Meaning |
|---|---|---|
| CONTROL | `0x6003_3d5c` | bit31 enable, bits0–14 sample count, bit15 80→40 MS/s divide, bit16 16 MS/s path select, bit18 hw done, bit19 trigger pulse; circular mode `0x0002_4000` |
| SOURCE | `0x6003_3d90` | `0x000c_2040` = receiver I/Q both converters |
| MEMORY_USE | `0x600c_101c` | bank ownership bits (low nibble) |
| write index | `0x6003_3d60` | ring write position (circular mode) |
| GAIN | `0x6001_c02c` | gain index bits 24–31 (uncalibrated, not dB; S3 max index 82), force bits `0b11<<22` |

Capture banks: 64 KiB apertures at `0x3fcc_0000`, `0x3fcd_0000` (16,384
words/bank; max snapshot 16,380 samples). Sample format: 32-bit word = 10-bit
signed I (bits 0–9), 10-bit signed Q (bits 10–19), gain index (bits 20–27).
Samples are conventionally (I, −Q) — negate Q on decode.

Sample rates: 80/40/16 MS/s native (S3). Continuous "Turbo mode": circular
engine over 3×64 KiB banks, writer moved every THRESHOLD=12288 pairs,
sentinel `0xA5C33C5A` proof of gaplessness, interrupts disabled, IRAM hot
paths, second core does FIR decimation (16 MS/s → 15.625–250 kS/s, two-stage
Kaiser FIR, gap-free over native USB).

### 3.2 Tuning and reachable cellular bands

The LO is programmed through Espressif's binary PHY library: calibrate on a
known Wi-Fi channel (2412 MHz), then `set_rf_freq_offset(0, mhz, khz)` lands
arbitrary kHz steps. **Measured S3 PLL lock range (normal divider): 2196–2806
MHz. Alternate 5/6 LO divider: requests 1842–2209 MHz map into the PLL
envelope** (selector: CKGEN block 0x65 reg 0 bit 4 over I2C host 1; applied
only after RX setup). Measured working reception: 1850–2650 MHz; nothing at
1500–1800 or 2750–3050 MHz.

Reachable LTE/NR bands (downlink), with caveats:

| Band | DL range | Reachable? | Notes |
|---|---|---|---|
| B2/n2 (PCS) | 1930–1990 | partial | via 5/6 divider, 1850–1990 edge overlaps |
| B7/n7 | 2620–2690 | yes | upper normal-divider range; strongest B7 sites audible |
| B40/n40 | 2350–2360 | yes | normal divider |
| B41/n41 | 2496–2690 | yes | best overall — wide and centered in PLL range |
| B1/n1, B3/n3 | 2110–2170 | edge | divider boundary ~2209; not reliable |
| sub-1 GHz, n77/n78 (3.4–3.7 GHz) | — | no | outside both LO modes |

Analog baseband bandwidth: 13–69 MHz (BBTOP block 0x67, I2C host 1), covers any
LTE/NR carrier we can tune.

### 3.3 Crystal / CFO

Uncalibrated 40 MHz crystal: both sample clock and LO derive from it, so one
measured error corrects both (fractional drift up to ~10 ppm; boards measured
2 ppm apart in the lab). Strategy (from newmodem, MIT): cell search scans
offsets 0, ±8, ±16, ±24 kHz; CFO from PSS half-correlation phase angle; settle
over 12 SSB blocks (middle-half mean); run-time tracker with outlier rejection,
LO retune only past 1 kHz residual to avoid hunting. Cell high in frequency ⇒
shorter slots: scale slot length by offset/centre_hz.

### 3.4 RF impairments to handle

- Gain uncalibrated; Wi-Fi AGC settles on packet preambles and does NOT protect
  the ADC from strong continuous signals — use manual gain for strong cells.
- LO leakage and 1/f noise: rotate z·j^n (+fs/4 shift) so they fall outside band.
- 1 MHz-spaced comb from rectified Wi-Fi beacons at high gain; 8 MHz clock
  harmonics (documented impairments).
- Blocking: limited dynamic range; nearby strong signals clip. RF saturation
  must degrade gracefully (detector reports saturation, not garbage).

## 4. Heuristic matrix (Rayhunter → this port)

Rayhunter's 9 analyzers (clean-room re-implementation from the published
heuristics doc + audit; GPL code not copied):

| # | Rayhunter analyzer | Trigger | Data needed | Partition |
|---|---|---|---|---|
| 1 | `lte_sib6_and_7_downgrade` | legacy (2G/3G) cellReselectionPriority > LTE priority across SIB3/5 vs SIB6/7 | SIB1, SIB3, SIB5, SIB6, SIB7 | **Passive — OTA target** |
| 2 | `incomplete_sib` | SIB1 schedulingInfoList < 2 entries (fake eNBs often broadcast only SIB1/2) | SIB1 | **Passive — OTA target** |
| 3 | SIB1 cell metadata collection | cell_identity/TAC/PLMN changes, neighbor anomalies | SIB1 (+PCI/ARFCN from sync) | **Passive — OTA target** |
| 4 | RF power anomaly (our addition) | sudden RSRP/spur spikes at cell-off frequencies | IQ power telemetry | **Passive — OTA target** |
| 5 | `imsi_requested` FSM | IdentityRequest after AuthAccept / without AttachRequest etc. | NAS EMM + RRC UL/DL CCCH/DCCH | Active-UE — **sim/replay only** |
| 6 | `connection_redirect_2g_downgrade` | RRCConnectionRelease redirectedCarrierInfo == GERAN | DL_DCCH RRC | Active-UE — **sim/replay only** |
| 7 | `null_cipher` | SecurityModeCommand / reconfig cipher == EEA0 | DL_DCCH RRC | Active-UE — **sim/replay only** |
| 8 | `nas_null_cipher` | NAS SecurityModeCommand ciph_algo == EEA0 | NAS EMM | Active-UE — **sim/replay only** |
| 9 | `diagnostic_analyzer` | IMSI-exposing NAS messages, reject causes | NAS EMM | Active-UE — **sim/replay only** |
| 10 | `no_nas_messages` | 5 min with zero NAS messages | NAS presence | N/A for SDR (SIM-absent sanity) |

Minimal event schema per heuristic (feeding `ControlPlaneEvent`):
SIB1 {plmn list, cid, tac, scheduling_info len, pci, arfcn}; SystemInformation
{sib3/5/6/7 priorities}; DL_DCCH {cipher algos, redirectedCarrierInfo RAT};
UL_CCCH {RRC connection request}; NAS-EMM {type, identity id_type, security
algo, reject causes, TAI plmn}; + per-event timestamp and counter.

## 5. Workspace architecture

```
esp32-rayhunter/
├── crates/
│   ├── rayhunter-core/    # no_std (std feature for host). Zero-heap hot paths.
│   │   ├── event/         # ControlPlaneEvent, CellIdentity, RfMeasurement
│   │   ├── heuristic/     # 10 analyzers above, state machines, Alert out
│   │   └── cell_db/       # bounded observed-cell database, neighbor lists
│   ├── dsp-phy/           # no_std, fixed-point (i16/i32 Q15/Q31)
│   │   ├── iq/            # SPSC ring buffer, 10-bit unpack, (I,−Q) fix
│   │   ├── cfo/           # PSS-based CFO est + NCO correction + tracker
│   │   ├── decim/         # multi-stage FIR decimation (16 MS/s → kS/s)
│   │   ├── sync/          # LTE PSS/SSS (B7/B41) + NR PSS/SSS cell search
│   │   └── decode/        # PBCH/MIB, SIB1 → CellIdentity events
│   └── sim-harness/       # std host CLI
│       ├── gen/            # synthetic LTE/NR SSB waveforms + noise + CFO
│       ├── replay/        # PCAP/QCDM replay → ControlPlaneEvent
│       └── golden tests    # end-to-end: IQ → decode → heuristic fires
├── firmware/              # esp32s3 target (esp-rs, separate build)
│   ├── rx engine          # register pokes per §3.1, bank rotation, GDMA→PSRAM
│   ├── core pinning       # PRO: capture+DSP; APP: heuristics, telemetry
│   └── telemetry          # JSONL + PCAP streaming over USB Serial/JTAG
└── panel/                 # host web server (std): band/frequency config push,
                           # live alert/telemetry WebSocket UI
```

Dataflow:

```
[RF] → dump engine (banks) → GDMA → PSRAM ring → decim → CFO → sync (PSS/SSS)
     → PBCH/MIB/SIB1 decode → ControlPlaneEvent → heuristics → Alerts
                                                    ↘ JSONL/PCAP → USB → panel
[Sim] synthetic IQ / PCAP replay → same dsp-phy + rayhunter-core on host
```

## 6. Memory budget (ESP32-S3)

| Item | Budget | Source basis |
|---|---|---|
| Capture banks | 2–3 × 64 KiB SRAM | §3.1 |
| PSRAM ring | ~590 KiB+ available (8 MB PSRAM) | newmodem uses 96×1.5 kS pieces |
| DSP working set | ~24 KB (cell search) + FFT scratch | newmodem search.rs |
| Decode chain | ~130 KB worst case full UE; broadcast-only subset ≈ 60–80 KB | space-observatory: full LTE BCCH RX in 373 KB C incl. 337 KB state; NR UE ~180 KB total |
| Heuristics + cell DB | < 16 KB static | our design, heapless arrays |
| Telemetry | bounded frame queue, drop-oldest | ring_io pattern |

Static, no heap in hot paths; zero panics in interrupt/DMA paths (core
`unsafe` code returns `Result`, watchdog-fed loops, frame queue drops whole
frames under USB backpressure rather than blocking).

## 7. RX-only enforcement

- Driver exposes only RX register pokes; TX control register (`0x6003_3d64`)
  is never touched.
- TX functions from the PHY library are linker-wrapped to refuse + increment a
  counter; a `txaudit` telemetry line reports the counter; host aborts if it
  ever moves (space-observatory TXAUDIT pattern).
- Band-plan table in firmware refuses `tune()` outside 1850–2806 MHz anyway
  (hardware limit), and all licensed-band operation is receive.

## 8. Licensing

- Reference GPL repos (esp-sdr, espsoup, esp32-space-observatory, rayhunter):
  **facts only** — register addresses, tuning ranges, protocol layouts,
  heuristic descriptions. No code copied. Our implementation is clean-room from
  3GPP TS 36/38 specs and the audited facts.
- newmodem (MIT/Apache): code-level architecture reference; no code copied
  either (our license stays MIT), but permitted if needed.
- Rayhunter heuristics: re-implemented from the published descriptions
  (EFF docs + `doc/heuristics.md`), GPL-compatible clean-room.

## 9. Verification ladder mapping

- Tier 1: this document + audits (done).
- Tier 2: `rayhunter-core` unit tests, benign + CSS attack vectors (passive +
  active replay).
- Tier 3: `dsp-phy` + `sim-harness` golden tests with noise + crystal CFO
  drift.
- Tier 4: `firmware/` esp32s3 cross-build, flash/RAM usage documented (§6).
- Tier 5: HIL flash via UART bridge, USB Serial/JTAG telemetry, zero DMA
  overruns / WDT resets, live band scan (B7/B41/B40/B2), alerts on air —
  honestly reported as hardware vs simulated.

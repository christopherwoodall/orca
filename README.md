# ORCA

<p align="center"><img src="docs/preview.png" alt="ORCA — passive cell-site monitor" width="640"/></p>

**ORCA** is a passive cell-site-simulator (CSS / IMSI-catcher) detector built on a
$5 ESP32-S3, in Rust — a from-scratch port of [EFF Rayhunter](https://github.com/EFForg/rayhunter)'s
detection heuristics onto an SDR platform with no cellular modem.

The ESP32-S3's Wi-Fi radio contains an undocumented receive debug path that
delivers raw 10-bit I/Q to the CPU. ORCA uses it to passively monitor LTE/NR
downlink bands, hunt for rogue-tower signatures, and stream live telemetry to a
web dashboard — while **never transmitting**.

> Why "ORCA"? Orcas are the natural predator of stingrays.

## What it does

- **RX-only cellular monitoring** on the LTE bands reachable by the bare
  ESP32-S3 radio: B41/B7 (2.5–2.7 GHz), B40, and B2 via the alternate LO divider.
- **Rayhunter detection heuristics**, partitioned honestly:
  - *Passive (OTA)*: SIB6/7 legacy-priority downgrade, incomplete SIB1,
    PCI/TAC/PLMN changes, RF power anomalies.
  - *Simulation/replay only* (requires an active UE): post-auth IMSI requests,
    null cipher (EEA0), forced 2G downgrade redirects.
- **Live web dashboard** (mobile-responsive, LAN-served): per-band 4G/5G signal bars +
  sync/capture-health indicators, an **RF Scope** tab (I/Q oscilloscope, 256-bin FFT
  spectrum, scrolling waterfall spectrogram of the raw DMA captures, and **Listen** —
  FM-demodulated audio of the tuned band) and a **packet capture** tab (full telemetry
  record with kind filters, downloadable as JSONL)
  meters, alert banner, and runtime band configuration pushed to the device
  over serial.
- **Fixed-point DSP** — no heap, no runtime floating point in hot paths; PSS
  correlation tables generated at build time.

## Status

| Layer | State |
|---|---|
| `rayhunter-core` (heuristics + event model) | 16 tests, `no_std` |
| `dsp-phy` (CFO/PSS/SSS/Viterbi/decimation) | algorithm tests, validated vs synthetic signals with crystal drift |
| `sim-harness` (golden end-to-end) | synthetic LTE → decode → alerts |
| `firmware` (ESP32-S3, esp-hal) | builds clean; live-verified on hardware |
| `panel` (web dashboard) | live on LAN |

**Verified on live hardware**: boot → RF bring-up → LO tuning across four bands
→ per-second capture/PSS-scan/heuristic cycle → JSONL telemetry over serial;
sustained runs with zero watchdog resets and the TX-audit counter pinned at 0
(receive-only enforced at driver and PHY level).

**Honest limits** (we don't overclaim): no live-air cell decode has been
achieved yet — PSS correlation stays below lock threshold at the test location,
so over-the-air detection remains unproven; attack heuristics are validated in
simulation only. Sub-2.2 GHz reception (B2) needs the 5/6 LO-divider select,
not yet wired.

## Quickstart

```sh
cargo test                 # workspace tests

# firmware (espup toolchain: . ~/export-esp.sh)
cd firmware && RUSTUP_TOOLCHAIN=esp cargo build --release
python3 -m esptool --chip esp32s3 elf2image --flash_mode dio --flash_freq 80m \
    --flash_size 2MB -o fw.img target/xtensa-esp32s3-none-elf/release/esp32-rayhunter-fw
python3 -m esptool --chip esp32s3 -p <port> write_flash 0x10000 fw.img

# dashboard (phone-friendly, served on the LAN)
cd panel && cargo run -- <serial-port>    # → http://<lan-ip>:8080
```

## Dashboard tour

| Tab | What you get |
| --- | --- |
| **Monitor** | Per-band signal bars (measured RF power, DC-corrected), `CAPTURE STALLED` badge if the DMA ring ever freezes, scan presets, live event log |
| **RF Scope** | I/Q oscilloscope, LO-centered 256-bin FFT spectrum, 90-row waterfall spectrogram of the raw captures, and a **Listen** button — an FM demodulator (phase discriminator) over the live captures so on-channel 4G/5G energy is literally audible |
| **Capture** | Every telemetry frame since page load in a filterable table (`pss` = per-band sync search, `iq` = raw capture, `tune` = LO retune, `cell`/`alert` = detection engine), with Pause/Clear and JSONL export |

## Layout

```
crates/rayhunter-core   no_std heuristics: ControlPlaneEvent, 9 analyzers, CellDb
crates/dsp-phy          no_std fixed-point DSP: ring, CFO, decimation, PSS/SSS, Viterbi
crates/sim-harness      synthetic LTE generation + attack-replay scenarios + golden tests
firmware/               ESP32-S3 RX-only monitor (esp-hal + libphy, register-level RX engine)
panel/                  web dashboard + serial bridge
tools/                  dev scripts (serial monitor, social previews)
```

Run `make` for the full self-documenting target list (setup / build / flash /
serve / lint / test / ci).

## Safety & licensing

- **Strictly receive-only on licensed frequencies.** The TX control register is
  never written; the PHY TX path is explicitly powered down
  (`rom_pbus_xpd_tx_off`); a TX-audit counter is streamed and must stay 0.

## Credits & citations

Research notes live in [notes/](notes/): citations, the audited
hardware-fact table, and the clean-room policy.

## Credits & prior art

This project stands on the shoulders of several efforts. The reference
repositories below were **read for study only — never built, executed, or
copied from**. We wrote ORCA from 3GPP TS 36.211/36.212/36.331 plus the
hardware facts those audits surfaced; see [notes/clean-room.md](notes/clean-room.md)
for exactly what that means (and its honest limits). Descriptions below are
our understanding of each project and are not endorsed by their authors.

- **[EFF Rayhunter](https://github.com/EFForg/rayhunter)** ([docs](https://efforg.github.io/rayhunter/)) —
  the template for CSS/IMSI-catcher detection: the diagnostic log → control-plane
  event → analyzer architecture, the specific heuristics (null cipher, identity
  request after auth, 2G downgrade redirects, SIB anomalies), and the
  passive-vs-active detection split. ORCA's `rayhunter-core` is a tech-agnostic
  port of that detection philosophy onto an SDR instead of a Qualcomm baseband.
- **[newmodem / nrwave](https://github.com/HeroesLament/newmodem)** (MIT/Apache) —
  proof that a `no_std`, heap-free Rust ESP32-S3 can drive the Wi-Fi radio's
  undocumented dump engine as a raw I/Q receiver, and the bring-up recipe:
  ROM pbus work-mode calls, PHY_RF_CAL_NONE init path, the capture register
  sequence, and the 6/5 LO-divider reach below 2196 MHz. ORCA's `firmware/`
  mirrors that architecture at register level.
- **[esp-sdr / ESPARGOS](https://github.com/ESPARGOS/esp-sdr)** (GPL-3.0,
  hardware facts only) — the qualification data for the dump engine: SRAM
  owner encoding, capture register semantics, 16 MS/s rate bit, and the
  alternate LO plan (1842–2209 MHz via 1.2× PLL + I²C divider select) that
  ORCA reimplemented from that documented behavior in `firmware/src/tune.rs`.
- **[esp32-space-observatory](https://github.com/Keven-Crick/esp32-space-observatory)**
  (GPL-3.0, hardware facts only) — the receive-only SDR discipline and the
  demonstration that ESP32-family radios can decode real 5G NR/LTE downlinks
  (Starlink D2C among others) from raw captures.

## License

MIT No-Claude — see [LICENSE](LICENSE).

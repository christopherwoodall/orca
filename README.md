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
- **Live web dashboard** (mobile-responsive, LAN-served) with per-band signal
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

## Layout

```
crates/rayhunter-core   no_std heuristics: ControlPlaneEvent, 9 analyzers, CellDb
crates/dsp-phy          no_std fixed-point DSP: ring, CFO, decimation, PSS/SSS, Viterbi
crates/sim-harness      synthetic LTE generation + attack-replay scenarios + golden tests
firmware/               ESP32-S3 RX-only monitor (esp-hal + libphy, register-level RX engine)
panel/                  web dashboard + serial bridge
```

## Safety & licensing

- **Strictly receive-only on licensed frequencies.** The TX control register is
  never written; the PHY TX path is explicitly powered down
  (`rom_pbus_xpd_tx_off`); a TX-audit counter is streamed and must stay 0.
- GPL reference repos ([esp-sdr](https://github.com/ESPARGOS/esp-sdr),
  [espsoup](https://github.com/pit711/espsoup-firmware),
  [esp32-space-observatory](https://github.com/Keven-Crick/esp32-space-observatory),
  [rayhunter](https://github.com/EFForg/rayhunter)) were audited for
  **hardware facts only** (register maps, LO envelopes, heuristic
  descriptions). The implementation is clean-room from 3GPP TS 36.211/36.212/36.331.
  [newmodem](https://github.com/HeroesLament/newmodem) (MIT/Apache) provided
  the Rust architecture reference.

## License

MIT — see [LICENSE](LICENSE).

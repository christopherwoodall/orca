# CITES

Sources consulted during ORCA's development. Reference repositories were
**audited statically only** — never built, executed, or copied from. The
implementation is clean-room from 3GPP specifications and hardware facts
learned from these audits. See README "Credits & prior art" for what each
contributed conceptually.

## Reference repositories

- **EFF Rayhunter** — CSS/IMSI-catcher detection on rooted Android phones
  via Qualcomm QCDM diagnostic logs.
  https://github.com/EFForg/rayhunter
  Documentation: https://efforg.github.io/rayhunter/

- **newmodem / nrwave** (HeroesLament) — `no_std` Rust 5G NR UE on the
  ESP32-S3; RX engine bring-up recipe (ROM pbus calls, PHY init, capture
  registers, LO divider reach).
  https://github.com/HeroesLament/newmodem

- **esp-sdr / ESPARGOS** — C-language ESP32-family SDR; dump-engine
  register semantics, SRAM owner encoding, 16 MS/s rate bit, alternate LO
  plan (1842–2209 MHz via 1.2× PLL + I²C divider select).
  https://github.com/ESPARGOS/esp-sdr

- **esp32-space-observatory** (Keven-Crick) — receive-only ESP32 SDR
  decoders (Starlink D2D, LTE, 5G NR, SiriusXM).
  https://github.com/Keven-Crick/esp32-space-observatory

- **espsoup-firmware** (pit711) — ESP32-S3 PHY bring-up experiments.
  https://github.com/pit711/espsoup-firmware

## Specifications

- 3GPP TS 36.211 — Physical channels and modulation (PSS/SSS sequences,
  PBCH). https://www.3gpp.org/dynareport/36211.htm
- 3GPP TS 36.212 — Multiplexing and channel coding (tail-biting
  convolutional coding, Viterbi).
  https://www.3gpp.org/dynareport/36212.htm
- 3GPP TS 36.331 — RRC (SIB semantics used by the heuristics).
  https://www.3gpp.org/dynareport/36331.htm
- 3GPP TS 36.304 / 36.101 — UE procedures and RF bands (band plan data
  for B1/B2/B3/B7/B40/B41 and their NR counterparts).

## Tools and techniques

- Phase-discriminator FM demodulation (`angle(s[n]·conj(s[n−1])`) —
  standard quadrature demodulator; see e.g. the GNU Radio Quadrature
  Demod block documentation.
  https://wiki.gnuradio.org/index.php/Quadrature_Demod
- Hann window / radix-2 FFT (panel spectrum view) — standard DSP;
  Oppenheim & Schafer, *Discrete-Time Signal Processing*.
- `putImageData` device-pixel-resolution behavior — HTML spec / MDN:
  the call bypasses the context transform, so ImageData must be sized in
  device pixels on high-DPI canvases.
  https://developer.mozilla.org/en-US/docs/Web/API/CanvasRenderingContext2D/putImageData

## Hardware facts (from reference audits, not vendor documentation)

The ESP32-S3's Wi-Fi radio contains an undocumented test/dump engine:

| Fact | Value | Source (audited) |
| --- | --- | --- |
| Control register | `0x6003_3d5c` | esp-sdr, newmodem |
| Source register | `0x6003_3d90` (RX I/Q packing `0x000c_2040`) | esp-sdr |
| Memory-owner register | `0x600c_101c` (bank bit select) | esp-sdr, newmodem |
| Write-index register | `0x6003_3d60` (words = value/4) | newmodem |
| Gain register | `0x6001_c02c` (index bits 24–31, force bits 22–23) | newmodem |
| Control bits | ENABLE `1<<31`, TRIGGER `1<<19`, DONE `1<<18`, 16 MS/s `1<<16` | esp-sdr, newmodem |
| Capture SRAM banks | `0x3fcd_0000`, `0x3fcc_0000` (64 KiB each) | newmodem |
| Normal LO envelope | 2196–2806 MHz | esp-sdr |
| Alt LO (6/5 divider) | 1842–2209 MHz, PLL at 1.2× target, divider via I²C block `0x65`/host 1/reg 0/bit 4 | esp-sdr |
| RX-only discipline | `rom_pbus_xpd_tx_off`, TX tone stop, TX control `0x6003_3d64` never written | newmodem, esp-sdr |

## License note

ORCA is MIT-No-Claude licensed (see LICENSE). GPL-licensed reference
repositories were consulted for hardware facts and architecture only,
which are not copyrightable expression; no code, build scripts, or
configuration was copied.

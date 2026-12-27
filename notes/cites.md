# Citations

External sources consulted during ORCA's development. All links verified
at time of writing. See [clean-room.md](clean-room.md) for the audit-only
policy applied to the reference repositories.

## Reference repositories

- **EFF Rayhunter** — CSS/IMSI-catcher detection on rooted Android phones
  via Qualcomm QCDM diagnostic logs. The detection-heuristics template.
  https://github.com/EFForg/rayhunter
  Documentation: https://efforg.github.io/rayhunter/

- **newmodem / nrwave** (HeroesLament) — `no_std` Rust 5G NR UE on the
  ESP32-S3; RX engine bring-up recipe (ROM pbus calls, PHY init, capture
  registers, LO divider reach).
  https://github.com/HeroesLament/newmodem

- **esp-sdr / ESPARGOS** — C-language ESP32-family SDR; dump-engine
  register semantics, SRAM owner encoding, 16 MS/s rate bit, alternate
  LO plan.
  https://github.com/ESPARGOS/esp-sdr

- **esp32-space-observatory** (Keven-Crick) — receive-only ESP32 SDR
  decoders (Starlink D2D, LTE, 5G NR, SiriusXM).
  https://github.com/Keven-Crick/esp32-space-observatory

- **espsoup-firmware** (pit711) — ESP32-S3 PHY bring-up experiments.
  https://github.com/pit711/espsoup-firmware

## 3GPP specifications

- TS 36.211 — Physical channels and modulation (PSS/SSS sequences, PBCH).
  https://www.3gpp.org/dynareport/36211.htm
- TS 36.212 — Multiplexing and channel coding (tail-biting convolutional
  coding, Viterbi decoding). https://www.3gpp.org/dynareport/36212.htm
- TS 36.331 — RRC protocol (SIB semantics used by the heuristics).
  https://www.3gpp.org/dynareport/36331.htm
- TS 36.304 / 36.101 — UE procedures and RF bands (band-plan data for
  B1/B2/B3/B7/B40/B41 and their NR counterparts).

## DSP techniques

- Phase-discriminator FM demodulation (`angle(s[n]·conj(s[n−1])`) —
  standard quadrature demodulator; see the GNU Radio Quadrature Demod
  block. https://wiki.gnuradio.org/index.php/Quadrature_Demod
- Hann window / radix-2 FFT (panel spectrum view) — standard DSP;
  Oppenheim & Schafer, *Discrete-Time Signal Processing*.
- `putImageData` device-pixel behavior — MDN: the call bypasses the
  context transform, so ImageData must be sized in device pixels on
  high-DPI canvases.
  https://developer.mozilla.org/en-US/docs/Web/API/CanvasRenderingContext2D/putImageData

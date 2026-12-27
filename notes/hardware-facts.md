# Hardware facts — ESP32-S3 dump engine

Audited facts about the ESP32-S3's undocumented Wi-Fi test/dump engine.
Learned from static audits of the reference repositories (see
[SOURCES.md](SOURCES.md)); **not** from vendor documentation. Every ORCA
register write traces back to a row here.

## Register map

| Register | Address | Semantics | Audited source |
| --- | --- | --- | --- |
| CONTROL | `0x6003_3d5c` | engine control/status | esp-sdr, newmodem |
| SOURCE | `0x6003_3d90` | input select; RX I/Q packing = `0x000c_2040` | esp-sdr |
| MEMORY_USE | `0x600c_101c` | SRAM bank owner (per-bank bit) | esp-sdr, newmodem |
| WRITE_INDEX | `0x6003_3d60` | write position in words (value / 4) | newmodem |
| GAIN | `0x6001_c02c` | RX gain index bits 24–31, force bits 22–23 | newmodem |
| TX control | `0x6003_3d64` | **NEVER WRITTEN — RX-only guarantee** | newmodem, esp-sdr |

### CONTROL bits

| Bit | Name | Meaning |
| --- | --- | --- |
| `1<<31` | ENABLE | engine run |
| `1<<19` | TRIGGER | arm/ack pulse (go; go\|TRIGGER; go) |
| `1<<18` | DONE | capture complete (read-only; latches — see gotchas) |
| `1<<16` | RATE_16M | 16 MS/s path select (bit 15 = 40 MS/s) |

### Capture SRAM

Two 64 KiB banks at `0x3fcd_0000` and `0x3fcc_0000`; the memory-owner
register's bank bits hand them to the engine. `0x3fcc_0000` is the
*second* 64 KiB piece → owner bit 1 (a clean-roomed gotcha that cost a
debugging session).

## LO tuning

| Mode | Range | Notes |
| --- | --- | --- |
| Normal divider | 2196–2806 MHz | direct PLL |
| 6/5 divider (alt) | 1842–2209 MHz | PLL at 1.2× target (2210–2651 envelope); divider selected AFTER RX setup via I²C block `0x65`, host 1, reg 0, bit 4 |

Tune sequence (audited order): calibrate on Wi-Fi channel 1
(`set_chanfreq(2412)`), program target via `set_rf_freq_offset`, stop TX
tone, then ROM work-mode calls (`pbus_workmode`, `pbus_xpd_tx_off`,
`pbus_xpd_rx_on`, `set_rxclk_en`) — the RX pipeline resets on retune and
needs these re-run every time.

## Gotchas learned the hard way

1. **One-shot DONE latches** after the first capture and never re-arms —
   use the circular ring mode for continuous capture.
2. **The AGC normalizes away signal strength** — post-AGC power reads
   identical on every band. Pin a manual gain (preserve the register's
   low 22 bits when forcing the index) for honest power telemetry.
3. **Raw words carry a large DC offset** — remove the per-component mean
   before any power estimate.
4. **`register_chipv7_phy` full calibration hangs** on bare-metal — use
   the PHY_RF_CAL_NONE path (factory efuse calibration).
5. **The kHz raster and `set_rf_freq_offset` signature** — the LO plan for
   the alt divider needs the 1.2× PLL math in `lo_plan()`.

## RX-only discipline (three layers)

1. The TX control register (`0x6003_3d64`) is never written.
2. TX PHY functions are never linked; `rom_pbus_xpd_tx_off` called after
   every tune.
3. Runtime `txaudit` counter streamed in telemetry — must stay 0.

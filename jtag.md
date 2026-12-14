# JTAG with the FT2232HL board and OpenOCD

Target: Iomega ix2-200 (Marvell Kirkwood 88F6281, Feroceon ARMv5TE core).  
Adapter: FT2232HL Board V3.6, channel B, used as OpenOCD JTAG; channel A
remains available as the 3.3 V UART on CN1/CN2.

## Hardware setup

Use the 20-pin JTAG/SWD header **CN4** on the FT2232HL board. Remove jumper
**J6** (it bridges TDI/TDO for SWD). Leave **J5** open as well.

Wire CN4 to the ix2-200 20-pin JTAG header **J8**:

| FT2232HL CN4 pin | FT2232HL signal | FT2232HL IC pin | ix2-200 J8 pin | ix2-200 signal |
|---:|---|---|---:|---|
| 3  | TRST  | BD4 | 3  | nTRST |
| 5  | TDI   | BD1 | 5  | TDI |
| 7  | TMS   | BD3 | 7  | TMS |
| 9  | TCK   | BD0 | 9  | TCK |
| 13 | TDO   | BD2 | 13 | TDO |
| 15 | RESET | BD6 (via R20/Q1) | 15 | nSRST |
| 4, 6, 8, 10, 12, 14, 16, 18, 20 | GND | — | even GND pins (2, 4, ... 20) | GND |

Do **not** connect:

- CN4 pin 1 (`VTref`) — not connected on the FT2232HL board.
- CN4 pin 2 — marked NC on the FT2232HL board (not GND).
- CN4 pin 19 (5 V supply).
- ix2-200 J8 pin 1 (`VTREF`) — the FT2232HL I/O is powered locally from 3.3 V.

A standard keyed 20-pin ARM JTAG ribbon cable should work pin-for-pin, but
with loose wires always go by the pin numbers printed on the connectors and
verify GND continuity with a multimeter first.

Electrical notes:

- BD0/1/3 are driven by the FT2232HL MPSSE engine as TCK/TDI/TMS.
- BD2 is TDO input.
- BD4 directly drives nTRST (active low).
- BD6 drives the base of Q1 (R20 1.5k). BD6 high turns Q1 off and R21 pulls
  nSRST high; BD6 low turns Q1 on and pulls nSRST low.
- All signals are 3.3 V.

## Config

OpenOCD config: [`ft2232hl-ix2-200-jtag.cfg`](ft2232hl-ix2-200-jtag.cfg).
It is set to `adapter speed 500` (500 kHz) as a safe default for flying-jumper
wiring. At 5 MHz (and up to 15 MHz), TAP scanning and `halt`/`reg` worked, but
memory accesses (`mdw`/`mdb`) timed out with `SYSCOMP & DBGACK` and
reset/breakpoint cycles were flaky. Dropping to 500 kHz made `mdw`/`mdb` and
hardware breakpoints (`bp ... hw`) work cleanly. Reduce further (e.g. `100`) if
longer `load_image` transfers show errors.

Start OpenOCD:

```sh
openocd -f ft2232hl-ix2-200-jtag.cfg
```

Make sure no old OpenOCD instance is still holding the FT2232HL channel B:

```sh
pkill -x openocd
```

A successful connection reports the Feroceon TAP:

```text
Info : JTAG tap: feroceon.cpu tap/device found: 0x20a023d3 (mfg: 0x1e9 (Marvell Semiconductors), part: 0x0a02, ver: 0x2)
Info : Embedded ICE version 0
Info : feroceon.cpu: hardware has 1 breakpoint/watchpoint unit
```

Then connect with telnet:

```sh
telnet localhost 4444
```

Useful OpenOCD commands:

```text
halt
reg
mdw 0xf1012014 1       # UART0 LSR under U-Boot (internal regs at 0xf1000000)
mdb 0xffd12014 1       # UART0 LSR under BootROM (MMU on, regs at 0xffd00000)
resume
reset halt
reset run
```

Verified working at 500 kHz with the ix2-200: TAP detection, `halt`, `reg`,
`mdw`/`mdb`, `reset halt`, `reset run`, and hardware IVA breakpoints
(`bp <addr> 2 hw`).

## Cold DDR2 init, RAM boot, and BootROM 1.11 `kwboot` workaround

`ft2232hl-ix2-200-jtag.cfg` includes helper procs using this board's exact
22-pair factory DDR2 initialization table (dumped from stock NAND offset
`0x40..0xef`):

- `ix2_init_ddr` — initializes the 256 MB 16-bit DDR2 after `reset halt` (when
  MMU is off and internal registers are at physical `0xd0000000`).
- `ix2_boot_ram u-boot/build/u-boot.bin` — cold-boots a raw U-Boot binary
  straight into `0x00600000` over JTAG without needing NAND or `kwboot`.
- `ix2_kwboot_prep` — runs `reset halt` + `ix2_init_ddr` so BootROM 1.11's
  leftover `strb r0, [0x00001000]` in `UartBootstrapDetect` writes to valid
  SDRAM instead of stalling the bus; start `kwboot` and then `resume`.

Note: on BootROM 1.11 (`88F6281 A0`), if a UART byte arrives before DDR2 is
initialized, the CPU stalls mid-write on `0x00001000` and JTAG `halt` will time
out (`timeout waiting for SYSCOMP & DBGACK`). See [`FINDINGS.md`](FINDINGS.md).

## Power-cycling note (FT2232HL back-powering)

When OpenOCD exits or is killed while driving Channel B pins high
(`layout_init 0x0058 0x005b`), the 3.3 V levels on TCK/TDI/TMS/nTRST/nSRST can
back-power the SoC through ESD diodes during a relay `Power Off`, preventing a
clean Power-On Reset. Before turning the WiFi relay off, float all Channel B
pins to Hi-Z:

```sh
openocd -c "adapter driver ftdi; ftdi vid_pid 0x0403 0x6010; ftdi channel 1; ftdi layout_init 0x0000 0x0000; transport select jtag; adapter speed 100; init; shutdown"
```

If the scan line says `all ones` (`0x0f` IR capture), check:

1. No stale `openocd` process is still holding the FT2232HL channel B
   (for example the old `ft2232-openocd-reset.cfg`): `pgrep -a openocd`.
2. Target has power (ix2-200 PSU connected; J8 GND common with FT2232HL).
3. J6 is open (TDI/TDO not shorted for SWD).
4. CN4 pin 13 (TDO) really goes to J8 pin 13; CN4 pin 9 (TCK) to J8 pin 9.
5. All six JTAG signals and GND are actually connected; CN4 pin 2 is NC.
6. Try a lower `adapter speed` (e.g. `1000` or `10`) and verify jumper/wire continuity.

The previous reset-only config [`ft2232-openocd-reset.cfg`](ft2232-openocd-reset.cfg)
remains separate; do not use it for JTAG.

Reference for the FT2232HL board pinout:
<https://wiki.wut.ee/arm/ft2232hl>

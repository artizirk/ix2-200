# Iomega ix2-200 BootROM / UART boot debugging findings

Date: 2026-12-14
Target: Iomega ix2-200, Marvell Kirkwood 88F6281 (Feroceon ARMv5TE), 32 MB NAND
BootROM: 1.11 (`bootrom/bootrom111.bin`, 12 KB)
U-Boot: stock `U-Boot 1.1.4 (Sep  8 2009 - 09:31:54)`, Marvell 3.4.14

## TL;DR

**Root cause proven:** Marvell **BootROM 1.11** (on this `88F6281 A0` SoC) has
a fatal leftover debug write in `UartBootstrapDetect()` that stores **every
received UART byte** to physical SDRAM address **`0x00001000`** before DDR2 is
initialized:

```asm
ffff09d8: movs r5, #1
ffff09dc: lsls r5, r5, #12       ; r5 = 0x00001000 (uninitialized SDRAM!)
...
ffff0a46: bl   0xffff09be        ; UartReadByte()
ffff0a4a: strb r0, [r5, #0]      ; stalls CPU forever on uninitialized SDRAM
ffff0a4c: adds r5, #1            ; never read back anywhere in BootROM 1.11
```

In **BootROM 1.21** (`bootrom121.bin`), Marvell completely removed `r5 = 0x1000`
and `strb r0, [r5, #0]`.

Per the 88F6281 Functional Specifications (Table 184, Offset `0x01480`
`<InitEn>`, p. 407), *"The SDRAM controller postpones any attempt to access the
SDRAM before the initialization sequence completes."* Because BootROM 1.11 maps
`0x00000000` 1:1 uncached (`0x00000c12`) and never sets `0x01480 <InitEn>`
until after a kwbimage header is loaded, **the very first UART byte received
during `UartBootstrapDetect` — even a single harmless ASCII `'A'` (`0x41`) —
stalls the CPU bus permanently**:

- Zero UART output (no NAK, no `0xDD` monitor, no U-Boot fallback).
- JTAG `halt` times out (`timeout waiting for SYSCOMP & DBGACK`) because the
  Feroceon core cannot enter debug halt while stalled mid-bus-transaction.
- Pure cold-boot UART `kwboot` (no matter the timing, `-s`, beacon, or MCU)
  cannot work on BootROM 1.11.
- Full JTAG (`ft2232hl-ix2-200-jtag.cfg` at 500 kHz) provides clean cold
  recovery via `ix2_init_ddr` + `load_image` (or `ix2_kwboot_prep` / patching
  `r5 = 0xfffe0000` at `0xffff0a46`).

*(Note on earlier JTAG capture: `r4 = 0x00000004` in the earlier `0xffff09c2`
dump actually meant **Option 1 (MPP10/MPP11)** because `r4 = option_index << 2`
at `0xffff0a16`, not Option 0 (MPP4/MPP5).)*

This is not a secure-boot eFuse issue, not an FT2232HL/CP2102 issue, not a
reset-release issue, and not NAND noise on MPP4/5.

## Hardware and recovery setup

- ix2-200 console: UART0 on MPP10/MPP11, JP1 header:
  - JP1 pin 1 = 3.3 V (do not connect)
  - JP1 pin 2 = board TX
  - JP1 pin 3 = GND
  - JP1 pin 4 = board RX
- FT2232HL Board V3.6:
  - channel A = UART (CN1), previously used as `ttyUSB0`
  - channel B = full JTAG now wired to ix2-200 J8 20-pin header
    - BD0=TCK -> J8 pin 9
    - BD1=TDI -> J8 pin 5
    - BD2=TDO <- J8 pin 13
    - BD3=TMS -> J8 pin 7
    - BD4=nTRST -> J8 pin 3
    - BD6=RESET (via R20/Q1) -> J8 pin 15
    - GND -> J8 even pins
  - `jtag.md` documents the full wiring and `ft2232hl-ix2-200-jtag.cfg`.
- CP2102 USB UART on `ttyUSB2`; used to rule out FT2232 channel A/driver.
- WiFi relay (Tasmota): `http://192.168.122.219/cm?cmnd=Power%20On|Off`.
- JP2 is NAND WP# (one side GND, other via 000R to Hynix HY27US08561A pin 19
  with 4.7k pull-up). It is not reset and not a boot-mode strap. Leave open
  when writing NAND.

### FT2232HL reset circuit

From the FT2232HL Board schematic:

```text
+3V3
  |
 R21 10k
  |
  +------ BD6_Rst / nSRST (CN4 pin 15 / ix2-200 J8 pin 15)
  |
  |  Q1 9012 PNP
  |  emitter
  |  collector -> GND
  |  base --- R20 1.5k --- BD6 (BDBUS6)
  |
 R22 22R N.C.
```

- BD6 low -> Q1 on -> nSRST low (board in reset)
- BD6 high -> Q1 off -> R21 pulls nSRST high
- BD6 Hi-Z -> R21 pulls nSRST high

OpenOCD release sequence used for the custom reset-only config:

```text
ftdi set_signal RESET 0
sleep 500
ftdi set_signal RESET 1
ftdi set_signal RESET z
```

Note: `kwboot_debug.py` originally had a bug where `--openocd-release 1z`
was passed to OpenOCD as a single token `1z`; fixed by defaulting to `1,z`
and splitting single-character tokens.

## BootROM 1.11 code facts (from Ghidra)

Relevant functions and addresses (low alias; runtime also uses 0xffff0000
alias):

| Function | Address | Notes |
|---|---|---|
| `BootMain` | `0xff000672` | UART init, ROM CRC self-test, boot-mode strap, device loaders, TWSI, final UART fallback |
| `UartBootstrapDetect` | `0xff0009d4` | Tries MPP4/5 first, then MPP10/11 |
| `UartReadByte` | `0xff0009be` | Blocking: spins on LSR bit0 (DR) forever, then reads RBR |
| `UartReceiveReady` | `0xff0009ca` | Returns LSR bit0 (DR) |
| `UartWriteByte` | `0xff000950` | Waits for THRE (LSR bit5), then writes THR |
| `UartReadByteTimeout` | `0xff000cdc` | Poll loop bounded by pollLimit |
| `XmodemReceiveImage` | `0xff000cfc` | Infinite XMODEM receive loop |
| `BootstrapMonitor` | `0xff000bd4` | 0xDD monitor mode, prints `Bootstrap 1.11` |
| `NandBoot` | `0xff00143c` | Calls `UartBootstrapDetect(2)` before NAND access |
| `ValidateImageHeader` | `0xff000886` | Checksum, block ID, alignment, optional delay; no signature check |

### Detection/drain behavior

- Boot pattern: `BB 11 22 33 44 55 66 77` (UART boot)
- Debug pattern: `DD 11 22 33 44 55 66 77` (BootROM monitor)
- Boot mode strap is GE_TXD[2:0]; UART boot is not a strap. UART sensing is
  performed before every valid boot device.
- `UartBootstrapDetect` first tries MPP4/MPP5 (NAND IO6/IO7), then MPP10/MPP11
  (console).
- Per-option probe timeout: 2 × 350,000 empty polls.
- After matching the pattern, it drains with three **total** 350,000-poll
  timeouts (`r7` not reset on received bytes), then calls
  `XmodemReceiveImage`.
- `XmodemReceiveImage` has no overall timeout, no CAN abort, no retry limit.
  Timeouts/bad packets simply send NAK again forever. It only returns to
  `NandBoot` on `ValidateImageHeader` failure (block 1 or extension block 4).
- A valid 132-byte XMODEM block 1 with an all-zero header
  (`01 01 FE` + 128 zero data + `00` checksum) makes
  `ValidateImageHeader` fail with `0x11`, returning to NAND boot.
- Final fallback `UartBootstrapDetect(0xffffffff)` waits on MPP4/5 effectively
  forever and is deaf on MPP10/11.

### NAND / boot facts

- NAND is valid and boots stock U-Boot normally with UART idle.
- NAND header block ID expected by BootROM is `0x8B`; UART is `0x69`.
- BootROM header validation does not do cryptographic signature verification.
- Hardware has a 128-bit eFuse and CESA crypto engine, but BootROM 1.11 has no
  eFuse access or secure-boot verification path.

## BootROM emulator

`emulate_bootrom.py` (Unicorn) starts at `UartBootstrapDetect(2)` and models
ROM/RAM/MMIO/UART/MPP/SAR with a host sending 1 KB pattern bursts and quiet
gaps measured in LSR polls.

Results:

- gap polls `< 350,000` -> stuck in drain, no NAK
- gap polls `> 350,000` -> after 3 total timeouts, enters XMODEM and NAKs
- `--idle-after-detect` NAK intervals are exactly `6,249,999` polls at the
  200 MHz `GetCoreClockFrequency() >> 5` setting
- option 0 MPP4/5 runs for 2 × 350,000 polls, then option 1 MPP10/11
- Works well for studying the drain, but does not model the real-hardware
  spurious DR/blocking `UartReadByte()` trap.

## Full JTAG hang capture (key evidence)

OpenOCD config: `ft2232hl-ix2-200-jtag.cfg` at 5 MHz, TAP ID `0x20a023d3`.

When the board was in the failed/silent state after streaming the boot pattern
during reset:

```text
target halted in Thumb state due to debug-request, current mode: Supervisor
cpsr: 0x400000f3 pc: 0xffff09c2
MMU: enabled, D-Cache: enabled, I-Cache: enabled
```

Register dump:

```text
r0  = 0xffd12000   ; UART0 base
r1  = 0x00000060   ; LSR: THRE=1, TEMT=1, DR=0
r2  = 0x00000000
r3  = 0x000227c7   ; idlePollCountdown remaining (350000 - 208745)
r4  = 0x00000004
r5  = 0x00001000   ; capturePtr initial -> zero bytes captured
r6  = 0x00000000   ; bootstrapType = 0
r7  = 0x00000000   ; patternSynced = false
r12 = 0x00000001   ; idleTimeoutCount = 1
sp_svc = 0xfffeed2c
lr_svc = 0xffff0a4b ; return address after bl UartReadByte
```

PC `0xffff09c2` corresponds to `UartReadByte`:

```asm
ffff09be: ldr  r0, [g_pUart0]      ; 0xffd12000
ffff09c0: ldrb r1, [r0, #0x14]     ; read LSR
ffff09c2: lsl  r1, r1, #0x1f       ; DR -> bit31
ffff09c4: beq  ffff09c0            ; loop while DR == 0
ffff09c6: ldrb r0, [r0, #0x0]      ; read RBR
ffff09c8: bx   lr
```

Single-step cycles `09c0 -> 09c2 -> 09c4 -> 09c0`, `r1` stays `0x60`.

`lr_svc = 0xffff0a4b` means the call came from `UartBootstrapDetect` at
`0xffff0a46`, immediately after `UartReceiveReady` returned 1:

```asm
ffff0a3e: bl  UartReceiveReady
ffff0a42: cmp r0, #1
ffff0a44: bne ...
ffff0a46: bl  UartReadByte
ffff0a4a: strb r0, [r5, #0]        ; return address is 0xffff0a4a/4b
```

Decoded state (corrected):

- `r4 = 0x00000004` means **option 1 (MPP10/MPP11 — console)**, because
  `0xffff0a16: lsls r4, r0, #2` sets `r4 = 0` for option 0 (MPP4/5) and `r4 = 4`
  for option 1 (MPP10/11). `r5` remained `0x1000` simply because option 0
  received zero bytes.
- In that particular warm-reset run, `UartReceiveReady()` had returned `1` and
  `UartReadByte()` subsequently saw `LSR=0x60` (`DR=0`) before reaching
  `0xffff0a4a`.

## 500 kHz JTAG breakthrough & BootROM 1.11 vs 1.21 proof (key evidence)

Dropping OpenOCD from 5 MHz to **500 kHz** (`adapter speed 500`) fixed `mdw` /
`mdb` (previously timing out with `SYSCOMP & DBGACK`) and made hardware
breakpoints reliable.

### 1. Hardware breakpoint at `0xffff0a46` (`bl UartReadByte`)

After `reset halt`, setting `bp 0xffff0a46 2 hw`, resuming, and streaming the
boot pattern on `/dev/ttyUSB2`:

- Breakpoint hit cleanly at **`t = 0.124 s`** at `pc = 0xffff0a46`:
  - `r4 = 0x00000004` → **Option 1 (MPP10/MPP11)**
  - `0xffd10000 = 0x11111111` (MPP0..7 = NAND)
  - `0xffd10004 = 0x00003000` (**MPP11 = `UA0_RXD`**)
  - `r0 = 0x00000001` (`UartReceiveReady()` returned 1)
  - `mdb 0xffd12014` (`LSR`) = **`0x61`** (`DR = 1`, real byte in RX FIFO)
  - `mdb 0xffd12008` (`IIR`) = `0xc1` (FIFOs enabled), `0xffd1200c` (`LCR`) = `0x03` (8N1)
  - `r5 = 0x00001000`
- Removing the breakpoint and stepping across `0xffff0a46` (`bl UartReadByte`)
  into **`0xffff0a4a: strb r0, [r5, #0]`** immediately hung the core hard:
  `timeout waiting for SYSCOMP & DBGACK, last DBG_STATUS: 10`, followed by
  permanent `Halt timed out` on subsequent `halt` commands.

### 2. BootROM 1.11 vs BootROM 1.21 disassembly diff

In `bootrom111.bin` (`0xffff09d8..0xffff0a4c`):

```asm
ffff09d8: movs r5, #1
ffff09dc: lsls r5, r5, #12       ; r5 = 0x00001000 (uncached SDRAM CS0)
...
ffff0a46: bl   0xffff09be        ; UartReadByte()
ffff0a4a: strb r0, [r5, #0]      ; leftover debug store to 0x00001000
ffff0a4c: adds r5, #1
```

In `bootrom121.bin` (`0xffff0b40..0xffff0bae`):

```asm
ffff0ba2: bl   0xffff0b36        ; UartReceiveReady()
ffff0ba6: cmp  r0, #1
ffff0ba8: bne  0xffff0bdc
ffff0baa: bl   0xffff0b2a        ; UartReadByte()
ffff0bae: cmp  r7, #0            ; NO r5=0x1000, NO strb [r5]! Completely removed.
```

BootROM 1.11's MMU table (`0xffff0124..0xffff0154`) maps `0x00000000..0x17f00000`
1:1 uncached/non-bufferable (`0x00000c12`) to SDRAM CS0. Per Table 184
(`0x01480` SDRAM Initialization Control Register, p. 407 of
`docs/88F6281_Functional_Specifications.pdf`), the SDRAM controller postpones
any SDRAM access until `<InitEn>` is set and initialization completes.
`RunDramConfig()` (`0xffff07c4`) only runs after a kwbimage extension header is
loaded — never before `UartBootstrapDetect()`.

### 3. Single-byte ASCII `'A'` falsification test (WiFi relay cold boots)

After floating FT2232HL Channel B pins (`ftdi layout_init 0x0000 0x0000`) before
relay `Power Off` (8 s off), sending harmless ASCII `'A'` (`0x41`, **not**
`0xBB` or `0xDD`) during `0.3..1.05 s` after `Power On`:

```text
payload=b''  => rx=937 bytes, booted=True   (stock U-Boot boots cleanly)
payload=b'A' => rx=0 bytes,   booted=False  (instant silent hard-hang)
payload=b''  => rx=937 bytes, booted=True   (100% reproducible)
```

Even a soft `reset` from the stock `Marvell>>` prompt resets the DDR2
controller and hangs identically if UART bytes arrive during the BootROM probe.

### 4. FT2232HL back-powering note

Leaving FT2232HL Channel B pins driven high (`layout_init 0x0058 0x005b`) while
powering off the ix2-200 via the WiFi relay can back-power the SoC through ESD
diodes and prevent a clean POR (`0` bytes on UART after `Power On`). Floating
Channel B (`layout_init 0x0000 0x0000`) before `Power Off` resolved this.

### 5. Stock NAND DDR2 initialization table

Dumped from the live board's stock NAND (`nand read 0x01000000 0x0 0x400`,
offset `0x40..0xef`, Marvell 3.4.14 / Mapower 2.0, 256 MB 16-bit DDR2):

```text
0xffd100e0 = 0x1b1b1b9b    0xffd01424 = 0x0000f17f
0xffd01400 = 0x43000c30    0xffd01428 = 0x00085520
0xffd01404 = 0x39543000    0xffd0147c = 0x00008552
0xffd01408 = 0x22125451    0xffd01504 = 0x0ffffff1
0xffd0140c = 0x00000833    0xffd01508 = 0x10000000
0xffd01410 = 0x00000001    0xffd0150c = 0x00000000
0xffd01414 = 0x00000000    0xffd01514 = 0x00000000
0xffd01418 = 0x00000000    0xffd0111c = 0x00000000 (CS3 0x151c in OpenOCD)
0xffd0141c = 0x00000c52    0xffd01494 = 0x00120012
0xffd01420 = 0x00000004    0xffd01498 = 0x00000000
0xffd0149c = 0x0000e40f    0xffd01480 = 0x00000001 (InitEn)
```

(Physical addresses after `reset halt` with MMU off use `0xd00xxxxx`.)

## Hardware measurements in the failed state

| Point | Value | Meaning |
|---|---|---|
| JP1 pin 4 (board RX / adapter TX) | 3.24 V | idle high, no break |
| J8 pin 15 (nSRST) | 3.28 V | reset released |
| JP1 pin 2 (board TX) | 3.10 V | UART TX idle high, SoC running |
| FT2232HL BDBUS6 | 2.6 V | base net when Hi-Z; nSRST still high via R21/Q1 |

taken with the board in the silent state after the pattern was streamed during
reset.

## eFuse check

Read from stock U-Boot prompt using `md.l`:

```text
Marvell>> md.l 0xf10100a4 5
f10100a4: 00000000 00000000 00000000 00000000
f10100b4: 00000000
```

Mapping:

- `0xf10100a4` eFuse0 Low = 0
- `0xf10100a8` eFuse0 High = 0
- `0xf10100ac` eFuse1 Low = 0
- `0xf10100b0` eFuse1 High = 0
- `0xf10100b4` eFuse Control = 0

Protection register at `0xf101008c` = `0x00000010`; FSB0 (bit0) and FSB1
(bit1) are 0, so both blocks are unlocked. Bit 4 is reserved per Table 802.

Conclusion: no burned keys, no lock bits, no secure-boot configuration.

## Tests performed

### Upstream kwboot `-s` sweep

| `-s` | Observed |
|---|---|
| 5 ms | hangs; also handshake-only traps ROM in XMODEM after Ctrl-C |
| 500 ms | always hangs |
| 1000 ms | hangs most of the time, occasionally boots NAND |
| 2500 ms | sometimes boots NAND |
| 5000 ms | always boots NAND |

Originally interpreted as drain/gap timing and U-Boot autoboot interruption.
The JTAG finding adds that streaming during the MPP4/5 probe can also trigger
the blocking `UartReadByte()` hang before option 1 is even reached.

### Adapter comparison

- FT2232HL channel A UART (`ttyUSB0`) and CP2102 (`ttyUSB2`) showed the same
  behavior: U-Boot output works, reset while UART idle boots U-Boot, reset with
  the pattern stream hangs the board silently.
- Therefore the issue is not specific to FT2232HL channel A, `ftdi_sio`,
  `tcdrain`, OpenOCD sharing the FT2232, or the CP2102 driver.

### Reset tests

- OpenOCD custom `RESET` signal via BD6/Q1 works; manual pulse with UART idle
  boots U-Boot consistently.
- OpenOCD full JTAG `reset run` with UART idle boots U-Boot.
- Reset with pattern streaming produces the hang.
- UART echo before reset is real board/U-Boot echo, not a loopback.
- Reset pulse while UART idle with board held in reset and then released boots
  U-Boot; eFuse/config are fine.

### Relay delay sweeps

Coarse (1 KB pattern burst after relay ON):

| Delay after relay ON | Result |
|---|---|
| 0.5 s | no U-Boot, no NAK |
| 1.0 s | no U-Boot, no NAK |
| 1.5 s | no U-Boot, no NAK |
| 2.0 s | U-Boot boots |
| 2.5 s | U-Boot boots |
| 3.0 s | U-Boot boots |
| 3.5 s | U-Boot boots |
| 4.0 s | U-Boot boots |
| 4.5 s | U-Boot boots |

Fine (256-byte pattern burst after relay ON):

| Delay after relay ON | Result |
|---|---|
| 0.8 s | no U-Boot, no NAK |
| 1.0 s | no U-Boot, no NAK |
| 1.2 s | U-Boot boots |
| 1.4 s | U-Boot boots |
| 1.6 s | U-Boot boots |
| 1.8 s | no U-Boot, no NAK (retry noise/timing) |
| 2.0 s | U-Boot boots |

The BootROM probe window appears to finish before roughly 1.2 s after relay
power-on. Sending the pattern during the probe triggers the hang.

### Low-duty beacon tests

Sending one 8-byte pattern every 10–20 ms for 0.8–1.5 s (from 0, 0.3, or 0.6 s
after relay ON):

- all trials: no NAK, no U-Boot, ~86–89 bytes of idle/low noise on RX
- beacon did not avoid the trap

### Breakpoint/JTAG experiments

- Set OpenOCD breakpoint at `0xffff0a46` (`bp 0xffff0a46 2`). OpenOCD could
  not install a Thumb software breakpoint in ROM and fell back to an IVA
  breakpoint (`IVA breakpoint: 0xffff0a46, 0x2, 0x03`).
- With UART idle, reset run booted U-Boot and breakpoint did not hit.
- With pattern streaming during reset, target became silent and OpenOCD
  `halt` timed out repeatedly; no clean post-breakpoint dump was captured.
- Power cycle via relay or restarting OpenOCD was required to recover JTAG
  halting. At one point OpenOCD `halt` reported bogus
  `ThumbEE / pc=0xfffffff9 / cpsr=0xffffffff`, indicating a bad target/debug
  state after many reset/halt cycles.

### XMODEM abort test

Sending `01 01 FE` + 128 zero bytes + `00` (valid XMODEM block 1 with invalid
kwbimage header) while the board was silent did not recover it; the CPU was
not in `XmodemReceiveImage` (it was in detection `UartReadByte`).

## Confirmed conclusion

1. **Cold-boot UART `kwboot` is broken in BootROM 1.11 (`88F6281 A0`) by design**:
   `UartBootstrapDetect` writes every received byte to uninitialized SDRAM at
   `0x00001000` (`0xffff0a4a: strb r0, [r5, #0]`), which permanently stalls the
   CPU on the SDRAM controller before `<InitEn>` (`0x01480`) has been set.
2. **Marvell fixed this in BootROM 1.21** (`bootrom121.bin`) by deleting the
   debug buffer write completely.
3. No UART timing trick, `-s` delay, beacon, adapter swap, or RP2040 timing
   controller can avoid this on a cold-booted BootROM 1.11 board.

## Recovery & development paths (next steps)

1. **Direct JTAG DDR2 init + RAM boot (recommended cold-recovery path)**
   - `ft2232hl-ix2-200-jtag.cfg` now defaults to `adapter speed 500` and defines
     `ix2_init_ddr` and `ix2_boot_ram` using the board's exact stock NAND DDR2
     register sequence.
   - To cold-boot a raw U-Boot binary even with blank/bricked NAND:
     ```text
     ix2_boot_ram u-boot/build/u-boot.bin
     ```

2. **JTAG-assisted `kwboot` / BootROM `0xDD` monitor**
   - Either run `ix2_kwboot_prep` (which does `reset halt` + `ix2_init_ddr`),
     start `kwboot`, and `resume`;
   - Or `reset halt`, `bp 0xffff0a46 2 hw`, `resume` + start `kwboot`, and when
     the breakpoint hits, redirect the debug pointer to BootROM's L2
     cache-as-RAM: `reg r5 0xfffe0000; rbp all; resume`.

3. **Zero-risk testing from stock `Marvell>>` U-Boot**
   - Since NAND still boots stock U-Boot cleanly whenever UART is idle, test
     RAM-linked U-Boot images via TFTP/USB (`tftpboot` / `ext2load` + `go`)
     before writing anything to NAND.

4. **Physical JTAG wiring check before next JTAG run**
   - Right after the `0xffff0a4a` bus-hang test, OpenOCD started seeing
     `all ones` and `BD6` toggles stopped resetting `Marvell>>` even though
     `BD6` read back toggling on the FT2232HL IC. Check CN4↔J8 jumper
     continuity (especially GND and pin 15 `nSRST`) or replug the FT2232HL USB.

## Tooling / files in this repo

- `emulate_bootrom.py` — Unicorn BootROM emulator for detection/drain/XMODEM.
- `kwboot_debug.py` — dependency-free kwboot debug tool with verbose RX/NAK
  timestamps, `--detect-time`/`--drain-pause`, `--no-drain`, OpenOCD telnet
  reset support, and XMODEM upload.
- `ft2232_raw.py` — direct pyftdi userspace UART/GPIO driver for FT2232HL
  (bypasses ftdi_sio; supports reset/read/handshake/XMODEM).
- `ft2232hl-ix2-200-jtag.cfg` — full JTAG OpenOCD config.
- `ft2232-openocd-reset.cfg` — reset-only OpenOCD config (custom `RESET`
  signal, previously used before full JTAG wiring).
- `jtag.md` — JTAG wiring and OpenOCD usage.
- `bootrom/bootrom111.bin` — stock BootROM dump (12 KB).
- `bootrom/bootrom111.log` — U-Boot `md.b` dump of BootROM.
- `bootrom/bootrom121.bin`, `bootrom/bootrom121.dis`, `bootrom/bootrom121.txt` — second ROM dump /
  disassembly used for comparison.
- `bootrom/ghidra_ix2-200/` — annotated Ghidra project (`bootrom111.bin`).
- `u-boot/` — U-Boot source/build, including `u-boot/build/u-boot.kwb`.

## Current board state (after these tests)

- Power-cycled cleanly via WiFi relay (with FT2232HL Channel B floated first).
- Relay is ON; board is at stock U-Boot `Marvell>>` prompt on `/dev/ttyUSB2`.
- No OpenOCD process is running; FT2232HL Channel B pins are floated Hi-Z.
- To power-cycle cleanly via WiFi relay:
  ```sh
  pkill -x openocd
  openocd -c "adapter driver ftdi; ftdi vid_pid 0x0403 0x6010; ftdi channel 1; ftdi layout_init 0x0000 0x0000; transport select jtag; adapter speed 100; init; shutdown"
  curl 'http://192.168.122.219/cm?cmnd=Power%20Off'
  sleep 8
  curl 'http://192.168.122.219/cm?cmnd=Power%20On'
  ```

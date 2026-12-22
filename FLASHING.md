# Flashing U-Boot to the Iomega ix2-200

## Image

```text
firmware/ix2-200-u-boot.kwb
size:   609024 bytes (0x94b00)
CRC32:  4e5d9414
SHA256: e1e073763bead95c18eed6c1660e665b341f73dc01934de34f43a2a2c193b29b
```

Built from the `u-boot` branch `ix2-200` (latest board/feature commit
`1bb2b942528e`, including the `mvgbe` RX descriptor re-arm fix, lwIP
bootstage progress markers, 3-stage power-LED boot progress, and the
NAND/env/field-update configuration).

The embedded banner is `U-Boot 2027.01-rc4-00007-g1bb2b942528e-dirty
(Dec 23 2026 - 00:19:01 +0200) Iomega StorCenter ix2-200` (dirty due to the
local `tools/Makefile` `-DOPENSSL_ENGINE_STUBS` host-build workaround).

The image is a NAND kwbimage v0 (`blockid 0x8b`, 512-byte NAND pages,
payload loaded/executed at `0x600000`). Its DDR2 register table matches the
stock NAND dump (`backups/ix2-200-nand.bin`, Marvell 3.4.14 / Mapower 2.0).

## Warning / recovery

Flashing replaces the bootloader in NAND blocks starting at offset `0`.
Before flashing, keep the full NAND data + OOB backups from `backups/`:

- `backups/ix2-200-nand.bin`
- `backups/ix2-200-nand-oob.bin`

The current U-Boot environment has two 16 KiB copies at `0x100000` and
`0x104000` (new layout). The current U-Boot image ends at `0x94b00`, so erase
`0x0..0xa0000` for a U-Boot update; do not erase past `0x100000`, which would
hit both environment copies. The old stock environment at `0xa0000` is
preserved in `backups/ix2-200-uboot-env.txt`.

If the board fails to boot after flashing, it can be recovered over JTAG
with `ft2232hl-ix2-200-jtag.cfg` (for example `ix2_boot_ram`, or
`ix2_kwboot_prep` plus the UART flow), or by restoring the NAND backup with
a working bootloader/programmer. Note that cold-boot BootROM 1.11 UART
`kwboot` is broken by the `strb [0x1000]` bug documented in `FINDINGS.md`.

## Method 1: flash from an existing U-Boot prompt (TFTP or USB)

This works from either the stock `Marvell>>` prompt or the new
`ix2-200>` prompt, provided the file can be loaded into RAM.

1. Load `firmware/ix2-200-u-boot.kwb` to RAM address `0x02000000`.
   - TFTP example (serve the file from a TFTP server):
     ```text
     setenv serverip 10.0.0.1
     setenv ipaddr 10.0.0.11
     tftpboot 0x02000000 ix2-200-u-boot.kwb
     ```
   - USB FAT/ext2 example (copy the file to the USB drive first):
     ```text
     usb start
     fatload usb 0:1 0x02000000 ix2-200-u-boot.kwb
     ```
   - On the stock U-Boot prompt there is no `loadb`/`loadx`; to load
     over UART, use the RAM upload stub at `0x04000000` (receive a
     4-byte big-endian length followed by the image into `0x02000000`)
     and then continue with the commands below.

2. Verify the RAM copy:
   ```text
   crc32 0x02000000 0x94b00
   ```
   Expected CRC32: `4e5d9414`. For rebuilt images substitute the actual size
   and CRC32; current images are ~`0x94b00` bytes and must be erased/written
   with a size up to `0xa0000`.

3. Erase the bootloader area up to but not including the environment:
   ```text
   nand erase 0x0 0xa0000
   ```
   Do not erase past `0x100000` on the current layout; that would erase
   `u-boot-env` at `0x100000`. (When migrating from the old stock layout,
   erase/recreate the environment separately.)

4. Write the image:
   ```text
   nand write 0x02000000 0x0 0x94b00
   ```

5. Read the image back and verify it:
   ```text
   nand read 0x03000000 0x0 0x94b00
   crc32 0x03000000 0x94b00
   ```
   Expected CRC32: `4e5d9414`.

6. Reset the board:
   ```text
   reset
   ```

7. On first boot, check that the banner is the new U-Boot and that NAND
   and the environment appear:
   ```text
   U-Boot 2027.01-rc4-00007-g1bb2b942528e-dirty...
   DRAM:  256 MiB
   NAND:  32 MiB
   Loading Environment from NAND... OK
   ix2-200>
   ```

## Environment

The clean environment used on this board is:

```text
bootcmd=if tftpboot ${scriptaddr} boot.scr.uimg; then echo boot.scr.uimg downloaded; source ${scriptaddr}; else echo TFTP boot.scr.uimg download failed; bootflow scan -lb; fi
bootdelay=3
ethaddr=00:D0:B8:11:C7:D4
eth1addr=00:D0:B8:11:C7:D4
ethprime=ethernet-controller@76000
autoload=no
ipaddr=192.168.122.111
serverip=192.168.122.11
netmask=255.255.255.0
scriptaddr=0x01b00000
```

U-Boot uses the white power LED for boot progress: 500 ms blink while
booting/idle, 100 ms blink during network/kernel reads, solid when handing off
to Linux; errors turn on the red health LED. After a fresh erase of both env
blocks, run `saveenv` until both `0x100000` and `0x104000` copies are populated
and valid. Each env copy is a single 16 KiB erase block (`CONFIG_ENV_RANGE`
defaults to `CONFIG_ENV_SIZE`), so bad-block fallback relies on the redundant
copy rather than a spare block within each region.

If starting from an old stock environment, clean it from the new U-Boot
prompt while preserving the MAC addresses:

```text
env default -a
env set ethaddr 00:D0:B8:11:C7:D4
env set eth1addr 00:D0:B8:11:C7:D4
env set autoload no
saveenv
```

The old stock environment is preserved in `backups/ix2-200-uboot-env.txt`.

## Verified hardware functionality

The shipped `firmware/ix2-200-u-boot.kwb` image was tested on the ix2-200 with:

- NAND detection, reads, scratch erase/write/read at end of NAND, and
  redundant environment load/save and fallback recovery
- SATA SSD on port 1 (GPT partitions, FAT EFI partition, raw reads)
- USB host/storage, FAT read/write/delete, raw block read/write
- Ethernet DHCP/TFTP/ping and HTTP `wget` after the `mvgbe` RX fix
  (`ethernet-controller@76000`; verified 4 MiB download CRC)
- GPIO, LEDs (power-LED boot progress: 500 ms idle, 100 ms network/TFTP,
  solid on OS handoff, red health LED on error), and `button` scripting

# Flashing U-Boot to the Iomega ix2-200

## Image

```text
firmware/ix2-200-u-boot.kwb
size:   587008 bytes (0x8f500)
CRC32:  1906d8dc
SHA256: bff9626d33fc18b92215aa1d58cb0ec75e04b4e72f74aa8ea514bbee57527290
```

Built from the `u-boot` branch `ix2-200` (latest board/feature commit
`c1e72b3888b6`, including `869a1a877f32 net: mvgbe: defer RX descriptor re-arm
until free_pkt` and the NAND/env/feature configuration `ca4bbe8a3dd5`).

The embedded banner is `U-Boot 2027.01-rc4-00010-gc1e72b3888b6-dirty
(Dec 20 2026 - 00:09:32 +0200) Iomega StorCenter ix2-200` (dirty due to the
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
`0x104000` (new layout); U-Boot itself ends at `0x8f500`, so erasing
`0x0..0x90000` for a U-Boot update preserves both environment copies. The old
stock environment at `0xa0000` is preserved in `backups/ix2-200-uboot-env.txt`.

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
   crc32 0x02000000 0x8f500
   ```
   Expected CRC32: `1906d8dc`.

3. Erase the bootloader area up to but not including the environment:
   ```text
   nand erase 0x0 0x90000
   ```
   Do not erase past `0x90000` on the current layout; that would erase
   `u-boot-env` at `0x100000`. (When migrating from the old stock layout,
   erase/recreate the environment separately.)

4. Write the image:
   ```text
   nand write 0x02000000 0x0 0x8f500
   ```

5. Read the image back and verify it:
   ```text
   nand read 0x03000000 0x0 0x8f500
   crc32 0x03000000 0x8f500
   ```
   Expected CRC32: `1906d8dc`.

6. Reset the board:
   ```text
   reset
   ```

7. On first boot, check that the banner is the new U-Boot and that NAND
   and the environment appear:
   ```text
   U-Boot 2027.01-rc4-00006-...
   DRAM:  256 MiB
   NAND:  32 MiB
   Loading Environment from NAND... OK
   ix2-200>
   ```

## Environment

The clean environment used on this board is:

```text
bootcmd=if tftpboot ${scriptaddr} boot.scr.uimg; then echo boot.scr.uimg downloaded; run tftp_led_blink; source ${scriptaddr}; else echo TFTP boot.scr.uimg download failed; led status:red:health_led on; bootflow scan -lb; fi
bootdelay=3
ethaddr=00:D0:B8:11:C7:D4
eth1addr=00:D0:B8:11:C7:D4
ethprime=ethernet-controller@76000
autoload=no
ipaddr=192.168.122.111
serverip=192.168.122.11
netmask=255.255.255.0
scriptaddr=0x01b00000
tftp_led_blink=led status:blue:backup_led on; sleep 0.15; led status:blue:backup_led off; sleep 0.15; led status:blue:backup_led on; sleep 0.15; led status:blue:backup_led off
```

The white power LED software-blinks at a 500 ms period by default while
U-Boot is running. After a fresh erase of both env blocks, run `saveenv`
until both `0x100000` and `0x104000` copies are populated and valid.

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

The flashed image was tested on the ix2-200 with:

- NAND detection, reads, scratch erase/write/read at end of NAND, and
  redundant environment load/save and fallback recovery
- SATA SSD on port 1 (GPT partitions, FAT EFI partition, raw reads)
- USB host/storage, FAT read/write/delete, raw block read/write
- Ethernet DHCP/TFTP/ping and HTTP `wget` after the `mvgbe` RX fix
  (`ethernet-controller@76000`; verified 4 MiB download CRC)
- GPIO, LEDs (boot flash + 500 ms default power-LED blink), and `button` scripting

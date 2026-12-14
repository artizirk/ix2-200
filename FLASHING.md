# Flashing U-Boot to the Iomega ix2-200

## Image

```text
firmware/ix2-200-u-boot.kwb
size:   521728 bytes (0x7f600)
CRC32:  b54ef8e2
SHA256: 996700efa223f6885e660bdc153899432ed2c66fe3d6369c90f7c4b692c34b73
```

Built from the board support commit in the `u-boot` worktree:

```text
3a3b9bc7ad98 board: iomega: Add support for StorCenter ix2-200
```

The embedded banner is `U-Boot 2027.01-rc4-00006-g9bc602d1c0a6-dirty
(Dec 15 2026 - 00:04:23 +0200) Iomega StorCenter ix2-200` (the source
commit was amended after this binary was built to include the final
dumped-NAND DDR table in `kwbimage.cfg`; the verified image is this exact
file and checksum).

The image is a NAND kwbimage v0 (`blockid 0x8b`, 512-byte NAND pages,
payload loaded/executed at `0x600000`, blocksize `0x7f304`). Its DDR2
register table matches the stock NAND dump (`backups/ix2-200-nand.bin`,
Marvell 3.4.14 / Mapower 2.0).

## Warning / recovery

Flashing replaces the bootloader in NAND blocks starting at offset `0`.
Before flashing, keep the full NAND data + OOB backups from `backups/`:

- `backups/ix2-200-nand.bin`
- `backups/ix2-200-nand-oob.bin`

The stock environment occupies offset `0xa0000` (16 KiB, `CONFIG_ENV_SIZE=0x4000`)
and is not touched by the erase range below.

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
   crc32 0x02000000 0x7f600
   ```
   Expected CRC32: `b54ef8e2`.

3. Erase the bootloader area up to but not including the environment:
   ```text
   nand erase 0x0 0x80000
   ```
   Do not erase through `0xa0000` unless you have backed up the
   environment or intend to recreate it.

4. Write the image:
   ```text
   nand write 0x02000000 0x0 0x7f600
   ```

5. Read the image back and verify it:
   ```text
   nand read 0x03000000 0x0 0x7f600
   crc32 0x03000000 0x7f600
   ```
   Expected CRC32: `b54ef8e2`.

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
bootcmd=bootflow scan -lb
bootdelay=3
ethaddr=00:D0:B8:11:C7:D4
eth1addr=00:D0:B8:11:C7:D4
ethprime=ethernet-controller@76000
autoload=no
```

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
  environment load/save
- SATA SSD on port 1 (GPT partitions, FAT EFI partition, raw reads)
- USB host/storage, FAT read/write/delete, raw block read/write
- Ethernet DHCP and ping (`ethernet-controller@76000`)
- GPIO, LEDs, boot-time LED flash, and `button` scripting

# Iomega ix2-200 backups

- `ix2-200-nand.bin` — full 32 MiB NAND data-area dump (32,768 KiB / 65,536 x 512-byte pages, no bad blocks).
  - SHA-256: `6c2bd15ecf90d90a11f14d18af7a09d5aeb835a685d656e61dd8ee9831c04fa5`
  - CRC32: `e614bfa4` (matches U-Boot `crc32 0x02000000 0x2000000`)
- `ix2-200-nand.bin.sha256` / `.crc32` — checksum files.
- `ix2-200-nand-oob.bin` — full 1 MiB NAND OOB/spare-area dump (65,536 pages x 16 bytes).
  - SHA-256: `41dd649257eb658902b5b39a242cdc9f1310e97c1ce222262b5943436530ba9c`
  - CRC32: `8426cafc` (matches U-Boot `crc32` of the RAM OOB buffer)
- `ix2-200-nand-oob.bin.sha256` / `.crc32` — checksum files.
- `ix2-200-uboot-env.txt` — stock U-Boot environment output (`printenv`).

Dumped from the live board's stock U-Boot `Marvell>>` prompt over the CP210x UART
using `nand read 0x02000000 0x0 0x2000000` and a RAM helper that transmitted
the buffer at 500000 baud. The OOB area was read page-by-page with the `0x50`
READOOB command via the NAND controller window at `0xf9000000` and transferred
the same way.

## Contents

| Offset | End | Contents |
|---|---:|---|
| `0x000000` | `0x072ED8` | U-Boot 1.1.4 / Marvell 3.4.14 kwbimage v0 NAND image (Mapower 2.0, 32 MB) |
| `0x0A0000` | `0x0A4000` | U-Boot environment (16 KiB block, CRC32 valid, 71 variables) |
| `0x100000` | `0x35E67C` | `uImage` — Linux 2.6.31.8 kernel (`iomega_zImage`, 2015-06-10) |
| `0x540000` | `0x7EAB5B` | `uImage` — gzip ext2 recovery initrd (`iomega_initrd`, 2015-08-04) |
| `0x900000` | `0xAF1824` | `uImage` — old Linux 2.6.22.18 kernel (2009-08-27) |
| `0xC00000` | `0x2000000` | Erased (`0xFF`) `root` partition; no root filesystem in NAND |

All other areas are erased (`0xFF`). The `root2` partition mentioned in the
environment's legacy `mtdparts` is beyond this 32 MB device/dump.

## Component details

### U-Boot (`0x000000`)

- kwbimage v0, NAND block ID `0x8b`, 512-byte pages, default/1-bit ECC
- Payload size `0x72cd8` at source offset `0x200`, load address `0x00600000`, entry `0x00670000`
- 22 DDR2 register-write entries in the kwbimage extension header (`0xffd100e0`, `0xffd01400`..`0xffd01480`)
- Banner: `U-Boot 1.1.4 (Sep  8 2009 - 09:31:%4) Marvell version: 3.4.14`
- The dump contains a couple of apparent single-bit anomalies relative to the live
  boot banner (`09:31:%4` vs `09:31:54`, and `se|env` vs `setenv` inside a built-in
  env string), likely uncorrected NAND bit errors in the OOB-less data dump.

### U-Boot environment (`0x0A0000`)

- Standard CRC32-prefixed environment; stored CRC32 `0xe9e79933` verified valid.
- Matches `ix2-200-uboot-env.txt`.
- Current `bootcmd` loads `/uImage` + `/uInitrd` from `ide 0:1`; `flash_load` provides
  the alternate NAND boot path from `0x100000`/`0x540000`.
- `kernel@nand` still references the old kernel at `0x900000`.
- Legacy `mtdparts` defines a 128 MB layout (`root2` extends to `0x8000000`) and
  overlapping `uboot`/`uboot_env` regions.

### Kernel `0x100000` — Linux 2.6.31.8

- uImage header and data CRC valid; ARM zImage, load/entry `0x8000`, size `0x25e63c`.
- Build: `soho@bsoho172.iomegacorp.com`, gcc 4.3.2 (Sourcery G++ Lite 2008q3-72),
  `#1 Wed Jun 10 14:38:54 EDT 2015`.
- Decompresses to a 5,034,176-byte vmlinux with a tiny built-in initramfs
  (`/dev/console`, `/root`).

### Initrd `0x540000`

- uImage ramdisk, gzip-compressed, header/data CRC valid, size `0x2aab1b`.
- Decompresses to a 7,000,000-byte ext2 filesystem image
  (UUID `e1ac2a71-e39e-4176-8f8c-0836cac1bbeb`, 1 KiB blocks, BusyBox 1.9.2).
- Iomega lifeline/recovery ramdisk: `linuxrc`, `mount_images.sh`, `common.sh`,
  `emc_imager.sh`, `recovery`, `resetbuttonmon`, `mdadm`, LVM2, `parted`,
  `e2fsck`, `nandwrite`, `flash_eraseall`.
- Assembles a RAID1 `/dev/md0` from the HDDs, activates `/dev/md0_vg/BFDlv`, mounts
  `apps`/`config` images from disk, and supports USB/network re-imaging plus NAND
  `zImage`/`initrd` updates. It is not a general rootfs.

### Old kernel `0x900000` — Linux 2.6.22.18

- uImage header/data CRC valid; ARM zImage, size `0x1f17e4`.
- Build: `root@flash`, gcc 4.2.1, `#54 Thu Aug 27 15:39:12 CST 2009`.
- Decompresses to a 4,078,564-byte vmlinux; likely the original 2009 stock/lifeline kernel.

## Privacy note

The dump and `ix2-200-uboot-env.txt` retain the board's device-specific data:

- MAC address `00:D0:B8:11:C7:D4` (`ethaddr`/`eth1addr` at `0xA03E2`/`0xA03FD`)
- Configured network addresses `ipaddr=192.168.1.11`, `serverip=10.0.0.1`, `netmask=255.255.255.0`

No serial numbers, passwords, private keys, certificates, SSH keys, or user files
are present. The root NAND partition is empty; the application/root data lives on
the hard disks and is not part of this dump.

### OOB / spare area

- 1,048,576 bytes = 65,536 pages x 16-byte spare area.
- All bad-block marker bytes (spare byte 5 in the first two pages of each block) are `0xFF`; no bad blocks.
- Bytes 4, 5, and 8..15 are `0xFF` on every page.
- Bytes 0..3 and 6..7 contain per-page 1-bit Hamming ECC parity for the 14,237 programmed pages
  (unprogrammed pages keep all `0xFF` spare bytes).

## Restore caveat

The data-area dump can be restored via U-Boot `nand write` so ECC/OOB is regenerated.
For an exact raw-chip restore including ECC and bad-block metadata, use
`ix2-200-nand.bin` together with `ix2-200-nand-oob.bin`.

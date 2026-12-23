# ix2-200 NAND repartition and U-Boot reflash plan

## Goals

1. Give U-Boot a full 1 MiB NAND partition.
2. Move the environment out of the 1 MiB U-Boot area and enable two
   redundant environment copies.
3. Define a UBI partition for the rest of NAND.
4. Enable U-Boot TCP/HTTP `wget` support.
5. Bundle any other U-Boot-only changes that would otherwise require a second
   NAND reflash.

Kernel, DTB, initramfs, RAUC userspace, and SATA A/B filesystem setup are
separate from the U-Boot reflash unless they are explicitly listed below.

## Current state

- NAND: 32 MiB, 512-byte pages, 16 KiB erase blocks (`0x4000`).
- U-Boot image: `0x7f600` bytes at offset `0x0`; `CONFIG_BOARD_SIZE_LIMIT` is
  `0x9f000` (651264).
- Environment: single copy at `0xa0000`, `CONFIG_ENV_SIZE=0x4000`.
- U-Boot `mtdparts` claims `u-boot` at `0x0..0x100000`, which overlaps the
  environment at `0xa0000`, and defines the old `uImage`/`rootfs` partitions.
- Linux DTS independently defines the same overlapping layout.
- `CONFIG_ENV_REDUNDANT` is disabled.
- `CONFIG_CMD_WGET`, `CONFIG_WGET`, and `CONFIG_PROT_TCP` are disabled.
- `CONFIG_BOOTMETH_RAUC`, `CONFIG_BOOTCOUNT_LIMIT`, and watchdog support are
  disabled.

The stock NAND backup has no bad blocks, but all new offsets and sizes must
remain erase-block aligned.

## Target NAND layout

```text
Offset      Size        Name              Notes
0x000000    0x100000    u-boot            1 MiB; read-only in Linux
0x100000    0x004000    u-boot-env        primary env, 16 KiB erase block
0x104000    0x004000    u-boot-env-redund second env, 16 KiB erase block
0x108000    0x008000    reserved          32 KiB padding/reserved
0x110000    0x1ef0000   ubi               ~30.9 MiB UBI/UBIFS partition
0x2000000               end of 32 MiB NAND
```

Matching U-Boot default:

```text
CONFIG_MTDIDS_DEFAULT="nand0=orion_nand"
CONFIG_MTDPARTS_DEFAULT="mtdparts=orion_nand:0x100000@0x0(u-boot)ro,0x4000@0x100000(u-boot-env),0x4000@0x104000(u-boot-env-redund),0x8000@0x108000(reserved),0x1ef0000@0x110000(ubi)"
```

Notes:

- The old environment at `0xa0000` is intentionally erased; it is inside the
  new 1 MiB U-Boot partition.
- Each environment copy occupies exactly one 16 KiB erase block with the
  current settings. `CONFIG_ENV_RANGE` defaults to the environment size.
  This provides no spare block for bad-block skipping; the stock chip has no
  bad blocks, but this is a tradeoff to revisit if necessary.
- The `reserved` gap keeps UBI starting on a clean 64 KiB-aligned boundary.
  UBI can instead start at `0x108000` with size `0x1ef8000` if the 32 KiB is
  wanted.

## U-Boot defconfig changes (requires reflash)

File: `u-boot/configs/ix2-200_defconfig`

Environment:

```text
CONFIG_ENV_SIZE=0x4000
CONFIG_ENV_OFFSET=0x100000
CONFIG_ENV_OFFSET_REDUND=0x104000
CONFIG_ENV_REDUNDANT=y
```

Do not enable `CONFIG_ENV_REDUNDANT_UPGRADE`; the old environment will be
erased rather than migrated.

Update `CONFIG_MTDPARTS_DEFAULT` as above. `CONFIG_ENV_IS_IN_NAND`,
`CONFIG_CMD_NAND`, `CONFIG_CMD_SAVEENV`, `CONFIG_CMD_UBI`, `CONFIG_CMD_UBIFS`,
and `CONFIG_MTD_UBI` are already enabled.

Network `wget`/TCP:

```text
CONFIG_CMD_WGET=y
CONFIG_WGET=y
CONFIG_PROT_TCP=y
CONFIG_PROT_TCP_SACK=y
CONFIG_DNS=y
CONFIG_CMD_DNS=y
```

`CONFIG_WGET` selects `CONFIG_PROT_TCP` on the legacy network stack, but list
the dependencies explicitly for clarity. Keep `CONFIG_NET_LEGACY=y`.

Important limitation: U-Boot `wget` only supports `http://` on the legacy
stack. `CONFIG_WGET_HTTPS` depends on `NET_LWIP` plus mbedTLS and is a much
larger change; do not include it in this reflash unless HTTPS is required.

Image size:

- Rebuild and verify the resulting `u-boot.kwb` is smaller than `0x100000`.
- `CONFIG_BOARD_SIZE_LIMIT` is now set to `1048576` (`0x100000`) to enforce
  the 1 MiB partition limit.

Filesystem write policy:

- Keep FAT write support as the only writable filesystem in U-Boot:
  `CONFIG_CMD_FAT=y`, `CONFIG_FS_FAT=y`, `CONFIG_FAT_WRITE=y`.
  This provides `fatwrite`, `fatrm`, and `fatmkdir` (plus generic `save`/`rm`/
  `mkdir` on FAT). `CONFIG_FAT_RENAME` remains disabled, so `mv`/rename is not
  available on FAT.
- Do **not** enable `CONFIG_CMD_EXT4_WRITE` / `CONFIG_EXT4_WRITE`; ext4 stays
  read-only (`CONFIG_CMD_EXT4=y`, `CONFIG_CMD_EXT2=y`, `CONFIG_FS_EXT4=y`).
- Do **not** enable `CONFIG_FS_BTRFS` or `CONFIG_CMD_BTRFS`.
- If a SATA boot partition needs to be written from U-Boot, use FAT. ext4 and
  BTRFS images can still be read by U-Boot once their read support is
  compiled in; Linux/RAUC handles updates to them.

## Static-U-Boot field-upgrade preparation

U-Boot will stay static in the field, so any command or image-format support
that future remote-recovery scripts might need must be compiled in now.
Already available (no change): Hush `if`/`for`/`test`, `setexpr`, `echo`,
`run`, `source`, `sleep`, env export/import, CRC32, GPIO, LED, button, NAND,
UBI/UBIFS, SATA, USB, FAT read/write, ext4 read, TFTP/DHCP/ping, MII/MDIO,
and bootstd/bootflow.

Selected for the initial reflash:

```text
# FIT images and integrity checks
CONFIG_FIT=y
CONFIG_SHA256=y
CONFIG_CMD_HASH=y
CONFIG_HASH_VERIFY=y
CONFIG_CRC32_VERIFY=y

# Bootm / future kernel headroom
CONFIG_SYS_BOOTM_LEN=0x1000000

# Button-triggered recovery (CMD_BUTTON is already enabled)
CONFIG_BUTTON_CMD=y

# Software LED blinking via cyclic framework (GPIO LEDs have no HW blink)
CONFIG_LED_SW_BLINK=y

# Environment diagnostics/repair
CONFIG_CMD_NVEDIT_INFO=y
CONFIG_CMD_ERASEENV=y
CONFIG_CMD_NVEDIT_LOAD=y

# FAT update staging
CONFIG_FAT_RENAME=y

# PStore / Ramoops diagnostic support
CONFIG_CMD_PSTORE=y
CONFIG_CMD_PSTORE_MEM_ADDR=0x0f000000
CONFIG_CMD_PSTORE_MEM_SIZE=0x100000
CONFIG_CMD_PSTORE_RECORD_SIZE=0x10000
CONFIG_CMD_PSTORE_CONSOLE_SIZE=0x10000
CONFIG_CMD_PSTORE_FTRACE_SIZE=0x10000
CONFIG_CMD_PSTORE_PMSG_SIZE=0x10000

# Optional recovery helpers
CONFIG_CMD_TFTPPUT=y
CONFIG_CMD_FS_UUID=y
CONFIG_CMD_GPT=y
CONFIG_RANDOM_UUID=y
CONFIG_CMD_BOOTMENU=y
CONFIG_CMD_UBI_RENAME=y

# Compile in for future use; remains inactive while upgrade_available=0
CONFIG_BOOTCOUNT_LIMIT=y
CONFIG_BOOTCOUNT_ENV=y
CONFIG_CMD_BOOTCOUNT=y
```

Notes on these choices:

- FIT keeps the legacy `uImage` path working while allowing future
  kernel+DTB+initrd/config images with hashes. `CONFIG_FIT_SIGNATURE=y` is not
  selected yet; static U-Boot would embed signature keys, so key policy/rotation
  should be decided explicitly before enabling it.
- `CONFIG_SYS_BOOTM_LEN=0x1000000` gives 16 MiB headroom. Review
  `fdt_addr_r`/`ramdisk_addr_r` in `u-boot/include/configs/ix2-200.h` once FIT
  or separate-DTB booting is used so future images do not overlap.
- `CONFIG_CMD_PSTORE_*` uses a 1 MiB reservation at
  `0x0f000000..0x0f100000`, safely below U-Boot's relocated image/malloc/stack
  area near the top of the 256 MiB RAM and above the low kernel/initrd load
  area. The Linux kernel ramoops / DTS reserved-memory configuration must
  match this exact region.
- Recovery helpers add commands but do not change normal boot behavior. GPT
  write support should be treated as a recovery-only tool.
- `CONFIG_BOOTCOUNT_LIMIT`/`BOOTCOUNT_ENV` are compiled in now to avoid a later
  reflash; leave `upgrade_available=0` and `bootlimit` unset until fallback is
  actually configured.

Size check: all of the above (plus wget/TCP/redundant env) must still fit the
1 MiB U-Boot partition. Measure the resulting `.kwb`; if it is tight, review
optional helpers in this order: `CMD_BOOTMENU`, `CMD_GPT`/`RANDOM_UUID`,
`FIT`/hash additions.

Not needed/avoid: `CONFIG_HUSH_MODERN_PARSER=y` (experimental), lwIP migration
for the current legacy network path, ext4 write, BTRFS, NFS/SNTP unless a
specific field workflow needs them, and U-Boot watchdog support until the
Kirkwood driver is patched and tested.

## Environment contents after reflash

The old environment is erased, so first boot will use built-in defaults. At
the U-Boot prompt, recreate and save:

- `ethaddr` / `eth1addr`: restore static MAC `00:D0:B8:11:C7:D4` (or use the
  board's recorded MAC from `backups/ix2-200-uboot-env.txt`).
- `autoload=no`, `ipaddr`, `serverip`, `netmask`, `ethprime`.
- The desired TFTP/boot command and LED helper variables.
- Save with `saveenv`; verify both environment copies.

Linux-side `fw_setenv` configuration once the DTS partitions exist:

```text
/dev/mtd1  0x0  0x4000  0x4000
/dev/mtd2  0x0  0x4000  0x4000
```

The Linux DTS environment partitions must not be marked read-only if
userspace will update them.

## Linux / DTB changes (no U-Boot reflash required)

- Update `linux/arch/arm/boot/dts/marvell/kirkwood-iomega_ix2_200.dts` NAND
  partitions to the new layout:
  - `u-boot`: read-only
  - `u-boot-env` and `u-boot-env-redund`: writable if `fw_setenv` is used
  - `ubi`: writable
- Apply the same change to the DTS used by the Buildroot 6.18 kernel (or its
  patch/overlay) if that kernel is still built.
- Kernel configuration: enable `CONFIG_MTD_UBI` and `CONFIG_UBIFS_FS` for
  Linux use of the UBI area. Check the Orion watchdog option in the 7.4 tree
  (6.18 already has `CONFIG_ORION_WATCHDOG=y`).
- From Linux, format/attach the UBI partition (`ubiformat`, `ubiattach`) and
  create the desired raw/UBIFS volumes. Formatting erases the old stock
  kernel/initrd data in NAND; `backups/` remains the reference copy.

## Other U-Boot-only changes still not enabled

Remaining U-Boot changes that would require another reflash, intentionally
left out for now:

- **Watchdog support**: implemented in the current shipped image — U-Boot's
  `drivers/watchdog/orion_wdt.c` now supports `marvell,orion-wdt` (Kirkwood),
  with `CONFIG_WDT=y`, `CONFIG_WDT_ORION=y`, `CONFIG_CMD_WDT=y`, and a 20 s
  timeout; Linux takes over via `WATCHDOG_HANDLE_BOOT_ENABLED`,
  `WATCHDOG_OPEN_TIMEOUT=60`, and `S60watchdog`.
- **Native RAUC bootmeth**: `CONFIG_BOOTMETH_RAUC` is MMC-only in this tree and
  rejects SATA/non-MMC devices. The USB A/B implementation uses a boot script
  following `BOOT_ORDER`/`BOOT_x_LEFT` whose state lives in `ix2-env.txt` on
  the USB filesystem via U-Boot `env import`/`env export`, so it does not modify
  the NAND environment.
- **Verified boot**: `CONFIG_FIT_SIGNATURE` is deliberately not enabled; the
  key-management/rotation policy for a static U-Boot must be decided first.
- **Board DTS/boot-LED automation**: `CONFIG_LED_BOOT` and a `boot-led` DT
  property are not enabled; scripts can start/stop blinking explicitly with
  `led ... blink`. Changing the built-in default `bootcmd` in
  `include/configs/ix2-200.h` is also not part of this build; runtime
  `setenv`/`saveenv` handles it after flashing.
- **Additional commands with no current field workflow**: NFS, SNTP, lwIP,
  ext4 write, BTRFS, and KVM/EFI-style tooling.


## Build result (unflashed)

Built with:

```sh
make -C u-boot ARCH=arm CROSS_COMPILE=arm-none-eabi- O=build ix2-200_defconfig
make -C u-boot ARCH=arm CROSS_COMPILE=arm-none-eabi- O=build -j
```

Resulting sizes:

```text
u-boot.bin       586248 bytes  0x8f208
u-boot.kwb       587008 bytes  0x8f500
1 MiB - kwb    460992 bytes  0x70980 free
```

Checksums of `u-boot/build/u-boot.kwb`:

```text
CRC32  0x1906d8dc
SHA256 bff9626d33fc18b92215aa1d58cb0ec75e04b4e72f74aa8ea514bbee57527290
```

The image remains well below the 1 MiB U-Boot partition and does not reach
either the new environment at `0x100000` or the UBI partition at `0x110000`.
This build includes the `mvgbe` RX descriptor race fix (fixed and verified large
HTTP `wget` transfers) and sets the white power LED to software-blink at a
500 ms period from board late init while U-Boot is running.
The existing hardware-verified `firmware/ix2-200-u-boot.kwb` has not been
replaced; this new image still needs hardware testing before doing so.

## Flash and migration procedure

1. Build the new U-Boot image and record its size, CRC32, and SHA256.
   Verify the `.kwb` file is below `0x100000` and does not overlap the new env
   offsets.
2. Keep/record the old environment values; `backups/ix2-200-nand.bin`,
   `backups/ix2-200-nand-oob.bin`, and `backups/ix2-200-uboot-env.txt` remain
   untouched.
3. Load the new kwbimage into RAM and verify its CRC32 from the existing
   U-Boot prompt.
4. Erase the first region including the old environment, e.g.:
   ```text
   nand erase 0x0 0x108000
   nand write 0x02000000 0x0 <new-image-size>
   ```
   This erases the old U-Boot, the old env at `0xa0000`, and the new env
   blocks. Do not erase past `0x100000` once new env contents exist.
5. Reset into the new U-Boot. Expect missing environment at `0x100000` on
   first boot; set the required variables and run `saveenv`.
6. Update `FLASHING.md`, `AGENTS.md`, and firmware checksums only after the
   new image has been hardware-verified. Keep the existing verified
   `firmware/ix2-200-u-boot.kwb` checksum record consistent with whatever
   image is actually shipped.

## Verification

U-Boot:

- Banner, DRAM, NAND detection, and `mtdparts` show the new non-overlapping
  layout.
- `saveenv` updates env; both `0x100000` and `0x104000` copies are valid.
- Erase/corrupt one env copy and reset; U-Boot recovers from the other copy.
- Confirm U-Boot image and env regions do not overlap.
- Test TFTP still works (existing path).
- Test HTTP `wget`, both by IP (`http://192.168.122.11/...`) and, if DNS is
  enabled, by hostname through a DHCP-provided DNS server. Verify download
  size/CRC32 against the host file.
- Check resulting binary size/CRC/SHA and update documentation.

Linux/kernel:

- `/proc/mtd` shows the new partitions and expected read-only/writable flags.
- UBI attaches and UBIFS volume mounts after formatting.
- `fw_printenv`/`fw_setenv` can read and update both env copies.
- RAUC and SATA A/B tests are a follow-up phase.

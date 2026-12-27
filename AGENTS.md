# AGENTS.md

Repo for reverse-engineering and running Linux on the Iomega StorCenter ix2-200
(Marvell Kirkwood 88F6281, single ARMv5TE Feroceon core, 256 MB RAM, 32 MB NAND).
There is no host test suite; verification means building images and testing on
the real board over UART/JTAG.

## Critical hardware / boot facts

- **BootROM 1.11 UART bug:** any byte arriving during the BootROM UART probe is
  stored to uninitialized SDRAM at `0x00001000` before DDR2 init, permanently
  stalling the CPU (no output, JTAG halt times out). Keep UART idle during
  reset/power-on; do not stream `kwboot`/patterns on cold boot. `FINDINGS.md` has
  the proof and recovery flow. The `pico-kwboot/README.md` claim of bypassing
  this predates the finding and does not work on BootROM 1.11.
- Recovery is via JTAG (`jtag.md`): use `ft2232hl-ix2-200-jtag.cfg` at
  **500 kHz** (not 5 MHz; memory accesses time out there). `ix2_boot_ram
  u-boot/build/u-boot.bin` cold-boots RAM without NAND; `ix2_kwboot_prep` lets
  BootROM UART boot survive.
- Before relay power-off, float FT2232HL channel B
  (`ftdi layout_init 0x0000 0x0000`) and kill stale `openocd`; otherwise the
  adapter back-powers the SoC and prevents a clean POR. See `jtag.md`.
- U-Boot occupies NAND `0x0..0xa0000` (current image ends around `0x96900`);
  the environment has two 16 KiB copies at `0x100000` and `0x104000`, followed
  by `reserved` at `0x108000` and a `ubi` partition at `0x110000`. When
  updating U-Boot with current images, erase `0x0..0xa0000` (the old
  `0x0..0x90000` range truncates images larger than `0x8f500`); this preserves
  the environment copies and the old stock env block at `0xa0000`. Full
  NAND/OOB/env backups are in `backups/`; treat them as read-only. Flashing
  procedure and image checksums are in `FLASHING.md`.
- `firmware/ix2-200-u-boot.kwb` is the hardware-verified image (includes the
  `mvgbe` RX descriptor race fix, lwIP boot-progress markers, 3-stage power-LED
  progress, Kirkwood `orion_wdt` watchdog support, and redundant-env/UBI-capable
  layout); its recorded SHA256/CRC32 must not be replaced casually by a fresh
  build. Stock
  U-Boot only understands DOS/MBR partition tables; the flashed modern U-Boot
  supports GPT and ext2/ext4/FAT as well.

## Boot flow (current board state)

`BootROM 1.11 -> modern U-Boot from NAND offset 0 -> automatic TFTP boot ->
Linux 7.4-rc7 + Buildroot initramfs`. The redundant NAND U-Boot environment
(at NAND `0x100000`/`0x104000`) is configured as:

```text
bootdelay=3
autoload=no
ethaddr=00:D0:B8:11:C7:D4
eth1addr=00:D0:B8:11:C7:D4
ethprime=ethernet-controller@76000
ipaddr=192.168.122.111
serverip=192.168.122.11
netmask=255.255.255.0
scriptaddr=0x01b00000
bootcmd=if tftpboot ${scriptaddr} boot.scr.uimg; then echo boot.scr.uimg downloaded; source ${scriptaddr}; else echo TFTP boot.scr.uimg download failed; bootflow scan -lb; fi
button_cmd_0_name=Reset Button
button_cmd_0=run altbootcmd
altbootcmd=setenv autoload no; if dhcp; then if wget ${scriptaddr} http://ix2-200.arti.ee/altboot.cmd.uimg; then source ${scriptaddr}; fi; fi
```

- The host currently serves `/tmp/opencode/bootroot` (the live copy of
  `buildroot/output/images/ix2-200/` boot files) with **TFTP-only**
  `dnsmasq` on `br0` at `192.168.122.11` (no DHCP range); U-Boot uses the static
  `192.168.122.111` address above for TFTP. Once Linux boots, `eth1` runs DHCP
  (`udhcpc`) and gets an address from the LAN DHCP server instead (currently
  `192.168.122.101`, reachable for SSH as `root`/`root`). Power-cycle via the
  WiFi relay at `http://192.168.122.219/`; serial console is `/dev/ttyUSB0` at
  115200 8N1 (`bt`). The production board is also always reachable for admin
  SSH (`root`, key-only) over the WireGuard VPN at `172.20.1.151`.
- `boot.scr.uimg` comes from `buildroot/board/ix2-200/boot.cmd`. It sets
  `loadaddr=0x08000000`, `bootargs=console=ttyS0,115200n8`, leaves the U-Boot
  default 500 ms white power LED blink active, TFTPs the FIT image `image.itb`,
  blinks the blue backup LED on success, runs `bootm ${loadaddr}`, and turns on
  the red health LED on failure. The FIT (`buildroot/board/ix2-200/image.its`,
  built by `post-image.sh`/`make-fit.sh`) contains the zImage, DTB, and gzip
  initramfs with CRC32 hashes; bootm loads them at `0x00008000`, `0x01800000`,
  and `0x01A00000`, respectively. Use CRC32 rather than SHA256 in FIT hashes:
  with U-Boot's D-cache off, SHA256 verification added ~40 s per boot, while
  CRC32 adds <1 s over legacy image loading.
- Holding the reset button during boot (`CONFIG_BUTTON_CMD`) runs `altbootcmd`,
  which DHCPs and fetches `http://ix2-200.arti.ee/altboot.cmd.uimg` over HTTP
  with U-Boot's lwIP `wget`, then sources it. `altboot.cmd` (repo root) sets
  `loadaddr=0x08000000` and HTTP-boots `http://ix2-200.arti.ee/image.itb`; both
  objects live in the public S3 bucket `ix2-200.arti.ee` (rclone remote
  `s3.wut.ee:ix2-200.arti.ee`). Update with e.g.:
  ```sh
  buildroot/output/host/bin/mkimage -A arm -O linux -T script -C none \
      -n altboot.cmd -d altboot.cmd altboot.cmd.uimg
  rclone copyto altboot.cmd.uimg s3.wut.ee:ix2-200.arti.ee/altboot.cmd.uimg
  rclone copyto buildroot/output/images/ix2-200/image.itb \
      s3.wut.ee:ix2-200.arti.ee/image.itb
  ```
  If the button is held and HTTP boot fails, `altbootcmd` returns and the
  normal TFTP `bootcmd` runs as fallback.
- U-Boot uses the white power LED to show boot progress: software-blink at
  500 ms while booting/idle, 100 ms during network/kernel reads, and solid when
  handing off to Linux; errors turn on the red health LED
  (`CONFIG_SHOW_BOOT_PROGRESS`, `CONFIG_LED_SW_BLINK`). The saved `bootcmd`
  leaves LED control to U-Boot until Linux takes over.
- The rootfs is a RAM initramfs built by Buildroot. `buildroot/rootfs-overlay/etc/init.d/S45leds`
  sets `status:white:power_led` to `heartbeat` and `status:blue:backup_led` to
  the `netdev` trigger on `eth0` RX/TX.
- `/etc/init.d/S10data` attaches the NAND UBI partition (`/dev/mtd4`), mounts
  the UBIFS volume `ubi0:data` on `/data`, and points `/etc/dropbear` at
  `/data/dropbear` so SSH host keys persist across reboots and upgrades.
- U-Boot starts the Kirkwood hardware watchdog (`watchdog-timer@20300`,
  `orion_wdt`, `marvell,orion-wdt`) with a 20 s timeout, services it every
  1 s via the cyclic framework, and pets it once more in
  `board_quiesce_devices()` at Linux handoff. Linux keeps it alive during
  early boot (`CONFIG_WATCHDOG_HANDLE_BOOT_ENABLED`,
  `CONFIG_WATCHDOG_OPEN_TIMEOUT=60`) and `/etc/init.d/S60watchdog` starts
  BusyBox `watchdog -T 20 -t 5 /dev/watchdog` after dropbear. A hang before
  Linux marks the USB A/B slot good consumes an attempt, so repeated watchdog
  resets fall back to the other slot.
- Self-install / USB A/B boot is available from the Buildroot image without
  touching the NAND U-Boot environment:
  - `ix2-install [-d /dev/sdX]` (defaults to fetching
    `http://ix2-200.arti.ee/image.itb`) creates a FAT32 `IX2BOOT` partition on
    the USB drive with `image-a.itb`, `image-b.itb`, `boot.scr.uimg`, and
    `ix2-env.txt`. `ix2-install -y -d /dev/sdX` is noninteractive; auto-detects
    a single removable/USB disk when `-d` is omitted.
  - Add `ix2.install=/dev/sdX` (or `ix2.install=auto`) to the kernel
    command line (e.g. set in-memory `bootargs` at the U-Boot prompt before
    `run bootcmd`) for a one-shot self-install + reboot. Optional
    `ix2.install.source=URL` and `ix2.install.noreboot` are supported.
  - `ix2-upgrade` writes the image fetched from `ix2-200.arti.ee` to the
    inactive slot and switches the boot order. A/B state (`BOOT_ORDER`,
    `BOOT_A_LEFT`, `BOOT_B_LEFT`) lives in `ix2-env.txt` on the USB drive,
    read/written with U-Boot `env import`/`env export`; the NAND U-Boot env is
    never modified. U-Boot retries a slot 3 times before falling back, and
    `S95ix2-slot` marks the booted slot good by resetting its counter to 3 only
    after watchdog and dropbear are running.
  - The network `boot.scr.uimg` tries the installed USB `boot.scr.uimg` first
    and then TFTP as before; without network, the existing NAND `bootcmd`
    fallback `bootflow scan -lb` discovers the USB `/boot.scr.uimg`.
- The 5th HDD/SATA LED is not a `gpio-leds` device. It is driven by `sata_mv`
  through the SoC SATAHC LED configuration register (`0xf108002c`): U-Boot
  leaves it in the reset/inverted state (solid blue), while Linux enables
  activity/presence plus NCQ blink mode (off when idle, blinks on SATA I/O).
  It does not appear under `/sys/class/leds`.
- U-Boot 2027.01-rc4 includes the `mvgbe` RX descriptor re-arm fix
  (`869a1a877f32 net: mvgbe: defer RX descriptor re-arm until free_pkt`),
  which fixes large-file HTTP `wget` corruption; TFTP was unaffected because
  its window is stop-and-wait.
- Current `image.itb` in `buildroot/output/images/ix2-200/` is packaged from
  the `linux/` 7.4-rc7 kernel zImage/DTB (with updated NAND DTS partitions and
  `CONFIG_MTD_UBI`/`CONFIG_UBIFS_FS`) plus the Buildroot initramfs, not the
  default Buildroot 6.18.33 kernel. Rebuilding with `make -C buildroot`
  overwrites `image.itb` and `boot.scr.uimg` with the 6.18/post-image outputs;
  repackage/copy the desired 7.4 FIT afterwards. Boot files are served live
  from TFTP, so updating `image.itb` or `boot.scr.uimg` in
  `buildroot/output/images/ix2-200/` and the live TFTP directory takes effect
  on the next boot without reflashing NAND.
- Linux sees the 5-partition NAND layout. The `ubi` partition (mtd4) has been
  formatted with `ubiformat`, attached as `ubi0`, and contains a single
  full-size dynamic UBIFS volume named `data` (`ubi0:data`). The Buildroot
  initramfs includes `mkfs.ubifs`, `ubinize`, `ubiformat`, `ubiattach`, and the
  other UBI tools, plus `fw_printenv`/`fw_setenv` configured via
  `rootfs-overlay/etc/fw_env.config` for redundant `mtd1`/`mtd2` env copies.

## Layout and ownership

- Root git repo tracks docs, `backups/`, `firmware/`, and `bootrom/`; several
  big trees below are **untracked or separate git repos** (`linux/`,
  `u-boot/`, `orion-2.6.31/`, `linux-feroceon-5.1.3-ix4-200d/`,
  `buildroot/upstream/`). Check before committing or cleaning.
- `u-boot/` — branch `ix2-200`, board support in `board/iomega/ix2-200/`
  (`kwbimage.cfg` holds the dumped stock DDR2 table) and
  `configs/ix2-200_defconfig`. `tools/Makefile` has a local uncommitted
  `-DOPENSSL_ENGINE_STUBS` workaround needed with host OpenSSL 3; keep it.
- `buildroot/` — `BR2_EXTERNAL` project; currently builds the initramfs rootfs
  and a default vanilla 6.18.33 kernel. Put changes in
  `configs/ix2_200_debug_defconfig`, `board/ix2-200/` (`boot.cmd`,
  `image.its`, `post-image.sh`, `make-fit.sh`, `linux.fragment`,
  `busybox.fragment`), `patches/`, or `rootfs-overlay/`, not in the cloned
  `buildroot/upstream/` (Buildroot 2026.02.3 is cloned/patched by
  `buildroot/Makefile`).
- `linux/` — upstream 7.4-rc7 `ix2-200` branch with experimental VIVT io_uring
  and `mv643xx_eth` page_pool/NAPI patches. **Buildroot does not build this
  tree**; the current board kernel is built out-of-tree from this source into
  `/tmp/opencode/linux-7.4-build` and packaged as
  `buildroot/output/images/ix2-200/image.itb.7.4-xordio-v2` (then copied to
  `image.itb`). The 7.4 build `.config` has `CONFIG_LEDS_TRIGGER_NETDEV=y`; the
  same option is in `buildroot/board/ix2-200/linux.fragment` for future
  Buildroot builds. Prebuilt legacy 7.4 test kernels remain in
  `buildroot/output/images/ix2-200/uImage.7.4-*` for reference.
  `/tmp/opencode/linux-7.4-build` is ephemeral if `/tmp` is wiped; rebuild with
  `linux/scripts/config` + `make -C linux O=... ARCH=arm CROSS_COMPILE=... zImage`
  and package it with
  `HOST_DIR=$PWD/buildroot/output/host buildroot/board/ix2-200/make-fit.sh <zImage> <dtb> buildroot/output/images/rootfs.cpio.gz <out.itb>`.
- `rust-restic-rest/` — ARMv5 restic backend (io_uring zero-copy). Its
  `kernel/0001-io_uring-vivt-uncached-rings.patch` must stay identical to
  `buildroot/patches/0002-linux-io_uring-vivt-uncached-rings.patch`.
- `pico-kwboot/` — RP2040 firmware + host helper for UART BootROM upload.
- `orion-2.6.31/`, `linux-feroceon-5.1.3-ix4-200d/`, `oem-ix2-200-gpl/` —
  older vendor/OEM kernel sources and patches for reference; not part of the
  current Buildroot build.

## Build commands

```sh
# Full Buildroot image (first run clones upstream 2026.02.3 and applies patch)
make -C buildroot
# Kernel-only / selected package rebuilds
make -C buildroot linux-rebuild
make -C buildroot busybox-rebuild
make -C buildroot savedefconfig
# Re-run post-image manually after a kernel rebuild (otherwise HOST_DIR is unset)
HOST_DIR=$PWD/buildroot/output/host sh buildroot/board/ix2-200/post-image.sh \
    $PWD/buildroot/output/images
```

Outputs land in `buildroot/output/images/ix2-200/` (`image.itb`,
`boot.scr.uimg`, `SHA256SUMS`). Note `image.itb` there may be a manually copied
7.4-rc7 FIT (currently `image.itb.7.4-xordio-v2`), not the post-image 6.18
output. `post-image.sh` uses `board/ix2-200/image.its` and host `mkimage` FIT
support to bundle `zImage`, the `marvell/` DTB, and `rootfs.cpio.gz` (no
legacy `uImage`/`uInitrd` wrapping). Keep kernels under U-Boot's 16 MiB
`CONFIG_SYS_BOOTM_LEN` limit (hence `XFS_FS=m`, `BTRFS_FS=m`, and LZMA for
recent 7.4 server/LED kernels); `HIGHMEM` is deliberately disabled for network
throughput. Rebuilding the Buildroot rootfs (`make -C buildroot`) regenerates
`image.itb` (6.18) and `boot.scr.uimg`; repackage/copy the 7.4 FIT afterward
if the board should keep booting 7.4.

```sh
# U-Boot (built with arm-none-eabi-gcc; output build/u-boot.kwb)
make -C u-boot ARCH=arm CROSS_COMPILE=arm-none-eabi- O=build ix2-200_defconfig
make -C u-boot ARCH=arm CROSS_COMPILE=arm-none-eabi- O=build -j

# rust-restic-rest: offline ARMv5 build; requires buildroot toolchain/sysroot
make -C rust-restic-rest build      # or: make -C rust-restic-rest profiling
# Cargo uses --offline and pins libc =0.2.191; do not add deps casually.

# pico-kwboot (SDK present at /usr/share/pico-sdk on this host)
cmake -S pico-kwboot -B pico-kwboot/build -DPICO_BOARD=pico
cmake --build pico-kwboot/build -j
# Embedded-U-Boot variant: add -DKWB_IMAGE=$PWD/u-boot/build/u-boot.kwb
```

## Host tooling notes

- `emulate_bootrom.py` requires `pip install unicorn`.
- `ft2232_raw.py` requires pyftdi; `pico-kwboot/tools/pico_kwboot.py` requires
  pyserial; `kwboot_debug.py` is dependency-free.
- Network boot: the current board auto-boots via the NAND U-Boot `bootcmd`
  from TFTP-only `dnsmasq` on `192.168.122.11` serving `/tmp/opencode/bootroot`
  (a copy of the live `buildroot/output/images/ix2-200/` boot files; U-Boot
  static `192.168.122.111`; Linux then DHCPs on `eth1`, currently
  `192.168.122.101`); see `buildroot/README.md` for the saved env. `sudo ./bootserver.sh <netdev> <dir>`
  is the older DHCP/TFTP helper on `10.0.0.1/24` and does not match the current
  static env without changing the board env. Debian installer flow is in
  `README.md`.
- Detailed measurements and kernel tuning data are in `BENCHMARKS.md`;
  restic/rest-server build notes are in `docs/rest-server-armv5.md`.
- `linux/AGENTS.md` is just a symlink to the standard upstream kernel `README`.

## Important note about running the bash/shell tool

Do not hide command output with `tail` or `>/dev/null` unless it makes sense
The harness will do the truncation itself and also not hiding command output
makes it possible to post process it later if inital filtering was wrong for
some reason. Also not hiding command output gives USER ability to view long
running command progress.

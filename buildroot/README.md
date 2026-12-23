# ix2-200 Buildroot debug / benchmark image

Minimal Buildroot system for the Iomega StorCenter ix2-200
(Marvell Kirkwood 88F6281, ARMv5TE, 256 MB RAM, 2x SATA, GbE, USB,
32 MB NAND).

This tree is a `BR2_EXTERNAL` project. It builds:

- Linux from the local `linux/` repository's `ix2-200` branch with the
  `marvell/kirkwood-iomega_ix2_200` device tree, as a plain ARM zImage plus DTB
- A gzip-compressed initramfs root filesystem (`rootfs.cpio.gz`)
- A combined boot directory in `output/images/ix2-200/`:
  - `image.itb` - FIT image bundling the kernel, DTB, and initramfs with
    CRC32 hashes (SHA256 costs ~40 s per boot with U-Boot's D-cache off)
  - `boot.scr.uimg` - U-Boot script that DHCP/TFTP boots `image.itb`
  - `SHA256SUMS`

The system uses BusyBox init, musl libc, and the serial console on
`ttyS0` at 115200 with automatic root-shell login. Dropbear SSH is
enabled with a default root password of `root` (change it in
`configs/ix2_200_debug_defconfig` before using this on an untrusted
network). Because the root filesystem is an initramfs, everything runs
from RAM and is not persistent across reboots, except `/data` which is the
UBIFS volume `ubi0:data` on the NAND UBI partition. `/etc/dropbear` is
symlinked to `/data/dropbear`, so SSH host keys persist across reboots and
image upgrades.

## Building

Host prerequisites are the usual Buildroot requirements: `git`, `make`,
`gcc`, `g++`, `bc`, `bison`, `flex`, `rsync`, `unzip`, `cpio`, `wget`,
`python3`, `perl`, `patch`, `tar`, `gawk`.

```sh
make -C buildroot
```

`make` clones Buildroot 2026.02.3 into `buildroot/upstream` on the first
run and builds into `buildroot/output`. Useful targets:

```sh
make -C buildroot menuconfig
make -C buildroot linux-rebuild
make -C buildroot busybox-rebuild
make -C buildroot savedefconfig
```

The Buildroot defconfig is `buildroot/configs/ix2_200_debug_defconfig`.
It builds Linux from the local `linux/` Git repository's `ix2-200` branch
(change `BR2_LINUX_KERNEL_CUSTOM_REPO_VERSION` to a commit SHA for a
reproducible build). Kernel options are layered on top of the kernel's
`mvebu_v5_defconfig` using `buildroot/board/ix2-200/linux.fragment`.
The kernel is built as a
plain `zImage` plus DTB; `post-image.sh` uses the host `mkimage` FIT
support (`BR2_PACKAGE_HOST_UBOOT_TOOLS_FIT_SUPPORT`) and
`buildroot/board/ix2-200/image.its` to package the zImage, DTB, and
`rootfs.cpio.gz` into `image.itb`. To repackage the same components
manually (for example with an out-of-tree kernel build), run
`buildroot/board/ix2-200/make-fit.sh <zImage> <dtb> <rootfs.cpio.gz>
<output.itb>` with `HOST_DIR` set or `mkimage` with FIT support on `PATH`.

## Booting

The build assumes the custom U-Boot from `firmware/ix2-200-u-boot.kwb`
(see `FLASHING.md`) is installed and the serial console is connected to
JP1.

### Network boot (TFTP)

Serve the generated boot directory with TFTP (for example `dnsmasq` on
`192.168.122.11`) or `bootserver.sh`:

```sh
./bootserver.sh enp2s0 buildroot/output/images/ix2-200
```

`boot.scr.uimg` downloads `image.itb` to `0x08000000` and runs `bootm`.
The FIT configuration loads the kernel at `0x00008000`, DTB at
`0x01800000`, and initramfs at `0x01A00000`; U-Boot verifies the CRC32
hashes in the FIT before booting. Blinks the blue backup LED after a
successful download, and turns on the red health LED if the download
fails.

To make the board boot this automatically from the NAND-stored U-Boot
environment (using the host at `192.168.122.11`):

```text
setenv ipaddr 192.168.122.111
setenv serverip 192.168.122.11
setenv netmask 255.255.255.0
setenv tftp_led_blink 'led status:blue:backup_led on; sleep 0.15; led status:blue:backup_led off; sleep 0.15; led status:blue:backup_led on; sleep 0.15; led status:blue:backup_led off'
setenv bootcmd 'if tftpboot ${scriptaddr} boot.scr.uimg; then echo boot.scr.uimg downloaded; run tftp_led_blink; source ${scriptaddr}; else echo TFTP boot.scr.uimg download failed; led status:red:health_led on; bootflow scan -lb; fi'
saveenv
```

In Linux, `/etc/init.d/S45leds` sets `status:white:power_led` to
the `heartbeat` trigger and `status:blue:backup_led` to the `netdev`
trigger for `eth1` RX/TX activity.

For a one-off manual boot from the U-Boot prompt:

```text
tftpboot ${scriptaddr} boot.scr.uimg
source ${scriptaddr}
```

### USB stick boot and self-install with A/B upgrades

The image includes `ix2-install` / `ix2-upgrade` and a USB A/B boot script.
A fresh install writes a single FAT32 partition labelled `IX2BOOT` on the USB
drive (MBR partition table) containing:

```text
boot.scr.uimg   U-Boot A/B chooser script
image-a.itb     slot A FIT image
image-b.itb     slot B FIT image
ix2-env.txt     A/B boot state: BOOT_ORDER, BOOT_A_LEFT, BOOT_B_LEFT
```

From a running Buildroot shell:

```sh
ix2-install -d /dev/sdb          # fresh install, asks for confirmation
ix2-install -y -d /dev/sdb       # noninteractive; default source is ix2-200.arti.ee
ix2-install -d /dev/sdb -s /path/to/image.itb
ix2-upgrade                      # write newest image from ix2-200.arti.ee to inactive slot
```

`ix2-install` auto-detects the single removable USB disk when `-d` is omitted.
Both commands never modify NAND, including the NAND U-Boot environment. A/B
state is stored in `ix2-env.txt` on the USB drive and handled by U-Boot
`env import` / `env export` and by the Linux init/upgrade scripts.

For a one-shot self-install triggered from the kernel command line, add
`ix2.install=/dev/sdb` (or `ix2.install=auto`) to `bootargs`; optional
`ix2.install.source=http://...` overrides the image URL and
`ix2.install.noreboot` keeps the shell instead of rebooting. For example from
the U-Boot prompt (in-memory only, not saved to NAND):

```text
setenv ix2_skip_usb 1
setenv bootargs console=ttyS0,115200n8 ix2.install=auto
run bootcmd
```

`S90ix2-install` performs the install and reboots into the USB image.

Boot selection:

- The network `boot.scr.uimg` tries the USB `boot.scr.uimg` first, then falls
  back to TFTP booting `image.itb`.
- With no network, the existing NAND `bootcmd` fallback
  `bootflow scan -lb` finds the USB partition's `/boot.scr.uimg`.
- The USB boot script reads `ix2-env.txt`, decrements the attempt counter of
  the selected slot (saved back to `ix2-env.txt` on USB), loads
  `image-a.itb` / `image-b.itb`, and passes `ix2.boot=usb ix2.slot=A|B` in
  `bootargs`. A slot has 3 attempts before U-Boot falls back to the other
  slot (including on FIT/load failure in the same boot). `S95ix2-slot` resets
  the booted slot's counter to 3 once Linux starts and watchdog/dropbear are
  running.
- `ix2-upgrade` writes the image to the inactive slot, updates the USB boot
  script if needed, and sets `BOOT_ORDER` to try the new slot first while
  preserving the old slot as fallback.

The same image can still be booted manually from a USB/ext2/FAT device:

```text
usb start
fatload usb 0:1 0x08000000 image.itb
setenv bootargs console=ttyS0,115200n8
bootm 0x08000000
```

The same works from SATA with `sata start` and `ext2load sata ...`
once `image.itb` is on an ext2/ext4 partition.

## Included debug and benchmark tools

- **CPU / scheduler:** `stress-ng`, `lscpu`, `taskset`, `chrt`,
  `ionice`, `perf`, `top`, `vmstat`, `mpstat`, `sar`
- **Memory:** `mbw`, `memtester`, `lmbench`, `free`
- **Storage / filesystems:** `fio` (with `libaio`), `hdparm`,
  `smartctl`, `bonnie++`, `zcav`, `lsblk`, `blkid`, `mkfs.ext4`,
  `e2fsck`, `debugfs`, `mkfs.fat`, `fsck.fat`, `fstrim`, `mtd_debug`,
  `nanddump`, `nandwrite`, `flash_erase`, `flash_speed`, `nandpagetest`,
  `ubiformat`, `ubiattach`, `ubimkvol`, `ubinize`, `mkfs.ubifs`
- **Bootloader environment:** `fw_printenv` / `fw_setenv` configured for the
  redundant NAND environment partitions via `/etc/fw_env.config`
- **USB A/B install/upgrade:** `ix2-install`, `ix2-upgrade`, USB boot script
  embedded in the initramfs, persistent SSH host keys in `/data/dropbear`
- **Network:** `iperf3`, `ethtool`, `ip`, `tcpdump`, DHCP via `udhcpc`
  on `eth1` (the physical GE1 port, `ethernet-controller@76000`;
  `eth0` is the unused forced fixed-link GE0 controller)
- **Time:** BusyBox `ntpd` client (client-only, `/etc/ntp.conf` uses
  `*.pool.ntp.org`) started by `S50ntpd`; the kernel sets system time from
  `rtc0` at boot (`RTC_HCTOSYS`), and synchronized time is written back to
  `rtc0` by the kernel (`RTC_SYSTOHC`) and the ntpd `-S` RTC hook (and on
  `S50ntpd stop`)
- **Watchdog:** Kirkwood/Orion hardware watchdog via the Linux `orion_wdt`
  driver; `S60watchdog` runs BusyBox `watchdog -T 20 -t 5 /dev/watchdog`
  after dropbear, with kernel `CONFIG_WATCHDOG_OPEN_TIMEOUT=60` so early init
  hangs reset. U-Boot also starts the watchdog with a 20 s timeout, services
  it during boot, and pets it once more at handoff (`board_quiesce_devices()`),
  handing it over to Linux (`CONFIG_WATCHDOG_HANDLE_BOOT_ENABLED`)
- **Board / hardware debug:** `sensors` (LM63), `i2cdetect`, `i2cdump`,
  `i2cget`, `i2cset`, `gpiodetect`, `gpioinfo`, `gpioset`, `lsusb`,
  `lspci`, `strace`, `lsof`, `dmesg`, `devmem`, debugfs mounted at
  `/sys/kernel/debug`
- **Remote access:** Dropbear SSH server/client with SFTP support (via
  OpenSSH's `/usr/libexec/sftp-server` helper; OpenSSH's own sshd is removed
  by `board/ix2-200/post-build.sh`), serial console

Kernel-side debugging/tracing options enabled in
`linux.fragment`: `PERF_EVENTS`, `FTRACE`, function/function-graph
tracers, `SCHEDSTATS`/`SCHED_DEBUG`, `IKCONFIG_PROC` (`/proc/config.gz`),
`DEBUG_FS`, `MAGIC_SYSRQ`, `PREEMPT` (from `mvebu_v5_defconfig`), and
Kirkwood CPUfreq governors. `HIGHMEM` is disabled because the 256 MB of
RAM fits entirely in the lowmem window; this avoids the
`kmap_atomic_pfn()`/`kunmap_atomic()` fixmap overhead in
`cache-feroceon-l2.c` during per-packet DMA cache maintenance (profiling
showed it was a major network CPU cost, and disabling it raised iperf3 TCP
throughput from ~550/325 to ~940/620 Mbit/s TX/RX).

## Quick benchmark examples

Set the CPU governor to `performance` first for repeatable CPU numbers:

```sh
echo performance > /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor
```

CPU:

```sh
stress-ng --cpu 1 --cpu-method matrixprod --timeout 60s --metrics-brief
perf stat -d stress-ng --cpu 1 --timeout 10s
```

Memory:

```sh
mbw 64
memtester 64M 1
bw_mem 32m memcpy
lat_mem_rd 32m 64
```

Network (run `iperf3 -s` on a host first):

```sh
ethtool eth1
iperf3 -c <host> -t 30
iperf3 -c <host> -t 30 -P 4
```

Storage (use a scratch disk/device, not the boot medium):

```sh
hdparm -tT /dev/sda
smartctl -a /dev/sda
fio --name=seqread --filename=/dev/sda --rw=read --bs=1M --direct=1 \
    --ioengine=libaio --iodepth=16 --runtime=30 --time_based
fio --name=randread --filename=/dev/sda --rw=randread --bs=4k --direct=1 \
    --ioengine=libaio --iodepth=32 --runtime=30 --time_based
```

Board sensors and buses:

```sh
sensors
i2cdetect -l
i2cdetect -y 0
lsusb
lspci
cat /proc/mtd
mtdinfo -a
```

## Boot-tested hardware functionality

Tested on the ix2-200 with the custom U-Boot from `firmware/ix2-200-u-boot.kwb`:

- TFTP boot via `boot.scr.uimg` -> `image.itb` to a serial root shell
- Linux `ix2-200` branch on the Feroceon ARMv5TE core with 256 MB RAM, L2 cache,
  NAND, SATA (`/dev/sda`), USB storage (`/dev/sdb`), LM63 sensors
- Serial console autologin on `ttyS0`
- DHCP on `eth1` and Dropbear SSH login as `root`/`root`
- `stress-ng`, `mbw`, `perf stat`, `smartctl`, `i2cdetect`, gpio tools,
  debugfs mount and all MTD partitions

## Notes / cautions

- Root filesystem is an initramfs: there is no persistent storage unless
  you mount a disk/USB filesystem yourself under `/mnt`.
- Storage and NAND benchmark/write tests are destructive. Do not point
  `fio`/`nandwrite`/`flash_erase` at the bootloader or NAND partitions
  holding U-Boot/environment.
- `mtd-utils` test tools (`flash_speed`, `nandpagetest`) write to MTD;
  use only on a disposable area.
- Dropbear host keys are generated at boot in the initramfs and are not
  persistent.

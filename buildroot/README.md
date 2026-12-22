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
from RAM and is not persistent across reboots.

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

### USB stick boot

Copy `image.itb` to a FAT/ext2 USB stick, then:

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
- **Network:** `iperf3`, `ethtool`, `ip`, `tcpdump`, DHCP via `udhcpc`
  on `eth1` (the physical GE1 port, `ethernet-controller@76000`;
  `eth0` is the unused forced fixed-link GE0 controller)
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

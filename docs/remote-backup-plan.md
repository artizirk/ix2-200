# Remote Restic Backup Endpoint Plan — Iomega StorCenter ix2-200

## Target Architecture & Design Decisions

Based on your requirements and the existing ix2-200 hardware/software foundation (Marvell Kirkwood 88F6281, 256 MB RAM, 32 MB NAND, modern U-Boot with `orion_wdt` + USB A/B `ix2-install`/`ix2-upgrade`, Linux 7.4-rc7, `rust-restic-rest`):

```mermaid
flowchart LR
    subgraph RemoteSite["Remote Site (Behind NAT / CGNAT)"]
        subgraph IX2["Iomega ix2-200 (256 MB RAM)"]
            USB["USB A/B Boot\n(IX2BOOT FAT32)"]
            NAND["NAND UBIFS /data\n(SSH keys, WG keys, auth, config)"]
            HDD["Single SATA HDD\n(XFS /mnt/backup, hdparm spindown)"]
            FW["nftables Firewall\n(eth0: drop inbound)"]
            WG["WireGuard wg0\n(Outbound + Keepalive + Watchdog)"]
            REST["rust-restic-rest :8000\n(Basic Auth, --append-only,\n--no-verify-upload, --direct-io)"]
            SSH["Dropbear SSH :22\n(Key-only, wg0 only)"]
            PROM["Metrics Exporter :9100\n(System, WG, XFS, SMART, LM63)"]
            HW["HW Daemons\n(LM63 fanctl, SMART cron,\nLEDs, GPIO buttons, orion_wdt)"]
        end
    end

    subgraph Hub["Home / VPS Hub"]
        WGHUB["WireGuard Hub\n(Static IP or DDNS)"]
        CLIENTS["Restic Backup Clients\n(append-only -> :8000)"]
        ADMIN["Admin Prune / Check\n(SSH tunnel -> 127.0.0.1:8001 RW)"]
        MON["Prometheus + Alertmanager\n(Scrapes :9100 over wg0)"]
    end

    WG <-->|"UDP WireGuard"| WGHUB
    CLIENTS -->|"HTTP Basic Auth"| REST
    ADMIN -->|"SSH -L 8001"| SSH
    MON -->|"Scrape /metrics"| PROM
    REST --> HDD
    HW --> HDD
```

| Area | Decision |
|---|---|
| **Network** | Outbound WireGuard (`wg0`) to home/VPS hub (`PersistentKeepalive = 60`) with self-healing DDNS/handshake watchdog; **stateless `nftables`** firewall on `eth0` (benchmarked: saves ~6.2 pp RX / ~4.4 pp TX CPU vs conntrack and avoids WG double-tracking) |
| **Storage** | Single spinning SATA HDD formatted XFS (`/mnt/backup`), no LUKS (rely on restic client-side encryption for unattended reboots), `hdparm` idle spindown |
| **Restic Server** | `rust-restic-rest` on `wg0:8000` with HTTP Basic Auth, `--append-only`, `--no-verify-upload`, `--direct-io` |
| **Prune / Check** | On-demand SSH-tunneled temporary RW `rust-restic-rest` on `127.0.0.1:8001` (or local prune), keeping `:8000` strictly append-only |
| **Boot & Persistence** | Prod U-Boot `bootcmd` (USB A/B first → automatic HTTP recovery from `ix2-200.arti.ee/recovery/` if USB missing/dead); read-only normal boots on FAT32; slim ~15–20 MB initramfs in single FIT + NAND UBIFS `/data` |
| **OTA Updates** | Structured `https://ix2-200.arti.ee/prod/latest.txt` (version + SHA-256); automatic unattended A/B update when no restic backup/prune is active; keep fast CRC32 FIT hashes for U-Boot boot and `S95ix2-slot` gate |
| **Hardware Robustness** | Verified battery-backed `rtc-mv` (`/dev/rtc0`), LM63 hardware 8-point LUT fan control (`pwm1_enable=2`) + lightweight HDD/crit thermal guard, standby-safe SMART checks, status LEDs, clean power-button shutdown |
| **Observability & LAN UI** | Single lightweight Rust daemon serving read-only LAN status page on `eth0:80` (for host friend: IPv4/IPv6, WG/conn OK, temps, uptime, disk state) + `node_exporter`-compatible `/metrics` on `wg0:9100` |
| **Hardening** | Separate production Buildroot defconfig (keeping `iperf3` & `tcpdump`), SSH key-only auth bootstrapped from `https://arti.ee/keys` + extra dev/backup keys, `eth0` firewall blocking all inbound except `:80` |

---

## Phase 1: Production Buildroot Image & OS Hardening

Keep `buildroot/configs/ix2_200_debug_defconfig` untouched for lab/benchmarking, and introduce a lean, hardened production config.

### 1.1 Production Defconfig & Kernel Fragment
- **Create** `buildroot/configs/ix2_200_prod_defconfig`:
  - Remove benchmark/stress/unused tools (`BONNIE`, `FIO`, `LMBENCH`, `MBW`, `STRESS_NG`, `MTD_TESTS`, `MEMTESTER`, `STRACE`, `LINUX_TOOLS_PERF`, `DDRESCUE`, `CRYPTSETUP` — dropping `cryptsetup` also eliminates `lvm2`/`liblvm2cmd` ~4.7 MB!), while **keeping `iperf3` and `tcpdump`** for live network debugging.
  - This shrinks uncompressed initramfs from ~65 MB (debug) down to **~15–20 MB** (~7–10 MB gzipped), leaving >220 MB RAM free while keeping the single-file FIT + zero-USB-runtime-dependency advantages of initramfs over squashfs.
  - Add `BR2_PACKAGE_NFTABLES=y`, `BR2_PACKAGE_CA_CERTIFICATES=y`, `BR2_PACKAGE_LIBCURL=y`/`BR2_PACKAGE_CURL=y` (or full `wget` with TLS for verified HTTPS downloads from `https://ix2-200.arti.ee/prod/` and `https://arti.ee/keys`), and package `rust-restic-rest` + `ix2-statusd` into `/usr/sbin/`.
  - Bake `/etc/ix2-version` (build version/date) into the rootfs.
  - Set `vm.panic_on_oom=1` and `kernel.panic=10` via `/etc/sysctl.conf` so any runaway OOM triggers a clean 10s reboot instead of wedging the box.
  - Lock root password (`BR2_TARGET_GENERIC_ROOT_PASSWD=""` + post-build lock in `/etc/shadow` so password auth is impossible).
  - Keep `dropbear`, `sftp-server`, `wireguard-tools`, `xfsprogs`, `e2fsprogs`, `dosfstools`, `smartmontools`, `hdparm`, `lm-sensors`, `mtd`, `uboot-tools`, `iproute2`, `ethtool`, `openssl`, `iperf3`, `tcpdump`.
- **Update** `buildroot/board/ix2-200/linux.fragment`:
  - `CONFIG_SENSORS_LM63=y` and `CONFIG_RTC_DRV_MV=y` are already enabled and verified on the board.
  - Enable `CONFIG_NETFILTER=y`, `CONFIG_NF_TABLES=y`, `CONFIG_NF_TABLES_INET=y` (**without** `CONFIG_NF_CONNTRACK`, using pure stateless rules per the live benchmark below).
  - Enable `CONFIG_INPUT_EVDEV=y` (for `/dev/input/event0` front-panel button events).

### 1.2 Minimal NAND Wear & Persistent `/data` Layout
- Rootfs is already an in-RAM initramfs (`tmpfs`), so normal OS operation writes zero bytes to NAND.
- Update `buildroot/rootfs-overlay/etc/init.d/S10data`:
  - Mount `ubi0:data` with `noatime`.
  - Standardize `/data` directory layout:
    - `/data/config.env` — deployment variables (hostname, WG endpoint, backup disk UUID, spindown timeout, fan thresholds, restic flags)
    - `/data/dropbear/` — persistent SSH host keys
    - `/data/ssh/authorized_keys` — symlinked to `/root/.ssh/authorized_keys` (chmod `0600`)
    - `/data/wireguard/wg0.conf` — WireGuard interface & peer config (chmod `0600`)
    - `/data/restic/auth` — HTTP Basic Auth credentials for `rust-restic-rest` (chmod `0600`)
  - Keep syslog/klogd strictly in RAM ring buffer (`syslogd -C256`).

### 1.3 SSH Hardening & `eth0` Firewall
- **Dropbear**: Configure init flags `-s -g` (disable password logins, disable root password logins; key-only).
- **SSH keys**: Bootstrap initial keys from `https://arti.ee/keys` during provisioning into `/data/ssh/authorized_keys`, with clean support for appending additional dev and backup/automation keys (e.g. `/data/ssh/authorized_keys.d/*.pub` merged into `/root/.ssh/authorized_keys` on boot or managed in `/data/ssh/authorized_keys`).
- **Firewall (`S35firewall`)**: Load pure **stateless** `/etc/nftables.conf` early before network comes up (benchmarked on ix2-200: 931.7 Mbps RX / 941.1 Mbps TX at 91.5% RX CPU vs 97.7% with conntrack, and avoids double-tracking WireGuard outer UDP + inner TCP):
  - `input` policy: `drop`
  - `iif lo accept`
  - `iif wg0 accept` (peer is cryptographically authenticated by WireGuard; services bound/listening are SSH `:22`, status `:80`, restic `:8000`, metrics `:9100`)
  - `iif eth0 tcp dport 80 accept` (read-only status page for the host friend)
  - `iif eth0 udp sport { 53, 67, 123, <wg-hub-port> } accept` (DNS, DHCP, NTP, WireGuard return packets)
  - `iif eth0 tcp sport 443 tcp flags & (syn|ack) != syn accept` (HTTPS return packets for `ix2-auto-update` / `arti.ee/keys`, blocking unsolicited inbound SYNs)
  - `iif eth0 ip protocol icmp accept` and `iif eth0 ip6 nexthdr icmpv6 accept` (ping + IPv6 NDP/SLAAC)
  - Drop all other inbound on `eth0` (SSH `:22`, restic `:8000`, and `/metrics` `:9100` are unreachable from the remote LAN).

---

## Phase 2: Outbound WireGuard & Self-Healing Network Watchdog

### 2.1 RTC + NTP Time Sync & WireGuard Bring-Up
- **Verified**: `rtc-mv` (`/dev/rtc0`) is battery-backed and sets system time automatically on boot. Ensure `S50ntpd` syncs continuously and writes back to `/dev/rtc0` (`hwclock -w -u`) periodically so RTC drift stays minimal across power outages.
- Start WireGuard (`S42wireguard`) after DHCP (`eth0`) using `/data/wireguard/wg0.conf` with `PersistentKeepalive = 60` to hold NAT mappings open through remote routers/CGNAT.

### 2.2 Self-Healing Network & DDNS Watchdog (`/usr/sbin/ix2-net-watchdog`)
- Runs every 60 seconds (via BusyBox `crond` or lightweight daemon loop):
  1. **Check `eth0` link & IPv4 lease**: if no IP or default route, trigger `udhcpc` renew.
  2. **Check `wg0` latest handshake age**: parse `wg show wg0 latest-handshakes`.
  3. **If handshake > 180s stale (or never completed)**:
     - Re-resolve the hub's DDNS hostname (if configured as a hostname in `/data/config.env`) and update endpoint in-place via `wg set wg0 peer <pubkey> endpoint <ip:port>` without tearing down `wg0`.
     - If still stale after 5 minutes, cycle `wg0` down/up once and log to ring buffer.
  4. **Anti-boot-loop protection**: Never reboot simply because the hub or remote ISP is unreachable. Only log/set the health LED so the box stays calm and reconnects the instant the internet or hub returns.

---

## Phase 3: Single SATA HDD, XFS & Standby-Safe Spindown

### 3.1 Stable Disk Mounting (`S20storage`)
- **Avoid `sda`/`sdb` race** between the USB boot stick (`IX2BOOT`) and the SATA HDD:
  - Wait up to 15s for the block device matching `BACKUP_UUID` (or `LABEL=IX2DATA`) via `blkid`.
  - Mount XFS at `/mnt/backup` with `noatime,nodiratime`. XFS replays its journal automatically on mount after sudden power loss.
  - Create `/mnt/backup/restic-repo` if missing; if mount fails, set a flag `/run/storage-failed` (triggers red health LED, sets Prometheus `ix2_storage_mounted 0`, and prevents `rust-restic-rest` from starting against RAM tmpfs!).

### 3.2 Spinning HDD Spindown & Tuning
- Apply `hdparm -S 180` (15 min idle spindown; configurable in `/data/config.env`) on the SATA HDD in `S20storage` after verifying `/sys/block/<dev>/queue/rotational == 1`. Note: WD Red/Green firmware accepts `hdparm -S` but does not reliably honor the ATA standby timer (small `-S` values are ignored/remapped and large values may not trigger at all); `hdparm -y` works.
- `S21hdidle` starts `ix2-hdd-idle`, which polls `/proc/diskstats` and issues `hdparm -y` (STANDBY IMMEDIATE) after `HDD_SPINDOWN * 5` seconds without block I/O (15 min by default), so spindown works even when `-S` is ignored.
- Ensure nothing in the OS touches `/mnt/backup` periodically (no cron `find`, no `df` if it wakes disk — note `statvfs()` on a mounted XFS superblock reads from kernel memory without waking the drive, whereas `smartctl` *must* use `-n standby`).
- Ensure `rust-restic-rest` runs with `--direct-io` (and default `--tmp-dir`, `--direct-prealoc`, `--direct-syncfs`, `--direct-buffered-tail`) for optimal single-HDD XFS outer-track throughput and crash durability.

---

## Phase 4: `rust-restic-rest` Auth, Packaging & Admin Prune Workflow

### 4.1 Add HTTP Basic Auth to `rust-restic-rest`
- Currently `--no-auth` is a no-op because auth is not implemented (`rust-restic-rest/src/`).
- Add `--auth-file <path>` (e.g. `/data/restic/auth`) supporting `username:password` (or `username:sha256:<hex>` using the already-linked static `libcrypto.a` — **zero new Cargo dependencies**, preserving `--offline` builds!).
- Implement:
  - Base64 decoding of `Authorization: Basic ...` header.
  - Constant-time comparison (`CRYPTO_memcmp` from `libcrypto` or constant-time loop).
  - `401 Unauthorized` with `WWW-Authenticate: Basic realm="restic"` on missing/invalid credentials.
  - Fail closed: if `--no-auth` is *not* passed and `--auth-file` is missing/empty, refuse to start.

### 4.2 Supervised Service (`S70restic-rest`)
- Starts `rust-restic-rest` only when `/mnt/backup` is mounted (`mountpoint -q /mnt/backup`).
- Listens on `<wg0-ip>:8000` (or `0.0.0.0:8000` protected by `nftables`) with `--path /mnt/backup/restic-repo --auth-file /data/restic/auth --append-only --no-verify-upload --direct-io`.
- Wrap in a simple respawn supervisor loop (so an unexpected crash restarts cleanly without needing a full reboot, while rate-limiting rapid crashes).

### 4.3 Admin Prune & Integrity Check Workflow
- Keep port `:8000` strictly `--append-only` at all times so a compromised backup client can never delete or overwrite snapshots.
- Add `/usr/sbin/ix2-prune-server`:
  - Starts a temporary read-write `rust-restic-rest` bound strictly to `127.0.0.1:8001` (using the same `--auth-file` and `--path`, without `--append-only`).
  - Usage from your hub/admin machine (keeps heavy prune RAM/CPU on the hub, avoiding 256 MB OOM on the ix2-200):
    ```sh
    ssh -L 8001:127.0.0.1:8001 root@<ix2-wg-ip> /usr/sbin/ix2-prune-server
    # In another terminal on the hub:
    restic -r rest:http://user:pass@127.0.0.1:8001/ forget --prune --keep-daily 14 --keep-weekly 8 --keep-monthly 12
    restic -r rest:http://user:pass@127.0.0.1:8001/ check --read-data-subset=5%
    ```
  - Pressing `Ctrl-C` or closing SSH exits the temporary RW server immediately.

---

## Phase 5: Hardware Robustness — Thermal/Fan, SMART, LEDs & Buttons

### 5.1 LM63 Hardware Fan Profile + Lightweight Thermal Guard (`S48fancontrol`)
- **Verified on board**: `/sys/class/hwmon/hwmon0/` (`lm63`) exposes the full 8-point hardware PWM lookup table (`pwm1_auto_point1..8_{temp,pwm}`, `pwm1_auto_point_temp_hyst`, `pwm1_enable`, `temp1_input`, `temp2_input`, `temp2_crit`, `temp2_crit_alarm`). Note: no `fan1_input` tach attribute is exposed by default.
- **No active userspace PID loop needed**: At boot, `S48fancontrol` simply programs a monotonic 8-point temperature/PWM curve into `pwm1_auto_point1..8_*`, sets `pwm1_auto_point_temp_hyst` (4°C), sets `temp2_crit` (85°C), and switches `pwm1_enable=2` (autonomous hardware LUT mode). The LM63 chip then regulates fan speed entirely in hardware even if Linux hangs!
- **Lightweight thermal safety guard** (part of the periodic health check):
  - Checks `temp2_crit_alarm` and cached standby-safe HDD temp (since LM63 only measures board/SoC diode, not the SATA HDD).
  - If HDD temp ≥ 55°C, temporarily override fan to 100% (`pwm1_enable=1`, `pwm1=255`) until cooled, then restore `pwm1_enable=2`.
  - If SoC ≥ 80°C or HDD ≥ 60°C persists, log to `/data/last-thermal-shutdown`, sync, unmount `/mnt/backup`, and `poweroff` cleanly.

### 5.2 Standby-Safe SMART Monitoring (`/usr/sbin/ix2-smart-check`)
- Run via `crond`:
  - **Every 15 min**: run `smartctl -n standby -H -A -j /dev/disk/by-uuid/...` (or resolved SATA dev).
    - If exit code bit 2 is set (drive in standby): record `ix2_hdd_standby 1` and preserve the last known SMART attributes without waking the drive!
    - If awake: update cached SMART metrics (`smart_passed`, `reallocated_sectors`, `pending_sectors`, `uncorrectable_sectors`, `temperature_celsius`, `power_on_hours`, `udma_crc_errors`) in `/run/metrics/smart.prom`.
  - **Once daily (e.g. 04:00, right after nightly backup while disk is warm)** or weekly: schedule `smartctl -t short`, and monthly `smartctl -t long` (off-peak).

### 5.3 Front-Panel LEDs as Operational Status Indicators
Update `S45leds` + a lightweight status updater (part of the 60s health loop):
- **`status:white:power_led`**: `heartbeat` when healthy (existing behavior); fast blink during shutdown/upgrade.
- **`status:blue:backup_led`**: `netdev` trigger on **`wg0`** (blinks on actual WireGuard backup traffic instead of random LAN broadcast noise!).
- **`status:white:rebuild_led`**: ON/blink when WireGuard is disconnected (gives instant visual feedback at the remote site if WAN/VPN is down).
- **`status:red:health_led`**: OFF when all checks pass; ON/blink if any critical fault is active (storage unmounted, disk > 90% full, SMART failure, fan stalled, high temp, `rust-restic-rest` down).
- **5th SATA LED**: already driven in hardware by `sata_mv` (blinks on HDD I/O, off when idle/spun down).

### 5.4 Front-Panel GPIO Buttons (`S46buttons`)
- Small daemon listening on `/dev/input/event0` (`gpio-keys`):
  - **`KEY_POWER` (Power button)**: clean shutdown — stop `rust-restic-rest`, `sync`, `umount /mnt/backup`, `poweroff` (engages `gpio-poweroff` on gpio0 17).
  - **`KEY_COPY` (OTB / Backup button)**: force immediate `ix2-net-watchdog` reconnect + blink blue LED to acknowledge.
  - **`KEY_RESTART` (Reset button)**: ignore short accidental taps in Linux; holding during U-Boot boot continues to trigger existing `altbootcmd` HTTP recovery.

---

## Phase 6: Combined LAN Status Page (:80) & `node_exporter`-Compatible Prometheus Exporter (:9100)

### 6.1 Single Lightweight Rust Daemon (`/usr/sbin/ix2-statusd`, `S75statusd`)
- Built with the same offline `armv5te-unknown-linux-musleabi` Rust toolchain as `rust-restic-rest` (~0.5 MB binary, ~1–2 MB RAM).
- **Two listeners**:
  - **Port `80` (LAN + WG, read-only HTML status page `GET /`)**: Clean, mobile-friendly, zero-JS read-only status page for the host friend showing:
    - Hostname, uptime, active A/B boot slot & firmware version
    - `eth0` IPv4 & IPv6 addresses + link speed/carrier
    - WireGuard connection status (OK / Degraded + last handshake age)
    - Temperatures (LM63 board/SoC + HDD temp or "standby") and current fan PWM %
    - Storage status (mounted/unmounted, used/free space, SMART OK/FAIL)
    - `rust-restic-rest` service status (up/down)
  - **Port `9100` (`wg0` only via `nftables`, `GET /metrics`)**: Prometheus metrics using **standard `node_exporter` metric names** so existing Grafana Node Exporter dashboards work out of the box, plus `ix2_*` custom metrics:
    - Standard `node_*` metrics:
      - `node_boot_time_seconds`, `node_time_seconds`, `node_load1`, `node_load5`, `node_load15`
      - `node_cpu_seconds_total{cpu="0",mode=...}`
      - `node_memory_MemTotal_bytes`, `node_memory_MemFree_bytes`, `node_memory_MemAvailable_bytes`, `node_memory_Buffers_bytes`, `node_memory_Cached_bytes`
      - `node_filesystem_size_bytes`, `node_filesystem_free_bytes`, `node_filesystem_avail_bytes` (with `mountpoint`, `fstype`, `device` labels for `/mnt/backup` and `/data`)
      - `node_network_receive_bytes_total`, `node_network_transmit_bytes_total`, `node_network_receive_errs_total`, `node_network_transmit_errs_total`, `node_network_carrier` (`device="eth0|wg0"`)
      - `node_hwmon_temp_celsius{chip="lm63",sensor="temp1|temp2"}`, `node_hwmon_pwm{chip="lm63",sensor="pwm1"}`
    - Custom `ix2_*` metrics:
      - `ix2_boot_slot{slot="A|B"}`, `ix2_boot_attempts_left`
      - `ix2_wg_handshake_age_seconds`
      - `ix2_storage_mounted`, `ix2_hdd_standby`, `ix2_hdd_smart_passed`, `ix2_hdd_temp_celsius`, `ix2_hdd_reallocated_sectors`, `ix2_hdd_pending_sectors`, `ix2_hdd_uncorrectable_sectors`, `ix2_hdd_power_on_hours`
      - `ix2_restic_rest_up`

### 6.2 Hub Prometheus & Alertmanager Rules (Template in `docs/`)
- Provide ready-to-use `docs/prometheus-alerts.yml` for your hub:
  - `Ix2Offline` (`up == 0` for 10m) — acts as dead-man's switch
  - `Ix2StorageUnmounted` (`ix2_storage_mounted == 0` for 2m)
  - `Ix2DiskAlmostFull` (warning > 85%, critical > 95%)
  - `Ix2SmartFailure` (`ix2_hdd_smart_passed == 0` or `reallocated/pending/uncorrectable > 0`)
  - `Ix2ThermalWarning` (LM63 > 65°C or HDD > 50°C) & `Ix2FanFault` (`ix2_fan_fault == 1`)
  - `Ix2ResticDown` (`ix2_restic_rest_up == 0` for 2m)
  - `Ix2BootSlotDegraded` (`ix2_boot_attempts_left < 3` — alerts if an upgrade failed/rolled back)

---

## Phase 7: Production U-Boot, `ix2-200.arti.ee` OTA Auto-Updates & Verification

### 7.0 Production U-Boot `bootcmd` & USB A/B Hardening
- **Production NAND U-Boot env** (replacing the lab TFTP-first `bootcmd`):
  - `bootcmd=bootflow scan -lb; echo USB boot failed, trying HTTP recovery; run altbootcmd; sleep 5; reset`
  - `altbootcmd=setenv autoload no; if dhcp; then if wget ${scriptaddr} http://ix2-200.arti.ee/recovery/altboot.cmd.uimg; then source ${scriptaddr}; fi; fi`
  - Result: Normal boots go straight to USB A/B (no TFTP timeout). If the USB stick ever dies or your friend unplugs it, the box automatically DHCPs and boots `http://ix2-200.arti.ee/recovery/image.itb`. Holding the Reset button still forces `altbootcmd` even with a bad USB stick plugged in. Ending with `sleep 5; reset` ensures it retries automatically if the remote internet is temporarily out.
- **Make normal USB boots 100% read-only on FAT32**:
  - Add `UPGRADE_PENDING=1` set only by `ix2-upgrade`. In `usb-boot.cmd`, only decrement `BOOT_*_LEFT` and `fatwrite` when `UPGRADE_PENDING=1`; once `S95ix2-slot` confirms the new slot, it clears `UPGRADE_PENDING=0` and resets attempts to 3. Normal reboots/power cuts never write to FAT32.
  - Run `fsck.fat -a` in `S95ix2-slot` / `ix2-upgrade` before mounting `IX2BOOT` rw.

### 7.1 Structured `ix2-200.arti.ee` Bucket & Unattended Auto-Updater (`/usr/sbin/ix2-auto-update`)
- **S3 bucket layout (`s3.wut.ee:ix2-200.arti.ee`)**:
  - U-Boot recovery uses plain HTTP (`http://ix2-200.arti.ee/recovery/...`); Linux OTA updates use HTTPS (`https://ix2-200.arti.ee/prod/...`) with TLS certificate verification (`ca-certificates`) + SHA-256 verification. Normal FIT boot keeps fast CRC32 hashes in `image.its` (<1 s boot).
  ```text
  https://ix2-200.arti.ee/
  ├── recovery/
  │   ├── altboot.cmd.uimg          # Points to http://ix2-200.arti.ee/recovery/image.itb (U-Boot lwIP HTTP)
  │   ├── image.itb                 # Known-good recovery FIT (CRC32 FIT hashes)
  │   └── image.itb.sha256
  └── prod/
      ├── latest.txt                # VERSION=..., URL=..., SHA256=...
      └── ix2-200-<version>.itb     # Immutable versioned FIT image (CRC32 FIT hashes)
  ```
- **Auto-update cron (`/usr/sbin/ix2-auto-update`, runs daily with random jitter)**:
  1. Skip if `UPGRADE_PENDING=1` (never overwrite the known-good fallback slot while an upgrade is unconfirmed).
  2. Fetch `https://ix2-200.arti.ee/prod/latest.txt` over verified HTTPS.
  3. Compare `VERSION` with local `/etc/ix2-version`; exit if already up to date.
  4. **Check that no restic backup/prune is active**:
     - Verify `/mnt/backup/restic-repo/locks/` has no lock files (restic holds a lock for the entire duration of `backup`/`prune`/`check`).
     - Verify zero established TCP connections on `:8000` and `:8001` (`ss -Htn state established '( sport = :8000 or sport = :8001 )'`).
     - If busy, defer until the next check window.
  5. Download `ix2-200-<version>.itb` over HTTPS, verify `sha256sum` matches `latest.txt`, run `ix2-upgrade -s <file>` to flash the inactive USB slot and set `UPGRADE_PENDING=1`, cleanly stop services + unmount `/mnt/backup`, and `reboot`.

### 7.2 Pre-Deployment Provisioning Helper
- Add a documented provisioning guide (and optional helper script) to populate `/data/` before shipping the box:
  - Fetch initial keys from `https://arti.ee/keys` + add dev/backup keys
  - Generate/copy `wg0.conf`, `restic/auth`, `config.env`
  - Format SATA HDD as XFS with label `IX2DATA` (`mkfs.xfs -L IX2DATA`)
  - Install USB A/B image (`ix2-install`) and set production U-Boot `bootcmd`/`altbootcmd`

### 7.3 Hardware Verification Checklist (On Real ix2-200)
1. **AC power-recovery test**: Test via WiFi relay whether ix2-200 auto-boots on AC restore after (a) hard power cut and (b) clean `poweroff` (`gpio-poweroff`).
2. **Cold boot & firewall test**: Verify `nmap` from LAN sees only `:80` open on `eth0`; SSH (`:22`), restic (`:8000`), and Prometheus (`:9100`) work over `wg0` only.
3. **Auth & append-only test**: Verify unauthenticated requests return `401`; authenticated `restic backup` succeeds; `restic forget --prune` against `:8000` is rejected (`403`), while SSH-tunneled `:8001` prune succeeds.
4. **Power-loss & storage-missing test**: Pull power mid-idle and mid-backup -> verify XFS journal replays cleanly and `rust-restic-rest` resumes; boot with SATA disconnected -> verify `rust-restic-rest` does NOT start, red health LED turns on, and Prometheus reports `ix2_storage_mounted 0`.
5. **Spindown & SMART test**: Wait for HDD spindown, verify `smartctl -n standby` + Prometheus scrapes + `:80` page loads do NOT wake the drive.
6. **LM63 LUT & thermal test**: Verify `pwm1_enable=2` hardware fan ramp under load and HDD-temp override.
7. **Button test**: Short-press power button -> verify clean unmount + hardware poweroff; press OTB button -> verify WG reconnect.
8. **WG / DDNS resilience test**: Block hub UDP for 10 min, then unblock -> verify `wg0` recovers automatically without rebooting.
9. **A/B auto-update & USB-unplug recovery test**: Publish a newer version to `prod/latest.txt`, verify auto-updater skips while a restic lock exists and updates when idle; unplug USB stick and verify automatic HTTP boot from `ix2-200.arti.ee/recovery/`.

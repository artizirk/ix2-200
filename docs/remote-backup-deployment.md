# Remote Restic Backup Endpoint — Deployment & Operations Guide

This guide covers provisioning, deploying, monitoring, and maintaining the
Iomega StorCenter ix2-200 as a hardened remote restic backup appliance.

---

## 1. Building the Production Image

```sh
# 1. Build ARMv5 Rust daemons (offline, uses buildroot/output/host toolchain)
make -C rust-restic-rest build
make -C ix2-statusd build

# 2. Build production Buildroot FIT image (Linux 7.4 + xor_dio + stateless nftables)
make -C buildroot prod
```

Outputs land in `buildroot/output-prod/images/ix2-200/`:
- `image.itb` — single FIT image (zImage + DTB + slim initramfs, CRC32 hashes)
- `usb-boot.scr.uimg` — read-only-normal-boot USB A/B U-Boot script
- `SHA256SUMS`

---

## 2. Pre-Deployment Provisioning (`/data` on NAND UBIFS)

All persistent state lives on NAND `ubi0:data` mounted at `/data` (`noatime`).
Normal runtime writes zero bytes to NAND or USB.

### 2.1 SSH Keys (`https://arti.ee/keys` + extra dev/backup keys)
```sh
mkdir -p /data/ssh/authorized_keys.d
chmod 700 /data/ssh /data/ssh/authorized_keys.d
wget -O /data/ssh/authorized_keys https://arti.ee/keys
chmod 600 /data/ssh/authorized_keys

# Optional extra keys (e.g. dev laptop, backup automation):
# cp dev.pub /data/ssh/authorized_keys.d/10-dev.pub
# cp backup.pub /data/ssh/authorized_keys.d/20-backup.pub
```
On boot, `S10data` merges `/data/ssh/authorized_keys` and
`/data/ssh/authorized_keys.d/*.pub` into `/root/.ssh/authorized_keys` and
configures Dropbear with `-s -g` (key-only auth).

### 2.2 WireGuard Outbound Tunnel (`/data/wireguard/wg0.conf`)
```ini
[Interface]
PrivateKey = <ix2-private-key>
Address = 10.77.0.2/24
MTU = 1420

[Peer]
PublicKey = <hub-public-key>
Endpoint = hub.example.com:51820
AllowedIPs = 10.77.0.0/24
PersistentKeepalive = 60
```
```sh
chmod 600 /data/wireguard/wg0.conf
```

### 2.3 Restic HTTP Basic Auth (`/data/restic/auth`)
Supports `user:password` or `user:sha256:<64-hex>`:
```sh
# Plaintext or SHA-256 hashed password (recommended):
printf 'backup:sha256:%s\n' "$(printf '%s' 'STRONG_PASSWORD' | sha256sum | cut -d' ' -f1)" \
    > /data/restic/auth
chmod 600 /data/restic/auth
```

### 2.4 Deployment Config (`/data/config.env`)
```sh
IX2_HOSTNAME="ix2-remote-backup"
WG_HUB_PORT="51820"
BACKUP_LABEL="IX2DATA"
# Optional: pin by filesystem UUID instead of label
# BACKUP_UUID=""
HDD_SPINDOWN="180"       # 180 * 5s = 15 minutes idle spindown
RESTIC_USE_XOR_DIO="1"   # uses /dev/xor_dio when loaded, falls back to --direct-io
IX2_AUTO_UPDATE="1"      # daily HTTPS OTA check when restic is idle
IX2_OTA_URL="https://ix2-200.arti.ee/prod/latest.txt"
```

### 2.5 Format the Single SATA Backup HDD (XFS)
Use XFS with the minimum AG count (`agcount=ceil(disk_TiB)`, max 1 TiB per AG —
so `agcount=2` for 2 TB, `4` for 4 TB), internal log in AG 0 (`-l agnum=0`)
beside `repo/.tmp/`, and `reflink=0,rmapbt=0` (benchmarked at 83.3 MiB/s backup
and 94–96 MiB/s cold restore on a 2 TB WD Red):
```sh
# Identify the SATA disk (NOT the USB boot stick!):
lsblk -o NAME,SIZE,TRAN,MODEL
mkfs.xfs -f -d agcount=2 -l agnum=0 -m reflink=0,rmapbt=0 -L IX2DATA /dev/sdX1
/etc/init.d/S20storage start
```

### 2.6 Install USB A/B Boot Drive
```sh
ix2-install -y -d /dev/sdY -s /path/to/image.itb
```

---

## 3. Production NAND U-Boot Environment

Switch `bootcmd` from lab TFTP-first to production USB-first with automatic
HTTP recovery if the USB stick fails or is unplugged:

```sh
fw_setenv altbootcmd 'setenv autoload no; if dhcp; then if wget ${scriptaddr} http://ix2-200.arti.ee/recovery/altboot.cmd.uimg; then source ${scriptaddr}; fi; fi'
fw_setenv bootcmd 'bootflow scan -lb; echo USB boot failed, trying HTTP recovery; run altbootcmd; sleep 5; reset'
```

- **Normal boot**: boots USB A/B immediately (100% read-only on FAT32 unless `UPGRADE_PENDING=1`).
- **Dead/unplugged USB**: automatically DHCPs and boots `http://ix2-200.arti.ee/recovery/image.itb`.
- **Reset button held during power-on**: skips USB and runs `altbootcmd` immediately.

---

## 4. Restic Backup & Admin Prune Workflow

### Backup Clients (Append-Only on `wg0:8000`)
```sh
RESTIC_PASSWORD=... restic -r rest:http://backup:STRONG_PASSWORD@10.77.0.2:8000/ init
RESTIC_PASSWORD=... restic -r rest:http://backup:STRONG_PASSWORD@10.77.0.2:8000/ backup --pack-size 64 /srv/data
```
Port `8000` is strictly `--append-only`: clients cannot delete or modify snapshots.

### Admin SSH over WireGuard VPN
The production board is always reachable over the WireGuard VPN at
`172.20.1.151` (SSH as `root`, key-only). Use this address for administration
(including OTA triggers) instead of relying on its remote LAN IP:
```sh
ssh root@172.20.1.151
```

### Admin Prune & Integrity Check (Temporary SSH-Tunneled RW on `127.0.0.1:8001`)
Run from the hub/admin machine (keeps heavy prune RAM usage off the 256 MB ix2-200):
```sh
# Terminal 1: open temporary localhost-only RW endpoint
ssh -L 8001:127.0.0.1:8001 root@172.20.1.151 /usr/sbin/ix2-prune-server

# Terminal 2: prune and verify
RESTIC_PASSWORD=... restic -r rest:http://backup:STRONG_PASSWORD@127.0.0.1:8001/ \
    forget --prune --keep-daily 14 --keep-weekly 8 --keep-monthly 12
RESTIC_PASSWORD=... restic -r rest:http://backup:STRONG_PASSWORD@127.0.0.1:8001/ \
    check --read-data-subset=5%
```
Close Terminal 1 (Ctrl-C) when finished to shut down the RW listener immediately.

---

## 5. Publishing OTA Releases (`ix2-200.arti.ee`)

```sh
# Publish production release (updates prod/latest.txt over HTTPS):
./scripts/publish-release.sh buildroot/output-prod/images/ix2-200/image.itb

# Also update recovery/ (altboot.cmd.uimg + recovery/image.itb):
./scripts/publish-release.sh --recovery buildroot/output-prod/images/ix2-200/image.itb
```

The NAS checks `https://ix2-200.arti.ee/prod/latest.txt` daily at 05:00 (+ random
jitter), verifies SHA-256, skips if any restic lock or `:8000`/`:8001` connection
is active, flashes the inactive USB slot, sets `UPGRADE_PENDING=1`, and reboots.

To trigger an immediate OTA check/update over the WireGuard VPN:
```sh
ssh root@172.20.1.151 /usr/sbin/ix2-auto-update --now
```

---

## 6. Host Site Quick Reference ("Friend Recovery Card")

- **Admin SSH**: `ssh root@172.20.1.151` over the WireGuard VPN (key-only).
- **Status page**: Open `http://<nas-lan-ip>/` in a browser for read-only status
  (IPv4/IPv6, WireGuard connection, temperatures, fan PWM, disk space & SMART).
- **Front LEDs**:
  - **White Power**: slow heartbeat = normal running
  - **Blue Backup**: blinks on WireGuard backup traffic
  - **White Rebuild**: ON = WireGuard tunnel disconnected
  - **Red Health**: ON = fault (storage unmounted, disk >90%, SMART fail, or thermal alarm)
  - **Blue HDD**: blinks on SATA disk activity, OFF when spun down
- **Front Buttons**:
  - **Power button**: clean shutdown (unmounts HDD and powers off)
  - **OTB / Backup button**: forces immediate WireGuard reconnect
  - **Reset button (hold while powering on)** or **unplugging USB stick**: boots
    online recovery from `ix2-200.arti.ee/recovery/`.

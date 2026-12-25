#!/bin/sh
#
# Post-build cleanup for the ix2-200 rootfs.
#
# Dropbear is the SSH server. OpenSSH is selected only for its
# /usr/libexec/sftp-server helper, which Dropbear invokes for the "sftp"
# subsystem. Remove OpenSSH's own sshd, init script, and configuration so
# they cannot conflict with Dropbear or bloat the initramfs.
#

set -eu

TARGET_DIR="${1:?usage: $0 <target-dir>}"
BOARD_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"

if [ -n "${HOST_DIR:-}" ] && [ -x "$HOST_DIR/bin/mkimage" ]; then
	MKIMAGE="$HOST_DIR/bin/mkimage"
else
	MKIMAGE="$(command -v mkimage)"
fi
MKIMAGE="${MKIMAGE:?mkimage not found}"

# Embed the USB A/B boot script so ix2-install/ix2-upgrade can write it to
# the IX2BOOT partition without needing mkimage on the target.
mkdir -p "$TARGET_DIR/usr/lib/ix2-200"
"$MKIMAGE" -A arm -O linux -T script -C none \
	-n "ix2-200 USB A/B boot script" \
	-d "$BOARD_DIR/usb-boot.cmd" \
	"$TARGET_DIR/usr/lib/ix2-200/boot.scr.uimg"

# Install ARMv5 Rust daemons if built in the repo.
REPO_ROOT="$(CDPATH= cd -- "$BOARD_DIR/../../.." && pwd)"
for bin_path in \
	"$REPO_ROOT/rust-restic-rest/target/armv5te-unknown-linux-musleabi/release/rust-restic-rest" \
	"$REPO_ROOT/ix2-statusd/target/armv5te-unknown-linux-musleabi/release/ix2-statusd"; do
	if [ -x "$bin_path" ]; then
		install -m 0755 "$bin_path" "$TARGET_DIR/usr/sbin/$(basename "$bin_path")"
	fi
done

# Stamp firmware version for OTA auto-update & status page.
GIT_SHA="$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
printf '%s-%s\n' "$(date -u +%Y%m%d.%H%M)" "$GIT_SHA" > "$TARGET_DIR/etc/ix2-version"

# Ensure init scripts and helper binaries in overlay are executable.
chmod 0755 "$TARGET_DIR/etc/init.d"/S* 2>/dev/null || true
chmod 0755 "$TARGET_DIR/usr/sbin"/ix2-* 2>/dev/null || true

# If root password was left empty (prod image), lock /etc/shadow so password
# auth is completely disabled (SSH key-only).
if [ -f "$TARGET_DIR/etc/shadow" ] && grep -q '^root::' "$TARGET_DIR/etc/shadow"; then
	sed -i 's/^root::/root:!:/' "$TARGET_DIR/etc/shadow"
fi

# If dhcpcd is installed (prod image), let S41dhcpcd own eth0 exclusively
# (IPv4 + IPv6 SLAAC/RDNSS/DHCPv6) so S40network never starts udhcpc too.
if [ -x "$TARGET_DIR/sbin/dhcpcd" ] || [ -x "$TARGET_DIR/usr/sbin/dhcpcd" ]; then
	cat > "$TARGET_DIR/etc/network/interfaces" <<'EOF'
# Managed by dhcpcd (S41dhcpcd) for dual-stack and IPv6-only RDNSS support.
auto lo
iface lo inet loopback
EOF
fi

rm -f "$TARGET_DIR/etc/init.d/S50sshd" \
	"$TARGET_DIR/etc/init.d/S50crond" \
	"$TARGET_DIR/etc/init.d/S35nftables" \
	"$TARGET_DIR/etc/init.d/S15watchdog" \
	"$TARGET_DIR/etc/init.d/S25ix2-slot" \
	"$TARGET_DIR/etc/mdns.d/ssh.service" \
	"$TARGET_DIR/usr/sbin/sshd" \
	"$TARGET_DIR/usr/libexec/sshd-session" \
	"$TARGET_DIR/usr/libexec/sshd-auth"
rm -rf "$TARGET_DIR/etc/ssh"

# Dropbear's SFTPSERVER_PATH is /usr/libexec/sftp-server.
if [ ! -x "$TARGET_DIR/usr/libexec/sftp-server" ]; then
	echo "post-build: missing OpenSSH sftp-server helper" >&2
	exit 1
fi

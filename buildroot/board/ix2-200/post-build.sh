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

rm -f "$TARGET_DIR/etc/init.d/S50sshd" \
	"$TARGET_DIR/etc/init.d/S15watchdog" \
	"$TARGET_DIR/etc/init.d/S25ix2-slot" \
	"$TARGET_DIR/usr/sbin/sshd" \
	"$TARGET_DIR/usr/libexec/sshd-session" \
	"$TARGET_DIR/usr/libexec/sshd-auth"
rm -rf "$TARGET_DIR/etc/ssh"

# Dropbear's SFTPSERVER_PATH is /usr/libexec/sftp-server.
if [ ! -x "$TARGET_DIR/usr/libexec/sftp-server" ]; then
	echo "post-build: missing OpenSSH sftp-server helper" >&2
	exit 1
fi

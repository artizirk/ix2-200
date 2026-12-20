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

rm -f "$TARGET_DIR/etc/init.d/S50sshd" \
	"$TARGET_DIR/usr/sbin/sshd" \
	"$TARGET_DIR/usr/libexec/sshd-session" \
	"$TARGET_DIR/usr/libexec/sshd-auth"
rm -rf "$TARGET_DIR/etc/ssh"

# Dropbear's SFTPSERVER_PATH is /usr/libexec/sftp-server.
if [ ! -x "$TARGET_DIR/usr/libexec/sftp-server" ]; then
	echo "post-build: missing OpenSSH sftp-server helper" >&2
	exit 1
fi

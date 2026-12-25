#!/bin/sh
# Shared helpers for the ix2-200 USB A/B boot state.
#
# The boot state is a tiny text environment file (ix2-env.txt) on the
# IX2BOOT FAT partition. U-Boot imports/exports it with env import/export,
# and Linux updates it from init/upgrade scripts. It is never stored in the
# NAND U-Boot environment.

IX2_ENV_FILE="ix2-env.txt"
IX2_ENV_NEW="ix2-env.new"

ix2_find_part() {
	part="$(blkid -c /dev/null -L IX2BOOT 2>/dev/null | head -n 1)"
	if [ -n "$part" ] && [ -b "$part" ]; then
		printf '%s\n' "$part"
		return 0
	fi
	return 1
}

# USB storage is often still being probed when init scripts start.
ix2_wait_part() {
	tries="${1:-40}"
	i=0
	while [ "$i" -lt "$tries" ]; do
		if part="$(ix2_find_part)"; then
			printf '%s\n' "$part"
			return 0
		fi
		sleep 0.25
		i=$((i + 1))
	done
	return 1
}

ix2_mount_part() {
	part="$1"
	mnt="$2"
	mode="${3:-rw}"
	mkdir -p "$mnt"
	if [ "$mode" = "rw" ] && [ -x /sbin/fsck.fat ]; then
		/sbin/fsck.fat -a "$part" >/dev/null 2>&1 || true
	fi
	mount -t vfat -o "${mode},umask=0022" "$part" "$mnt"
}

ix2_umount() {
	mnt="$1"
	[ -n "$mnt" ] || return 0
	sync
	umount "$mnt" 2>/dev/null || true
}

ix2_read_state() {
	mnt="$1"
	f="$mnt/$IX2_ENV_FILE"
	[ -s "$f" ] || f="$mnt/$IX2_ENV_NEW"
	[ -s "$f" ] || return 1

	content="$(tr -d '\000\r' < "$f")"
	BOOT_ORDER="$(printf '%s\n' "$content" | sed -n 's/^BOOT_ORDER=//p' | head -n 1)"
	BOOT_A_LEFT="$(printf '%s\n' "$content" | sed -n 's/^BOOT_A_LEFT=//p' | head -n 1)"
	BOOT_B_LEFT="$(printf '%s\n' "$content" | sed -n 's/^BOOT_B_LEFT=//p' | head -n 1)"
	UPGRADE_PENDING="$(printf '%s\n' "$content" | sed -n 's/^UPGRADE_PENDING=//p' | head -n 1)"

	[ -n "$BOOT_ORDER" ] || BOOT_ORDER="A B"
	[ -n "$BOOT_A_LEFT" ] || BOOT_A_LEFT=3
	[ -n "$BOOT_B_LEFT" ] || BOOT_B_LEFT=3
	[ -n "$UPGRADE_PENDING" ] || UPGRADE_PENDING=0
	return 0
}

ix2_write_state() {
	mnt="$1"
	new="$mnt/$IX2_ENV_NEW"
	final="$mnt/$IX2_ENV_FILE"

	[ -n "$BOOT_ORDER" ] || BOOT_ORDER="A B"
	[ -n "$BOOT_A_LEFT" ] || BOOT_A_LEFT=3
	[ -n "$BOOT_B_LEFT" ] || BOOT_B_LEFT=3
	[ -n "$UPGRADE_PENDING" ] || UPGRADE_PENDING=0

	printf 'BOOT_ORDER=%s\nBOOT_A_LEFT=%s\nBOOT_B_LEFT=%s\nUPGRADE_PENDING=%s\n' \
		"$BOOT_ORDER" "$BOOT_A_LEFT" "$BOOT_B_LEFT" "$UPGRADE_PENDING" > "$new" || return 1
	sync
	mv "$new" "$final" || return 1
	sync
	return 0
}

ix2_fetch_image() {
	src="$1"
	dst="$2"

	rm -f "$dst" || return 1
	case "$src" in
	http://*|https://*)
		attempt=0
		while [ "$attempt" -lt 5 ]; do
			if wget -T 30 -O "$dst" "$src"; then
				break
			fi
			rm -f "$dst"
			attempt=$((attempt + 1))
			[ "$attempt" -lt 5 ] && sleep 2
		done
		[ -s "$dst" ] || return 1
		;;
	*)
		[ -f "$src" ] || {
			echo "error: source file not found: $src" >&2
			return 1
		}
		cp "$src" "$dst" || return 1
		;;
	esac

	[ -s "$dst" ] || {
		echo "error: downloaded image is empty" >&2
		return 1
	}
	magic="$(od -An -tx1 -N4 "$dst" | tr -d ' \n')"
	if [ "$magic" != "d00dfeed" ]; then
		echo "error: $src is not a FIT image (magic '$magic')" >&2
		rm -f "$dst"
		return 1
	fi
	size="$(wc -c < "$dst" | tr -d ' ')"
	total_hex="$(od -An -tx1 -j4 -N4 "$dst" | tr -d ' \n' | sed 's/^0*//')"
	[ -n "$total_hex" ] || total_hex=0
	size_hex="$(printf '%x' "$size")"
	if [ "$total_hex" != "$size_hex" ]; then
		echo "error: $src is truncated or has trailing data (FDT size 0x$total_hex, file size 0x$size_hex)" >&2
		rm -f "$dst"
		return 1
	fi
	return 0
}

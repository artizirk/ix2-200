#!/bin/sh
#
# Build a FIT image from an ARM zImage, DTB, and gzip-compressed initramfs.
# Usage: make-fit.sh <zImage> <dtb> <initrd> <output.itb>
#
set -eu

if [ "$#" -ne 4 ]; then
	echo "usage: $0 <zImage> <dtb> <initrd> <output.itb>" >&2
	exit 1
fi

BOARD_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
ZIMAGE="$1"
DTB="$2"
INITRD="$3"
OUTPUT="$4"

for file in "$ZIMAGE" "$DTB" "$INITRD" "$BOARD_DIR/image.its"; do
	if [ ! -f "$file" ]; then
		echo "make-fit: missing input: $file" >&2
		exit 1
	fi
done

if [ -z "${MKIMAGE:-}" ]; then
	if [ -n "${HOST_DIR:-}" ] && [ -x "$HOST_DIR/bin/mkimage" ]; then
		MKIMAGE="$HOST_DIR/bin/mkimage"
	else
		MKIMAGE="$(command -v mkimage)"
	fi
fi
MKIMAGE="${MKIMAGE:?mkimage not found}"

abspath() {
	case "$1" in
	/*) printf '%s\n' "$1" ;;
	*) printf '%s/%s\n' "$(pwd)" "$1" ;;
	esac
}

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

# image.its refers to its inputs by name, relative to the .its file.
ln -s "$(abspath "$ZIMAGE")" "$STAGE/zImage"
ln -s "$(abspath "$DTB")" "$STAGE/kirkwood-iomega_ix2_200.dtb"
ln -s "$(abspath "$INITRD")" "$STAGE/rootfs.cpio.gz"
cp "$BOARD_DIR/image.its" "$STAGE/image.its"

"$MKIMAGE" -f "$STAGE/image.its" "$OUTPUT"

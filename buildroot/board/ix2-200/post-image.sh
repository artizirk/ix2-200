#!/bin/sh
#
# Package the ARM zImage, DTB, and initramfs as a single FIT image and
# collect the ix2-200 boot files into a single directory so it can be
# served directly by bootserver.sh (or copied to a USB stick).
#
set -eu

BINARIES_DIR="${1:?usage: $0 <binaries-dir>}"
BOARD_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
OUT_DIR="$BINARIES_DIR/ix2-200"

ZIMAGE="$BINARIES_DIR/zImage"
DTB="$BINARIES_DIR/kirkwood-iomega_ix2_200.dtb"
INITRD="$BINARIES_DIR/rootfs.cpio.gz"

for file in "$ZIMAGE" "$DTB" "$INITRD"; do
	if [ ! -f "$file" ]; then
		echo "post-image: missing expected image: $file" >&2
		exit 1
	fi
done

if [ -n "${HOST_DIR:-}" ] && [ -x "$HOST_DIR/bin/mkimage" ]; then
	MKIMAGE="$HOST_DIR/bin/mkimage"
else
	MKIMAGE="$(command -v mkimage)"
fi
MKIMAGE="${MKIMAGE:?mkimage not found}"

mkdir -p "$OUT_DIR"

MKIMAGE="$MKIMAGE" "$BOARD_DIR/make-fit.sh" \
	"$ZIMAGE" "$DTB" "$INITRD" "$OUT_DIR/image.itb"

"$MKIMAGE" -A arm -O linux -T script -C none -n "ix2-200 boot script" \
	-d "$BOARD_DIR/boot.cmd" "$OUT_DIR/boot.scr.uimg"

"$MKIMAGE" -A arm -O linux -T script -C none -n "ix2-200 USB A/B boot script" \
	-d "$BOARD_DIR/usb-boot.cmd" "$OUT_DIR/usb-boot.scr.uimg"

(
	cd "$OUT_DIR"
	sha256sum image.itb boot.scr.uimg usb-boot.scr.uimg > SHA256SUMS
	ls -lh image.itb boot.scr.uimg usb-boot.scr.uimg SHA256SUMS
)

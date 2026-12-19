#!/bin/sh
#
# Append the DTB to the ARM zImage, wrap it as a U-Boot uImage, and
# collect the ix2-200 boot files into a single directory so it can be
# served directly by bootserver.sh (or copied to a USB stick).
#
set -eu

BINARIES_DIR="${1:?usage: $0 <binaries-dir>}"
BOARD_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
OUT_DIR="$BINARIES_DIR/ix2-200"

ZIMAGE="$BINARIES_DIR/zImage"
DTB="$BINARIES_DIR/kirkwood-iomega_ix2_200.dtb"
INITRD="$BINARIES_DIR/rootfs.cpio.uboot"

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

cat "$ZIMAGE" "$DTB" > "$OUT_DIR/zImage.ix2-200"
"$MKIMAGE" -A arm -O linux -T kernel -C none \
	-a 0x00008000 -e 0x00008000 -n "Linux ix2-200" \
	-d "$OUT_DIR/zImage.ix2-200" "$OUT_DIR/uImage"
rm -f "$OUT_DIR/zImage.ix2-200"

cp -f "$INITRD" "$OUT_DIR/uInitrd"

"$MKIMAGE" -A arm -O linux -T script -C none -n "ix2-200 boot script" \
	-d "$BOARD_DIR/boot.cmd" "$OUT_DIR/boot.scr.uimg"

(
	cd "$OUT_DIR"
	sha256sum uImage uInitrd boot.scr.uimg > SHA256SUMS
	ls -lh uImage uInitrd boot.scr.uimg SHA256SUMS
)

#!/bin/sh
#
# Publish a production FIT image to s3.wut.ee:ix2-200.arti.ee/prod/
# (and optionally update recovery/).
#
# Usage:
#   ./scripts/publish-release.sh [--recovery] <path/to/image.itb> [version]
#

set -eu

REMOTE="s3.wut.ee:ix2-200.arti.ee"
BASE_HTTPS="https://ix2-200.arti.ee"
UPDATE_RECOVERY=0

if [ "${1:-}" = "--recovery" ]; then
	UPDATE_RECOVERY=1
	shift
fi

IMAGE="${1:?usage: $0 [--recovery] <path/to/image.itb> [version]}"
[ -f "$IMAGE" ] || { echo "error: image not found: $IMAGE" >&2; exit 1; }

REPO_ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
VERSION="${2:-$(date -u +%Y%m%d.%H%M)-$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)}"
SHA256="$(sha256sum "$IMAGE" | cut -d' ' -f1)"
OBJ_NAME="ix2-200-${VERSION}.itb"

echo "Publishing version $VERSION ($SHA256)..."
rclone copyto "$IMAGE" "${REMOTE}/prod/${OBJ_NAME}"

tmp_manifest="$(mktemp)"
trap 'rm -f "$tmp_manifest"' EXIT
cat > "$tmp_manifest" <<EOF
VERSION=${VERSION}
URL=${BASE_HTTPS}/prod/${OBJ_NAME}
SHA256=${SHA256}
EOF

rclone copyto "$tmp_manifest" "${REMOTE}/prod/latest.txt"
echo "Published ${BASE_HTTPS}/prod/latest.txt -> ${OBJ_NAME}"

if [ "$UPDATE_RECOVERY" = "1" ]; then
	MKIMAGE="${REPO_ROOT}/buildroot/output-prod/host/bin/mkimage"
	[ -x "$MKIMAGE" ] || MKIMAGE="${REPO_ROOT}/buildroot/output/host/bin/mkimage"
	[ -x "$MKIMAGE" ] || MKIMAGE="$(command -v mkimage)"

	tmp_uimg="$(mktemp)"
	tmp_sha="$(mktemp)"
	"$MKIMAGE" -A arm -O linux -T script -C none \
		-n "ix2-200 recovery boot" \
		-d "${REPO_ROOT}/altboot-recovery.cmd" "$tmp_uimg"
	printf '%s  image.itb\n' "$SHA256" > "$tmp_sha"

	rclone copyto "$tmp_uimg" "${REMOTE}/recovery/altboot.cmd.uimg"
	rclone copyto "$IMAGE" "${REMOTE}/recovery/image.itb"
	rclone copyto "$tmp_sha" "${REMOTE}/recovery/image.itb.sha256"
	rm -f "$tmp_uimg" "$tmp_sha"
	echo "Updated ${BASE_HTTPS}/recovery/ (altboot.cmd.uimg + image.itb)"
fi

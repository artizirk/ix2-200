echo "ix2-200 HTTP recovery boot (ix2-200.arti.ee/recovery)"
setenv loadaddr 0x08000000
setenv bootargs console=ttyS0,115200n8
if wget ${loadaddr} http://ix2-200.arti.ee/recovery/image.itb; then
	bootm ${loadaddr}
else
	echo "HTTP recovery image download failed"
fi

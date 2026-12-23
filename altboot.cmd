echo "ix2-200 altboot: loading Buildroot image via HTTP"
setenv loadaddr 0x08000000
setenv bootargs console=ttyS0,115200n8
if wget ${loadaddr} http://ix2-200.arti.ee/image.itb; then
	echo "HTTP download complete"
	led status:blue:backup_led on
	sleep 0.15
	led status:blue:backup_led off
	sleep 0.15
	led status:blue:backup_led on
	sleep 0.15
	led status:blue:backup_led off
	bootm ${loadaddr}
fi
echo "HTTP boot failed"
led status:red:health_led on

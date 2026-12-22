echo "Loading ix2-200 Buildroot debug image over network"
setenv loadaddr 0x08000000
setenv bootargs console=ttyS0,115200n8
if test -z "${serverip}"; then
	dhcp
fi
if tftpboot ${loadaddr} image.itb; then
	echo "TFTP download complete"
	led status:blue:backup_led on
	sleep 0.15
	led status:blue:backup_led off
	sleep 0.15
	led status:blue:backup_led on
	sleep 0.15
	led status:blue:backup_led off
	bootm ${loadaddr}
fi
echo "TFTP boot failed"
led status:red:health_led on

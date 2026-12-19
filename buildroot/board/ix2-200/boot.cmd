echo "Loading ix2-200 Buildroot debug image over network"
setenv loadaddr 0x00800000
setenv initrdaddr 0x01A00000
setenv bootargs console=ttyS0,115200n8
if test -z "${serverip}"; then
	dhcp
fi
if tftpboot ${loadaddr} uImage; then
	if tftpboot ${initrdaddr} uInitrd; then
		echo "TFTP downloads complete"
		led status:blue:backup_led on
		sleep 0.15
		led status:blue:backup_led off
		sleep 0.15
		led status:blue:backup_led on
		sleep 0.15
		led status:blue:backup_led off
		bootm ${loadaddr} ${initrdaddr}
	fi
fi
echo "TFTP boot failed"
led status:red:health_led on

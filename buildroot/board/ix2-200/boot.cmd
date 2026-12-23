echo "Loading ix2-200 Buildroot debug image over network"
setenv loadaddr 0x08000000
if test -z "${bootargs}"; then
	setenv bootargs console=ttyS0,115200n8
fi
setenv ix2_net_bootargs "${bootargs}"
if test -z "${scriptaddr}"; then
	setenv scriptaddr 0x01b00000
fi

# Prefer an installed USB A/B boot drive, but never write the NAND env.
# The USB boot script keeps its A/B state in ix2-env.txt on the USB drive.
if test -z "${ix2_skip_usb}"; then
	setenv ix2_usb_scriptaddr 0x01b80000
	setenv devtype "usb"
	setenv devnum "0"
	setenv distro_bootpart "1"
	if usb start; then
		setenv ix2_usb_started 1
		if fatload ${devtype} ${devnum}:${distro_bootpart} ${ix2_usb_scriptaddr} boot.scr.uimg; then
			echo "Booting ix2-200 A/B image from USB"
			source ${ix2_usb_scriptaddr}
			setenv bootargs "${ix2_net_bootargs}"
		fi
	fi
fi

setenv bootargs "${ix2_net_bootargs}"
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

echo "ix2-200 USB A/B boot"
setenv loadaddr 0x08000000
setenv ix2_env_addr 0x01c00000
if test -z "${bootargs}"; then
	setenv ix2_bootargs "console=ttyS0,115200n8"
else
	setenv ix2_bootargs "${bootargs}"
fi

# Bootflow sets devtype/devnum/distro_bootpart for the device holding this
# script; fall back to the first USB partition when run from boot.cmd.
if test -z "${devtype}"; then
	setenv devtype "usb"
fi
if test -z "${devnum}"; then
	setenv devnum "0"
fi
if test -z "${distro_bootpart}"; then
	setenv distro_bootpart "1"
fi

# Defaults if ix2-env.txt is missing or incomplete. The A/B state lives on
# the USB filesystem and is imported/exported with U-Boot's env commands;
# this script never writes the NAND environment.
setenv BOOT_ORDER "A B"
setenv BOOT_A_LEFT 3
setenv BOOT_B_LEFT 3
setenv UPGRADE_PENDING 0

if test -z "${ix2_usb_started}"; then
	usb start
	setenv ix2_usb_started 1
fi

if fatload ${devtype} ${devnum}:${distro_bootpart} ${ix2_env_addr} ix2-env.txt; then
	if test -n "${filesize}" && test "${filesize}" != "0"; then
		echo "Loaded ix2-200 A/B state from USB"
		env import -t -r ${ix2_env_addr} ${filesize} BOOT_ORDER BOOT_A_LEFT BOOT_B_LEFT UPGRADE_PENDING
	fi
else
	if fatload ${devtype} ${devnum}:${distro_bootpart} ${ix2_env_addr} ix2-env.new; then
		if test -n "${filesize}" && test "${filesize}" != "0"; then
			echo "Loaded ix2-200 A/B state from USB (new)"
			env import -t -r ${ix2_env_addr} ${filesize} BOOT_ORDER BOOT_A_LEFT BOOT_B_LEFT UPGRADE_PENDING
		fi
	else
		echo "No ix2-env.txt on USB; using defaults"
	fi
fi

if test -z "${BOOT_ORDER}"; then
	setenv BOOT_ORDER "A B"
fi
if test -z "${BOOT_A_LEFT}"; then
	setenv BOOT_A_LEFT 3
fi
if test -z "${BOOT_B_LEFT}"; then
	setenv BOOT_B_LEFT 3
fi
if test -z "${UPGRADE_PENDING}"; then
	setenv UPGRADE_PENDING 0
fi
echo "A/B boot order: ${BOOT_ORDER} (A=${BOOT_A_LEFT}, B=${BOOT_B_LEFT}, pending=${UPGRADE_PENDING})"

for slot in ${BOOT_ORDER}; do
	setenv ix2_image ""
	setenv ix2_left 0
	if test "${slot}" = "A"; then
		setenv ix2_image "image-a.itb"
		setenv ix2_left ${BOOT_A_LEFT}
	fi
	if test "${slot}" = "B"; then
		setenv ix2_image "image-b.itb"
		setenv ix2_left ${BOOT_B_LEFT}
	fi

	if test -n "${ix2_image}"; then
		if test "${ix2_left}" -gt 0; then
			# Only write FAT32 during an unconfirmed upgrade (UPGRADE_PENDING=1);
			# normal boots stay 100% read-only on USB to avoid FAT wear/corruption.
			if test "${UPGRADE_PENDING}" = "1"; then
				setexpr ix2_left ${ix2_left} - 1
				if test "${slot}" = "A"; then
					setenv BOOT_A_LEFT ${ix2_left}
				else
					setenv BOOT_B_LEFT ${ix2_left}
				fi

				env export -t ${ix2_env_addr} BOOT_ORDER BOOT_A_LEFT BOOT_B_LEFT UPGRADE_PENDING
				if fatwrite ${devtype} ${devnum}:${distro_bootpart} ${ix2_env_addr} ix2-env.new ${filesize}; then
					if mv ${devtype} ${devnum}:${distro_bootpart} ix2-env.new ix2-env.txt; then
						echo "Saved A/B state to USB"
					else
						echo "Warning: failed to rename ix2-env.new"
					fi
				else
					echo "Warning: failed to write ix2-env.new"
				fi
			fi

			echo "Trying USB slot ${slot} (${ix2_left} attempts left)"
			if fatload ${devtype} ${devnum}:${distro_bootpart} ${loadaddr} ${ix2_image}; then
				setenv bootargs "${ix2_bootargs} ix2.boot=usb ix2.slot=${slot}"
				bootm ${loadaddr}
			else
				echo "Failed to load ${ix2_image}"
			fi
		else
			echo "Skipping USB slot ${slot}: no attempts left"
		fi
	fi
done

echo "No bootable USB slot found"

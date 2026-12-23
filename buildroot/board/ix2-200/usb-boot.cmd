echo "ix2-200 USB A/B boot"
setenv loadaddr 0x08000000
setenv ix2_env_addr 0x01c00000
setenv ix2_bootargs "console=ttyS0,115200n8"

# Defaults if ix2-env.txt is missing or incomplete. The A/B state lives on
# the USB filesystem and is imported/exported with U-Boot's env commands;
# this script never writes the NAND environment.
setenv BOOT_ORDER "A B"
setenv BOOT_A_LEFT 3
setenv BOOT_B_LEFT 3

if test -z "${ix2_usb_started}"; then
	usb start
	setenv ix2_usb_started 1
fi

if fatload usb 0:1 ${ix2_env_addr} ix2-env.txt; then
	echo "Loaded ix2-200 A/B state from USB"
	env import -t ${ix2_env_addr} ${filesize} BOOT_ORDER BOOT_A_LEFT BOOT_B_LEFT
else
	if fatload usb 0:1 ${ix2_env_addr} ix2-env.new; then
		echo "Loaded ix2-200 A/B state from USB (new)"
		env import -t ${ix2_env_addr} ${filesize} BOOT_ORDER BOOT_A_LEFT BOOT_B_LEFT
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
echo "A/B boot order: ${BOOT_ORDER} (A=${BOOT_A_LEFT}, B=${BOOT_B_LEFT})"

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
			setexpr ix2_left ${ix2_left} - 1
			if test "${slot}" = "A"; then
				setenv BOOT_A_LEFT ${ix2_left}
			else
				setenv BOOT_B_LEFT ${ix2_left}
			fi

			# Persist the decremented boot attempt count on USB.
			env export -t ${ix2_env_addr} BOOT_ORDER BOOT_A_LEFT BOOT_B_LEFT
			if fatwrite usb 0:1 ${ix2_env_addr} ix2-env.new ${filesize}; then
				fatrm usb 0:1 ix2-env.txt
				mv usb 0:1 ix2-env.new ix2-env.txt
			fi

			echo "Trying USB slot ${slot} (${ix2_left} attempts left)"
			if fatload usb 0:1 ${loadaddr} ${ix2_image}; then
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

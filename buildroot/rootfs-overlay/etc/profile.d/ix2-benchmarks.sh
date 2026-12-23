if [ -t 1 ]; then
	cat <<'EOF'
ix2-200 debug/benchmark system (root/root, serial console is autologin)

  CPU:     stress-ng, lscpu, procps-ng (top, vmstat), perf, sysstat (mpstat, sar)
           Set governor: echo performance > /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor
  Memory:  mbw, memtester, lmbench
  Storage: fio, hdparm, smartctl, bonnie++, dd, lsblk, e2fsck, mtd_debug/nanddump
  Network: iperf3, ethtool, ip, tcpdump
  Debug:   strace, perf, dmesg, lsof, i2cdetect/i2cdump, sensors, lsusb, lspci

TCP/network: run `iperf3 -s` on the host, then `iperf3 -c <host>` here.
FIO:         run `fio --name=seqread --filename=/dev/sda --rw=read --bs=1M`
             (use a scratch device, not the boot medium).
Install:     `ix2-install -d /dev/sdb` installs image to USB A/B slots
Upgrade:     `ix2-upgrade` writes the inactive slot on the USB boot drive
EOF
fi

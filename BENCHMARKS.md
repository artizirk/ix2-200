# ix2-200 benchmark results

Date: 2026-12-15

Target: Iomega StorCenter ix2-200 (Marvell Kirkwood 88F6281, single
Feroceon 88FR131 core at 1 GHz, ARMv5TE, 256 MB RAM, 256 KB L2, 32 MB
NAND, two SATA II ports, one GbE port, USB 2.0).

Storage: Patriot Burst 240 GB SSD (`PBU240GS25SSDR`, firmware SBFM61.3,
Phison S11 controller), connected to the ix2-200 SATA controller
negotiated at 3.0 Gbit/s.

Software: Buildroot 2026.02.3 custom debug image, Linux 6.18.33
(`#4`/`#7` after fixes), musl libc, custom U-Boot 2027.01-rc4.
Network tests used eth1 (`ethernet-controller@76000`) at 1000 Mb/s full
duplex connected to host bridge `192.168.122.11/24`. Profiling used
`perf record -e cpu-clock -a -F 99` (no hardware PMU on this CPU).

---

## 1. Network / Ethernet

Raw iperf3 TCP over GbE (board IP 192.168.122.101, host 192.168.122.11).
Test durations were 6 s for stress comparisons, 10 s for initial runs.

### Before and after disabling HIGHMEM

| Test | HIGHMEM enabled | HIGHMEM disabled |
|---|---:|---:|
| TCP TX board -> host | 551 Mbit/s | **942 Mbit/s** |
| TCP RX host -> board (`-R`) | 324 Mbit/s | **620 Mbit/s** |
| TCP TX `-P 4` | 492 Mbit/s | **910 Mbit/s** |
| TCP RX `-P 4` | 316 Mbit/s | **605 Mbit/s** |
| TCP RX retransmits (6 s single) | 74 | 0 |
| UDP RX 1 Gbit/s offered | 0.73 Mbit/s, 99.9% loss | **70.4 Mbit/s, 93% loss** |
| UDP TX 1 Gbit/s offered | 180 Mbit/s, 0% loss | 209 Mbit/s, 0% loss |

CPU (mpstat) per direction:

- HIGHMEM on, TCP TX: 79% sys + 20% softirq, ~0% idle (100% busy)
- HIGHMEM on, TCP RX: 28% sys + 72% softirq, ~0% idle
- HIGHMEM off, TCP TX: ~45% sys + ~46% softirq, ~8% idle
- HIGHMEM off, TCP RX: ~50% sys + ~48% softirq, ~0% idle

HIGHMEM `kmap_atomic_pfn()`/`kunmap_atomic()` cost in
`cache-feroceon-l2.c` was responsible for a large part of the original
network CPU overhead. Disabling HIGHMEM removes the kmap/kunmap and PTE
hotspots entirely. This matches the historical Kirkwood report in
<https://lists.infradead.org/pipermail/linux-arm-kernel/2014-July/268687.html>,
which measured 246 Mbit/s with HIGHMEM on vs 942 Mbit/s with HIGHMEM off
and TSO on.

### Network profiles

HIGHMEM on, TCP TX hotspots: `arm_copy_from_user` 11.8%,
`feroceon_range_flush_kern_dcache_area` 9.9%,
`__kmap_local_pfn_prot` + `kunmap_local_indexed` + `__kunmap_atomic`
18.9%, `mv643xx_eth_xmit` 5.0%, `dma_map_phys` 3.9%.

HIGHMEM on, TCP RX: `swapper`/`cpuidle` 28.2%, `memcpy` 12.1%,
kmap/kunmap ~16-21%, GRO stack ~10%, Feroceon cache maintenance ~13%.

HIGHMEM off, TCP TX: `arm_copy_from_user` 23.0%, `txq_reclaim` 4.5%,
`feroceon_l2_clean_range` 3.9%, `memcpy` 3.0%, `mv643xx_eth_xmit` 2.9%,
`tso_build_hdr` 2.5%, `handle_softirqs` 2.4%.

HIGHMEM off, TCP RX: `memcpy` 28.9%, `feroceon_l2_inv_range` 5.0%,
GRO stack ~9%, `mv643xx_eth_poll` 2.7%, `rxq_refill` 1.9%,
`__copy_to_user_memcpy` 1.9%.

### GRO on vs off

| Test | GRO on | GRO off |
|---|---:|---:|
| TCP TX | 942 Mbit/s | 942 Mbit/s |
| TCP RX | 620 Mbit/s | 557 Mbit/s |
| TCP TX `-P 4` | 910 Mbit/s | 899 Mbit/s |
| TCP RX `-P 4` | 605 Mbit/s | 548 Mbit/s |
| TCP RX retransmits (6 s) | 0 | 11 |
| UDP RX 1 Gbit/s offered | 70.4 Mbit/s, 93% loss | 91.8 Mbit/s, 90% loss |

GRO off moves CPU from GRO handlers into per-packet
receive/backlog/coalescing work and reduces TCP RX throughput ~10%. Keep
GRO on. UDP overload results are not representative (both drop >90%).

### iperf3 zero-copy paths

- TX: `iperf3 -Z` (zero-copy send)
- RX: `iperf3 -R --skip-rx-copy` (discard payload with `MSG_TRUNC`; measures
  receive stack without the userspace copy, not a real data-delivery path)

| Test | Normal | Zero-copy / skip-copy |
|---|---:|---:|
| TCP TX single | 942 Mbit/s | 942 Mbit/s |
| TCP TX `-P 4` | 910 Mbit/s | 939 Mbit/s |
| TCP RX single (`-R`) | 620 Mbit/s | **932 Mbit/s** |
| TCP RX `-P 4` | 605 Mbit/s | **933 Mbit/s** |
| TCP RX CPU | ~100% busy | ~90% busy (sys ~20%, softirq ~70%) |

`-Z` TX profile (sampled 867 Mbit/s): `flush_dcache_folio` 12.1%,
`feroceon_l2_clean_range` 3.2%, `txq_reclaim` 3.2%,
`handle_softirqs` 2.5%, `shmem_file_splice_read` 2.0%,
`feroceon_range_flush_kern_dcache_area` 1.7%; `arm_copy_from_user`
disappears. RX skip-copy profile sampling was not usable (99.87% of
samples attributed to `swapper`/`cpuidle_enter_state` despite mpstat
showing ~90% CPU busy).

### Other network kernel/ethtool knobs tested

- `CONFIG_CACHE_FEROCEON_L2_WRITETHROUGH=y`: no network gain
  (TX 942, RX 620, `-P 4` 929/602, `-Z` 940, skip-RX 933); reverted to
  write-back.
- `ethtool -G eth1 rx 4096 tx 4096`: no gain over default ring
  (RX 128, TX 512).
- `ethtool -C eth1 rx-usecs`: default 250 is best:
  - 250 us: ~620-626 Mbit/s
  - 500 us: ~620 Mbit/s
  - 100 us: ~552 Mbit/s
  - 0 us: ~523 Mbit/s
- `net.core.dev_weight` 64 -> 128 -> 256: no change (~614-616 Mbit/s RX).
- `net.core.gro_normal_batch` 8 -> 16: no change.
- `/proc/net/softnet_stat`: backlog drops = 0, `time_squeeze` ~6 total;
  `net.core.netdev_budget`/backlog tuning not needed.
- Offloads already enabled: RX/TX checksum, TSO, GSO, GRO,
  scatter-gather.
- GCC 14 ARM valid CPU targets closest to Feroceon are `arm926ej-s` /
  `arm1026ej-s`; there is no `marvell-f` target. Kernel already uses
  `CONFIG_CC_OPTIMIZE_FOR_PERFORMANCE` (-O2).

### Network conclusions

- Primary bottleneck is the single 1 GHz Feroceon core, especially VIVT
  cache maintenance and copies.
- `HIGHMEM=n` is the major documented Kirkwood fix (TX 551 -> 942 Mbit/s,
  RX 324 -> 620 Mbit/s). HIGHMEM on adds kmap overhead even though the
  256 MB board has no highmem pages.
- TX reaches gigabit line rate after HIGHMEM is disabled. RX is limited
  by the userspace copy/GRO/stack path at ~620 Mbit/s; skipping the
  userspace copy reaches ~932 Mbit/s.
- Keep GRO, TSO, GSO, checksum offloads on; keep default cx coalescing
  250 us and default ring sizes.
- Normal RX versus TX imbalance is largely the socket copy path, not a
  missing flag.

---

## 2. SSD / filesystem / discard

SSD: Patriot Burst 240 GB, SATA III drive linked at SATA II 3.0 Gbit/s.
Published drive specs: sequential read ~555-560 MB/s, write ~455-500 MB/s,
4K random read ~80K IOPS, write ~60K IOPS. SATA II payload ceiling is
roughly ~300 MB/s.

Operations performed on `/dev/sda`:

- `blkdiscard -f /dev/sda`: ~0.14-0.19 s; TRIM supported
  (`DISC-GRAN=512B`, `DISC-MAX=2G`, ATA Data Set Management TRIM).
- New GPT with one 223.6 GiB Linux partition.
- `mkfs.ext4 -F -E discard -L ix2bench /dev/sda1`: ~4.27 s.
- First `fstrim -v /mnt/ssd`: **219 GiB trimmed** in 0.88 s; after deleting
  a 2 GiB fio file, `fstrim` trimmed **2.1 GiB**.

### Raw device fio (4K / 1M, direct=1, libaio)

| Workload | Result |
|---|---:|
| Seq read 1M qd16 | **282 MB/s** (268 MiB/s) |
| Seq write 1M qd16 | **270 MB/s** (257 MiB/s) |
| 4K rand read qd32 | **5,944 IOPS** / 23.2 MiB/s |
| 4K rand write qd32 | **5,587 IOPS** / 21.8 MiB/s |

### ext4 filesystem fio

| Workload | Result |
|---|---:|
| Seq read 1M qd16 | **277 MB/s** (265 MiB/s) |
| Seq write 1M qd16 | **257 MB/s** (245 MiB/s) |
| 4K rand read qd32 | **5,156 IOPS** / 20.1 MiB/s |
| 4K rand write qd32 | **4,027 IOPS** / 15.7 MiB/s |
| `hdparm -t` / `-T` | 118.6 MB/s / 221.9 MB/s |

### XFS comparison

XFS was built as a module (`CONFIG_XFS_FS=m`, `BR2_PACKAGE_XFSPROGS=y`)
because building it in made the uImage 8.3 MiB and exceed U-Boot's 8 MiB
`CONFIG_SYS_BOOTM_LEN`. XFS v5 (`crc=1`, `reflink=1`, `rmapbt=1`,
`bigtime=1`) was formatted with default 4K blocks.

| Workload | ext4 | XFS |
|---|---:|---:|
| Seq read 1M qd16 | 265 MiB/s (277 MB/s) | **269 MiB/s (283 MB/s)** |
| Seq write 1M qd16 | 245 MiB/s (257 MB/s) | **255 MiB/s (268 MB/s)** |
| 4K rand read qd32 | 5,156 IOPS (20.1 MiB/s) | **5,360 IOPS (20.9 MiB/s)** |
| 4K rand write qd32 | 4,027 IOPS (15.7 MiB/s) | **4,088 IOPS (16.0 MiB/s)** |

`fstrim` on mounted XFS reported 223.6 GiB trimmed. XFS was ~1.5-4%
faster in these runs, but the difference is small and close to run-to-run
noise: sequential throughput remains SATA II limited and random IOPS remain
CPU limited. The SSD was restored to ext4 afterward.

### Btrfs comparison

Btrfs was also built as a module (`CONFIG_BTRFS_FS=m`,
`BR2_PACKAGE_BTRFS_PROGS=y`) to stay below U-Boot's 8 MiB uImage limit.
Default Btrfs (v5, `crc=1`, default COW + data checksums) was MUCH slower:

| Workload | ext4 | XFS | Btrfs default | Btrfs `nodatacow,nodatasum` |
|---|---:|---:|---:|---:|
| Seq read 1M qd16 | 265 MiB/s | 269 MiB/s | **44.4 MiB/s** (454 MiB / 10.2 s) | 244 MiB/s |
| Seq write 1M qd16 | 245 MiB/s | 255 MiB/s | **25.1 MiB/s** | 250 MiB/s |
| 4K rand read qd32 | 5,156 IOPS (20.1 MiB/s) | 5,360 IOPS | **2,575 IOPS (10.1 MiB/s)** | 3,743 IOPS (14.6 MiB/s) |
| 4K rand write qd32 | 4,027 IOPS (15.7 MiB/s) | 4,088 IOPS | **875 IOPS (3.5 MiB/s)** | 1,764 IOPS (7.1 MiB/s) |

Default Btrfs is ~6× slower on sequential reads, ~10× slower on sequential
writes, ~2× slower on 4K random reads, and ~4.6× slower on 4K random writes.
Disabling COW and checksums (`mount -o remount,nodatacow,nodatasum`) recovers
sequential performance nearly to ext4/XFS levels, but random read/write IOPS
remain ~27% / ~55% lower than ext4/XFS. `fstrim` works on Btrfs (223.6 GiB
initial, 4.1 GiB after deleting the 2 GiB fio file). The SSD was restored to
ext4 afterward.

XRAID: not benchmarked; as of Dec 2026 it is an initial public RFC/out-of-tree
patch set for zoned XFS, not merged into mainline (and not in Linux 6.18.33).

### IOPS profile (4K random direct I/O, perf cpu-clock)

Raw random read: `flush_dcache_folio` 16.0%, `ata_scsi_queuecmd` 5.0%,
`feroceon_flush_user_cache_range` 4.5%,
`feroceon_range_flush_kern_dcache_area` 2.2%,
`scsi_queue_rq`/blk-mq ~4%, AIO/GUP/syscall ~5%.

Raw random write: `flush_dcache_folio` 17.8%,
`ata_scsi_queuecmd` 5.2%, `feroceon_flush_user_cache_range` 2.0% +
`feroceon_range_flush_kern_dcache_area` 1.9%, blk-mq/SCSI ~7%,
AIO/copy ~5%.

ext4 random write additionally shows `preempt_schedule_irq` 9.8%,
`cpuidle_enter_state` 8.2%, `ata_scsi_queuecmd` 4.4%, task switching
~6%, DIO completion worker cache flushes ~6%, ext4 write path ~4%.

`io_uring` fio runs hung on this board/kernel and were killed; no
io_uring numbers. Kernel has `CONFIG_IO_URING=y` and fio includes the
engine, but the test workload did not complete.

### Garage S3 object store on XFS

Garage v2.6.0 (from source, tag v2.6.0) was cross-compiled for the board's
ARMv5TE CPU with Rust 1.95.0 (`rustup target add --toolchain
1.95-x86_64-unknown-linux-gnu armv5te-unknown-linux-musleabi`) and the
Buildroot musl GCC 14.3 toolchain. It was built with
`--no-default-features --features bundled-libs,sqlite` (SQLite is the
recommended single-node DB engine; skipping the default `metrics` feature
also avoids `prometheus`, which needs 64-bit atomics that ARMv5 lacks).
`src/net/peering.rs` was patched to use `AtomicU32` instead of `AtomicU64`
for the ping counter/timeout, since ARMv5 has no 64-bit atomics. The result
is a 46.6 MiB static ARMv5 ELF; it is not part of the Buildroot image.

Test setup:

- XFS v5 on `/dev/sda1` (`crc=1 reflink=1 rmapbt=1 bigtime=1`, 4K blocks),
  Garage `metadata_dir`/`data_dir` under `/mnt/ssd/garage`.
- Garage single-node mode: `replication_factor = 1`, `db_engine = "sqlite"`,
  default `metadata_fsync = false`, `data_fsync = false`,
  `compression_level = 1` (zstd), 1 MiB blocks, S3 over HTTP port 3900
  (no TLS, loopback-free GbE LAN test).
- Client: boto3 1.45.0 on the host, path-style S3, random incompressible
  payloads, 10 s timed runs for small/medium objects and 3 runs for the
  64 MiB tests.
- Garage RSS stayed ~25-33 MiB on the 236 MiB board; no OOM or errors.

| Workload | Result |
|---|---:|
| 64 MiB PUT, 1 stream | **2.7 / 3.0 / 2.9 MiB/s** (~23.3 / 21.4 / 21.8 s) |
| 64 MiB GET, 1 stream | **6.3 / 6.5 / 6.5 MiB/s** (~10.2 / 9.8 / 9.8 s) |
| 16 MiB PUT, 4 streams (64 MiB total) | **2.9 / 3.0 / 3.0 MiB/s** (~21.5 s) |
| 16 MiB GET, 4 streams (64 MiB total) | **6.4 / 6.5 / 6.5 MiB/s** (~9.9 s) |
| 1 MiB PUT, 8 workers, 10 s | **31 objects, ~2.7-3.0 MiB/s** |
| 1 MiB GET, 8 workers, 10 s | **69 objects, ~6.2 MiB/s** |
| 4 KiB PUT, 16 workers, 10 s | **197 ops in 10.32 s = 19.1 op/s** (0.07 MiB/s) |
| 4 KiB GET, 16 workers, 10 s | **1,052 ops in 10.15 s = 103.6 op/s** (0.40 MiB/s) |

Concurrency does not improve large-object throughput: 4 streams give the
same ~3 MiB/s PUT and ~6.5 MiB/s GET as one stream. XFS/SSD/network are not
the limit (raw XFS is ~269/255 MiB/s read/write, and GbE TCP is ~942/620
Mbit/s TX/RX). `mpstat` during 1 MiB GET showed ~93% CPU busy (~80% user,
~16% sys, 0% iowait). `perf record -e cpu-clock` profiles:

- Large GET: **70.3% of all samples in `blake2::Blake2bVarCore::compress`**
  (and 3.3% in `congruent_aligned32`); `DataBlock::verify()` hashes every
  plain block with BLAKE2b-512 on read. BLAKE2b on this single 32-bit ARMv5
  core is the hard ceiling at ~6.5 MiB/s.
- Large PUT: BLAKE2b 24.6%, SHA-256 14.0% (S3 request hashing), MD5 3.4%
  (S3 ETag), zstd compression ~7% (incompressible random blocks are still
  offered to zstd level 1), crc32 ~3.5%; plus XFS/SQLite/copy overhead.
- Small 4 KiB PUT: dominated by SQLite metadata work (`sqlite3RunParser`,
  `sqlite3VdbeExec`, WAL checksums, malloc/free, etc.) plus per-request
  hashing; ~50-60 ms of CPU per object even with 8-16 concurrent clients.
  4 KiB GET is much cheaper (no metadata write transaction) at ~104 op/s.

Implications: Garage works within 236 MiB RAM on the ix2-200, but it is
CPU-bound well below the board's raw disk and network limits. Default
Btrfs/COW data integrity and Garage's own BLAKE2b + optional zstd/SHA-256
cost are expensive on one ARMv5 core. These numbers are plain HTTP without
TLS and with Garage's default `metadata_fsync=false`; enabling fsync or
putting TLS in front would reduce write/request throughput further.

The test binary was removed, Garage stopped, and the SSD was restored to a
clean ext4 `ix2bench` partition and trimmed.

### Restic against rest-server on XFS

Tested restic 0.20.0 (linux/amd64 client on the host) against rest-server
0.15.0 on the ix2-200. rest-server was built from source with Go 1.27.5
for `linux/arm GOARM=5` (9.9 MiB static binary; the official ARM release is
armv6/7 and will not run on ARMv5). Repository on XFS v5
(`/mnt/ssd/restic-repo`), rest-server started with `--no-auth` on HTTP
port 8000; no TLS. RSS was only ~8.6-12.3 MiB on the 236 MiB board.

Dataset: 1,001 random incompressible files = **1.019 GiB** (one 1 GiB
random file + 5,000 × 4 KiB random files). Client cache on host tmpfs.

| Operation | Time | Throughput |
|---|---:|---:|
| `restic init` | 3.46 s | — |
| Initial backup, default rest-server | 160.29 s | **6.5 MiB/s** |
| Incremental backup (+64 MiB new file), default | 10.95 s | **5.8 MiB/s** |
| No-change backup | 0.86 s | 0 bytes uploaded (731 B metadata) |
| Restore latest (1.019 GiB) | 30.1 s | **34.7 MiB/s** |
| Restore #2 (CPU sampled) | 30.5 s | 34.2 MiB/s |
| Initial backup, `--no-verify-upload` | 36.85 s | **28.3 MiB/s** |

Restore was verified with `cmp` of the 1 GiB file. During restore the board
was ~89% CPU busy (63.7% sys, 15.7% softirq, 8.2% user, ~11% idle, 0%
iowait), so even the read path is CPU-bound in Go HTTP/network syscalls
rather than SSD or link limited.

The dominant backup bottleneck is rest-server's default upload integrity
verification: it SHA-256 hashes every uploaded byte on the ARMv5 core
(Go's SHA-256 runs at only ~9.8 MB/s here; see the hash benchmark section).
Disabling it with `--no-verify-upload` (the flag exists specifically for
very low-power devices) raises initial backup throughput 4.4× from
6.5 MiB/s to 28.3 MiB/s. With verification off, the board is still the
limit (~28 MiB/s backup, ~34 MiB/s restore) vs raw network 942/620 Mbit/s
and XFS ~269/255 MiB/s. These are unauthenticated plain-HTTP numbers; TLS
or auth would add more ARMv5 CPU cost.

rest-server was stopped, `/tmp/rest-server` removed, and the SSD restored
to a clean ext4 `ix2bench` partition and trimmed.

#### Restic through a WireGuard tunnel

Kernel WireGuard tunnel between host (`10.200.0.1`) and board
(`10.200.0.2`), MTU 1420, rest-server bound to the tunnel address, same
1.019 GiB dataset and XFS repository. Direct numbers are from the table
above; tunnel tests used rest-server 0.15.0 (unstripped binary, same
source) and host restic 0.20.0.

| Operation | Direct | WireGuard tunnel | Share of direct |
|---|---:|---:|---:|
| `restic init` | 3.46 s | 3.55 s | — |
| Initial backup, default verification | 6.5 MiB/s | **4.07 MiB/s** (256.42 s) | **63%** |
| Incremental backup (+64 MiB) | 5.8 MiB/s | **3.89 MiB/s** (16.45 s) | **67%** |
| No-change backup | 0.86 s | 0.84 s | — |
| Restore 1.019 GiB | 34.7 MiB/s | **7.38 MiB/s** (141.46 s) | **21%** |
| Initial backup, `--no-verify-upload` | 28.3 MiB/s | **5.89 MiB/s** (177.22 s) | **21%** |

Restored data matched with `cmp`. Raw kernel WireGuard on this board was
~80.5 Mbit/s (~9.6 MiB/s); the tunneled restore reaches ~62 Mbit/s (7.4
MiB/s), while backup with SHA-256 verification is ~34 Mbit/s (4.1 MiB/s).
Disabling verification inside the tunnel only raises backup from 4.1 to
5.9 MiB/s because WireGuard/network CPU is now co-limiting.

`perf record -e cpu-clock -a -F 99` profiles on the board (8 s windows,
793-794 samples each; CPU ~100% busy, no idle samples):

- **Restore through WireGuard** (host -> board requests, board -> host
  bulk data): rest-server Go user code is only **2.9%**; kernel is 96.8%.
  WireGuard crypto/pipeline: `chacha_doarm` **28.1%**,
  `poly1305_blocks_arm` **5.8%**, `wg_packet_decrypt_worker` 1.8%,
  `chacha20poly1305_crypt_sg_inplace` 1.1%, `wg_packet_receive` 0.9%,
  workers/encrypt/decrypt ~5%; network/stack copies and scheduling:
  `memcpy` 4.5%, `finish_task_switch` 3.4%,
  `csum_partial_copy_nocheck` 3.2%, `arm_copy_from_user` 2.6%,
  `process_one_work` 1.4%, `mv643xx_eth_poll` 1.3%, `memset` 1.1%,
  `feroceon_l2_clean_range` 1.0%, `bh_worker` 1.0%; XFS/disk <1%.
- **Verified backup through WireGuard**: rest-server Go user 44.9%
  (**`crypto/internal/fips140/sha256.blockGeneric` 42.6%**), kernel 54.5%
  (`chacha_doarm` 13.2%, `finish_task_switch` 5.5%,
  `poly1305_blocks_arm` 4.5%, `memcpy` 1.6%, `copy_page` 1.1%,
  `wg_packet_receive` 1.0%, `arm_copy_from_user` 1.0%,
  `wg_packet_rx_poll` 0.9%, XFS/writeback small).
- **`--no-verify-upload` backup through WireGuard**: Go user 10.7%,
  kernel 86.6%, other 2.6%; `chacha_doarm` **20.0%**,
  `poly1305_blocks_arm` **7.4%**, `finish_task_switch` 6.3%,
  `memcpy` 2.1%, `arm_copy_from_user` 2.1%, `memset` 1.9%,
  `wg_packet_send_staged_packets` 1.6%, `handle_softirqs` 1.4%,
  `chacha20poly1305_crypt_sg_inplace` 1.3%; Go work is spread across
  runtime/netpoll/fd I/O.

Conclusion: the WireGuard tunnel converts the benchmark into a single-core
kernel Crypto/network workload. On restore, WireGuard ChaCha20/Poly1305
and stack copies consume the CPU and leave only ~21% of direct throughput.
On verified backup, Go SHA-256 and WireGuard share the core, leaving ~63%;
removing SHA-256 still only recovers to ~21% of direct no-verify speed
because the tunnel ceiling is ~5.9 MiB/s.

#### rest-server zero-copy + OpenSSL SHA-256 prototype

Implemented in the `artizirk/rest-server` fork at
`/home/arti/code/rest-server` (v0.15.0, changes uncommitted; build notes in
`docs/rest-server-armv5.md`):

- `repo/response_writer.go`: replaced the `miolini/datacounter` wrapper
  with a local `responseWriterCounter` implementing `io.ReaderFrom` and
  `Unwrap`, so `http.ServeContent` reaches Go net/http's `sendfile` path
  while still counting bytes and setting `X-Runtime`.
- `internal/sha256`: default build retains `minio/sha256-simd`; building
  with `-tags openssl` and cgo uses OpenSSL EVP SHA-256 (needs target
  `libcrypto.so.3`).
- Added unit tests for the counter wrapper and SHA-256 (`go test ./...`
  passes, including `-tags openssl` for `internal/sha256` on host).

Validation on board (XFS, same benchmark setup):

| Test | Before | With prototype |
|---|---:|---:|
| Direct HTTP GET (18 MiB blob) | 33.4 MiB/s raw ceiling | **91.2 MB/s**, 30 `sendfile64` calls |
| Direct restic restore 1.019 GiB | 34.7 MiB/s | **79.3 MiB/s** (13.16 s, 2.3×) |
| Direct verified backup (256 MiB) | 6.5 MiB/s baseline | **10.9 MiB/s** (~1.7×) |
| Tunnel verified backup (256 MiB) | 4.07 MiB/s baseline | **4.68 MiB/s** (~+15%) |
| Tunnel restore (256 MiB, zero-copy) | 7.38 MiB/s baseline | **8.29 MiB/s** (~+12%) |

`strace -e trace=sendfile64` on the board confirmed 30 `sendfile64`
syscalls for the prototype GET (shipped rest-server made none). The
tunnel benchmarks show the remaining limit is WireGuard kernel crypto and
network stack on the single ARMv5 core; zero-copy helps direct restore
2.3× (`--no-verify-upload` still matters for backup).

### SSD conclusions

- Sequential I/O (~270-282 MB/s raw, ~257-277 MB/s ext4) is limited by
  the SATA II 3 Gbit/s link, not the SSD. The SSD's SATA III ratings are
  unreachable on the ix2-200.
- Random 4K I/O is CPU-bound on the single Feroceon core: ~6K raw IOPS
  vs the SSD's 60-80K rating. Cache maintenance (D-cache flushes for DMA)
  plus SCSI/ATA/blk-mq and AIO/syscall overhead consume the CPU.
- Feroceon L2 write-through configuration does not help: the profile is
  dominated by L1 VIVT D-cache maintenance, not L2 range cleans.
- Discard/TRIM work correctly: `blkdiscard` and `fstrim` are fast and
  effective.
- Disk was left as a clean GPT / ext4 `ix2bench` filesystem, unmounted.

---

## 3. Encryption, TLS, LUKS, WireGuard, CESA

### Hardware crypto engine (Marvell CESA)

`/proc/crypto` exposes CESA algorithms (`mv-*`, async, priority 300 for
ciphers, priority 0 for hashes):

- `cbc(aes)`, `ecb(aes)`
- `cbc(des)`, `ecb(des)`, `cbc(des3_ede)`, `ecb(des3_ede)`
- `md5`, `sha1`, `sha256`, HMAC variants (priority 0; generic sha256 is 300)
- composite `xts(aes) xts(mv-ecb-aes)` via `mv-ecb-aes`

No CESA support for CTR, GCM, ChaCha20-Poly1305, Curve25519, BLAKE2s, or
SHA-512.

dm-crypt does not use CESA: the driver sets
`CRYPTO_ALG_ALLOCATES_MEMORY` because it allocates DMA descriptors/ops
per request, and dm-crypt rejects such drivers to avoid deadlock/error
paths (see kernel commits `b8aa7dc5c753` and `cd74693870fb`). Confirmed
by interrupt counts: actual LUKS+fio runs left the CESA IRQ count
unchanged (`1552 -> 1552`, later `3104 -> 3104`).

`cryptsetup benchmark` uses the kernel crypto path and does hit CESA:
- `aes-cbc 256b`: 27.0 / 27.1 MiB/s enc/dec (CESA IRQ +848)
- `aes-xts 512b`: 22.3 / 22.6 MiB/s enc/dec (CESA IRQ +704)

### OpenSSL 3.6.2 software speeds (16 KiB blocks)

OpenSSL is built with `no-afalgeng`; no cryptodev. All TLS is software.

| Primitive | Throughput |
|---|---:|
| AES-128-CBC | 14.45 MB/s |
| AES-256-CBC | 10.86 MB/s |
| AES-128-GCM | 7.93 MB/s |
| AES-256-GCM | 6.65 MB/s |
| ChaCha20-Poly1305 | **31.38 MB/s** |
| SHA-256 | 23.20 MB/s |

Asymmetric: RSA-2048 sign ~21 ops/s (~48 ms), verify ~798 ops/s;
ECDSA P-256 sign ~806 ops/s, verify ~367 ops/s.

### TLS 1.3 (openssl s_time, 1 MiB HTTP file per connection)

| Direction | Cipher | New connections | Reused session |
|---|---|---:|---:|
| host -> board (board decrypt) | TLS_AES_256_GCM_SHA384 | ~3.7 MiB/s | **~4.7 MiB/s** |
| board -> host (board encrypt) | TLS_AES_256_GCM_SHA384 | ~2.7 MiB/s | **~4.3 MiB/s** |
| host -> board (board decrypt) | TLS_CHACHA20_POLY1305_SHA256 | ~10.7 MiB/s | **~12.0 MiB/s** |
| board -> host (board encrypt) | TLS_CHACHA20_POLY1305_SHA256 | ~6.0 MiB/s | **~11.3 MiB/s** |

### LUKS2 / dm-crypt on `/dev/sda1`

LUKS2 containers created with AES-XTS-512 and AES-CBC-256; fio direct
I/O, 5 s tests. CESA was not used by dm-crypt (IRQ flat).

| Cipher | Workload | Default workqueues | `--perf-no_read_workqueue --perf-no_write_workqueue` |
|---|---|---:|---:|
| AES-XTS-512 | seq write 1M qd16 | 5.81 MiB/s | 5.74 MiB/s |
| AES-XTS-512 | seq read 1M qd16 | 5.80 MiB/s | 5.92 MiB/s |
| AES-XTS-512 | 4K rand read qd32 | 1,037 IOPS | 1,069 IOPS |
| AES-XTS-512 | 4K rand write qd32 | 995 IOPS | 1,100 IOPS |
| AES-CBC-256 | seq write 1M qd16 | 5.93 MiB/s | not tested |
| AES-CBC-256 | seq read 1M qd16 | 6.49 MiB/s | not tested |
| AES-CBC-256 | 4K rand read qd32 | 1,135 IOPS | not tested |
| AES-CBC-256 | 4K rand write qd32 | 1,017 IOPS | not tested |

Cloudflare's dm-crypt workqueue article (`speeding-up-linux-disk-encryption`)
led to testing the workqueue-bypass flags. On this single-core ARMv5 they
provide only a small random-write gain (~10%) and no sequential benefit;
software AES-XTS and per-request overhead dominate.

### WireGuard

Kernel WireGuard (built-in, `CONFIG_WIREGUARD=y`), board↔host tunnel over
eth1:

| Implementation | Direction | Throughput | Board CPU |
|---|---|---:|---|
| Kernel WireGuard | board -> host | 80.5 Mbit/s | ~95-100% busy |
| Kernel WireGuard | host -> board | 80.7 Mbit/s | ~95-100% busy |
| wireguard-go v0.0.20250522 | board -> host | 32.0 Mbit/s | ~75% user / 19% sys / 6% softirq |
| wireguard-go v0.0.20250522 | host -> board | ~21.5-22.2 Mbit/s | ~68-70% user / 24-28% sys / 6-8% softirq |

WireGuard-go was cross-compiled with Go 1.27.5 for `GOOS=linux
GOARCH=arm GOARM=5 CGO_ENABLED=0`. The board needed `CONFIG_TUN=y`; the
test build also had to work around wireguard-go's raw `SIOCSIFMTU` ioctl
returning `EINVAL` on this ARMv5 build (set MTU 1420 via `ip link set`).
Neither implementation uses CESA.

### kTLS with ChaCha20-Poly1305 (TLS 1.3)

Enabled `CONFIG_TLS=y`, `CONFIG_CRYPTO_CHACHA20POLY1305=y` and rebuilt
OpenSSL with `enable-ktls` (Buildroot patch:
`buildroot/patches/0001-libopenssl-enable-ktls.patch`). Verified TLS 1.3
ChaCha20-Poly1305 works and switches to kernel TLS: `/proc/net/tls_stat`
incremented `TlsTxSw`/`TlsRxSw` per connection (54 total by end of tests).
`openssl s_server -ktls -sendfile` reported `KTLS SENDFILE ... OK`.

32 MiB single-connection transfers over TLS 1.3
`TLS_CHACHA20_POLY1305_SHA256`:

| Direction / mode | Throughput |
|---|---:|
| Board server TX, plain TLS | 14.04 MiB/s |
| Board server TX, `-ktls` | 11.27 MiB/s |
| Board server TX, `-ktls -sendfile` | 14.17 MiB/s |
| Board server TX, `-ktls -sendfile -zerocopy_sendfile` | 14.35 MiB/s |
| Board client RX, plain TLS | 6.86 / 6.86 MiB/s (two runs) |
| Board client RX, `-ktls` | 5.89 / 5.85 MiB/s (two runs) |

kTLS works correctly, but on this single-core ARMv5 it does not improve
ChaCha20-Poly1305 throughput: TX with sendfile/zerocopy is roughly equal to
userspace TLS, plain kTLS TX is slower, and kTLS RX is ~15% slower than
OpenSSL userspace (the kernel ChaCha20-Poly1305 implementation is slower
than OpenSSL's userspace code on this CPU). Keep userspace TLS for
ChaCha20-Poly1305 unless zero-copy sendfile is specifically useful.

### SSH / SCP throughput (Dropbear 2026.91)

Board runs Dropbear 2026.91; host OpenSSH client negotiated
`chacha20-poly1305@openssh.com` by default. Tests used 128 MiB in-memory
streams (`dd`/`cat` over `ssh`, no disk) and 32 MiB tmpfs files for `scp -O`
(OpenSSH's default SFTP scp fails because Dropbear has no
`/usr/libexec/sftp-server`).

| Method | Direction | Result |
|---|---|---:|
| `ssh` stream, default ChaCha20-Poly1305 | host -> board | **7.5 MiB/s** (60 Mbit/s) |
| `ssh` stream, default ChaCha20-Poly1305 | board -> host | **7.8 MiB/s** (62 Mbit/s) |
| `ssh` stream, `-c aes128-ctr` | host -> board | 3.3 MiB/s (27 Mbit/s) |
| `ssh` stream, `-c aes128-ctr` | board -> host | 3.4 MiB/s (27 Mbit/s) |
| `scp -O` (tmpfs file) | host -> board | **6.9 MiB/s** |
| `scp -O` (tmpfs file) | board -> host | **7.1 MiB/s** |

SSH/SCP is CPU-bound on the single ARMv5 core in Dropbear's crypto/SSH
code, not disk or GbE limited (raw network is 942/620 Mbit/s, XFS is
~257-269 MiB/s). ChaCha20-Poly1305 is ~2.3× faster than AES-128-CTR here,
so keep the default ChaCha20 cipher. For `scp` from modern OpenSSH use
`scp -O`, or use an `ssh ... 'cat > file'` pipe for slightly higher
throughput.

### CPU hash throughput (OpenSSL 3.6.2 and Go 1.27.5)

OpenSSL `speed -seconds 1 -bytes 16384 -evp <digest>` (16 KiB buffer):

| Digest | Throughput |
|---|---:|
| MD5 | 69.63 MB/s |
| SHA-1 | 33.78 MB/s |
| SHA-256 | 23.18 MB/s |
| RIPEMD-160 | 21.07 MB/s |
| SM3 | 18.32 MB/s |
| BLAKE2s-256 | 17.19 MB/s |
| SHA-512 | 10.44 MB/s |
| BLAKE2b-512 | 10.13 MB/s |
| SHA3-256 | 9.29 MB/s |

OpenSSL 3.6.2 has no BLAKE3. For comparison, a small static Go 1.27.5
ARMv5 benchmark (16 KiB repeated for 2 s) measured the implementations
relevant to Go servers such as rest-server:

| Algorithm | Throughput |
|---|---:|
| xxHash64 (non-crypto) | 89.99 MB/s |
| CRC32-IEEE (non-crypto) | 80.08 MB/s |
| MD5 | 78.44 MB/s |
| SHA-1 | 36.25 MB/s |
| **BLAKE3** | **23.44 MB/s** |
| Poly1305 (one-shot MAC) | 19.72 MB/s |
| BLAKE2s-256 | 12.46 MB/s |
| **SHA-256** | **9.80 MB/s** |
| BLAKE2b-512 | 9.72 MB/s |
| SHA-512 | 5.35 MB/s |

On this 32-bit ARMv5 core, 64-bit-word hashes (SHA-512, BLAKE2b, SHA3)
are ~10 MB/s or less. BLAKE2s is not faster than SHA-256 here. MD5 and
SHA-1 are the fastest cryptographic hashes but are broken; BLAKE3 is the
fastest reasonably strong hash in Go at ~23.4 MB/s (~2.4× Go SHA-256),
but it is still not in OpenSSL and cannot replace SHA-256 in restic's
REST protocol (object IDs are SHA-256 hashes). OpenSSL's SHA-256 is 2.4×
faster than Go's SHA-256 (23.2 vs 9.8 MB/s), so using optimized SHA-256
in rest-server via cgo/assembly could raise verified backups from
~6.5 MiB/s toward ~12 MiB/s, but still far below `--no-verify-upload`
(~28 MiB/s). CRC32/xxHash are fast non-cryptographic checksums, not
content hashes for a repository.

### Crypto conclusions

- **CESA is not usable for modern encrypted workloads on this kernel:**
  dm-crypt filters it out (`CRYPTO_ALG_ALLOCATES_MEMORY`), OpenSSL has
  no afalg/cryptodev engine, and WireGuard uses in-kernel library
  primitives (ChaCha20/Curve25519/BLAKE2s) outside CESA's algorithm set.
  Only legacy AES-CBC/ECB/DES/3DES and low-priority hashes are available
  through the kernel crypto API.
- **LUKS/dm-crypt is CPU-bound in software at ~6 MiB/s sequential and
  ~1K 4K-IOPS.** Workqueue-bypass flags barely help on one core. A
  patched CESA driver that preallocates request objects and passes
  dm-crypt's allocation filter could improve legacy CBC/XTS, but would
  be a kernel patch and still wouldn't accelerate TLS/WireGuard modes.
- **TLS:** ChaCha20-Poly1305 is much faster than AES-GCM on this CPU
  (~12 MiB/s vs ~4-5 MiB/s reused-session TLS1.3); prefer ChaCha20 when
  the server supports it if throughput matters. RSA-2048 private-key
  operations are very slow (~21/s), making ECDSA/P-256 handshakes
  strongly preferable.
- **WireGuard:** kernel implementation (~80 Mbit/s) is 2.5-3.7× faster
  than wireguard-go userspace (~22-32 Mbit/s); keep kernel WireGuard.
- **SSH/SCP:** Dropbear with default ChaCha20-Poly1305 reaches ~7.5-7.8
  MiB/s (~60-62 Mbit/s) in either direction; `scp -O` gets ~7 MiB/s.
  AES-128-CTR is ~3.3-3.4 MiB/s. It is CPU-bound on the ARMv5 core.

---

## Overall conclusion

The ix2-200 is dominated by its single 1 GHz ARMv5TE core:

- Network reaches gigabit TX after disabling HIGHMEM; stock RX is limited
  by software copy/stack at ~620 Mbit/s (zero-copy path ceiling ~932 Mbit/s).
  The page_pool/page-frag `mv643xx_eth` RX patch raises normal RX to
  ~746 Mbit/s and REST O_DIRECT upload to ~57 MiB/s.
- SSD sequential throughput hits the SATA II link ceiling (~270-282 MB/s),
  while random 4K IOPS are CPU-bound at ~6K raw (~4-5K with ext4).
- The Marvell CESA engine is effectively limited to legacy algorithms and
  excluded from dm-crypt, OpenSSL, and WireGuard on modern kernels.
- LUKS runs software-only at ~6 MiB/s sequential / ~1K random IOPS;
  workqueue flags do not materially change that on one core.
- Kernel WireGuard (~80 Mbit/s) clearly beats userspace wireguard-go
  (~22-32 Mbit/s) on this hardware.
- Garage S3 on XFS is CPU-bound far below the SSD/network ceiling:
  ~2.9 MiB/s PUT, ~6.5 MiB/s GET for large objects, ~19 op/s 4K PUT and
  ~104 op/s 4K GET. The GET ceiling is dominated by BLAKE2b block
  verification (~70% of CPU samples); 4K PUT is dominated by SQLite
  metadata overhead. TLS or fsync would make it slower still.
- restic/rest-server on XFS is also CPU-bound: ~6.5 MiB/s backup with
  rest-server's default SHA-256 upload verification (~28 MiB/s with
  `--no-verify-upload`) and ~34 MiB/s restore.

### Kernel file-server receive paths (7.4-rc7)

Tested kernel-side file server receive paths on the same clean ext4 4K
filesystem (`/dev/sda1`, label `ix2bench`), host writing 1 GiB random data
with `dd bs=1M conv=fdatasync` over GbE:

| Path | Receive/write throughput |
|---|---:|
| restic REST, no-verify, buffered splice | **40.2 MiB/s** |
| restic REST, no-verify, O_DIRECT align 4096 | **53.2 MiB/s** |
| Linux kernel NFSD v3/TCP, buffered (`io_cache_write=0`, async export) | **38.0 MiB/s** |
| Linux kernel NFSD v3/TCP, direct (`io_cache_write=2`) | **36.7 MiB/s** |
| ksmbd SMB3.1.1 (`mount.cifs`, `wsize/rsize=4M`) | **38.7 MiB/s** |

NFSD was run with 4 nfsd threads and `max_block_size=1048576` on the
server (default is 32 KiB on this 256 MB board). ksmbd was built as a
kernel server with `/mnt/ssd` exported read/write.

The kernel servers are not faster for receive/write than userspace
O_DIRECT. They are close to the buffered REST result:

- NFSD receive copies skb data into its `rq_pages` (`skb_copy_datagram_iter`)
  and then does a buffered `vfs_iocb_iter_write()` into page cache. NFSD's
  splice zero-copy path is for **reads/restores**, not WRITE receive.
  NFSD direct write was slightly slower.
- ksmbd receives with `kernel_recvmsg()` into kernel buffers and writes
  through the VFS page cache; it has no zero-copy receive path.
- Linux has only 9P and NBD **clients** in the kernel; there is no
  in-kernel 9P server or NBD server. Both `CONFIG_NET_9P` and
  `CONFIG_BLK_DEV_NBD` are also disabled in the debug 7.4 config. A
  userspace `nbd-server`/Samba/9P server would add user copies and would
  not beat the O_DIRECT REST path.
- The 2.6.31 OEM `write_from_socket_to_file()`/`recvfile` code is not in
  mainline 7.4; it was an OEM Samba-oriented kernel_recvmsg-to-page-cache
  path, not a general zero-copy TCP receive API.

The above 7.4 benchmark kernel needed LZMA compression to stay under the
U-Boot 8 MiB `bootm` limit after adding NFSD and ksmbd.

### `mv643xx_eth` page_pool / page-frag RX (7.4-rc7)

Implemented page_pool-backed RX in `drivers/net/ethernet/marvell/mv643xx_eth.c`
(7.4-rc7 `ix2-200` branch) to remove the per-packet `dma_map_single()` /
`dma_unmap_single()` and skb-head allocation on the receive path:

- Added a per-RX-queue `page_pool` with `PP_FLAG_DMA_MAP |
  PP_FLAG_DMA_SYNC_DEV`, and `select PAGE_POOL` in the driver Kconfig.
- RX descriptors hold page_pool buffer DMA addresses; `rxq_process()` syncs
  the received range for CPU, builds skbs with `napi_build_skb()`, marks
  them with `skb_mark_for_recycle()`, and preserves the 2-byte hardware
  prefix, FCS trimming, `LAYER_4_CHECKSUM_OK`, and drop/error accounting.
- For MTU 1500, buffers are 2 KiB page_pool fragments split from order-3
  (32 KiB) pages, giving 16 packets per page and matching the locality of
  the previous 32 KiB `page_frag` allocations. Larger MTUs automatically
  select a whole high-order page; MTU 9500 uses order-2 (16 KiB) pages.
  RX queues are torn down and recreated on MTU change and interface stop.
- Fixed NAPI budget/refill starvation in `mv643xx_eth_poll()`: TX cleanup
  and RX ring refill no longer consume the NAPI packet budget, the 16-packet
  per-iteration cap was removed, and the RX ring is refilled immediately
  after `rxq_process()`. This cut `rx_discard`/`rx_overrun` during a mixed
  iperf + 2 GiB REST run from ~94K/31 to ~4K/7 and raised buffered REST
  throughput.

Results on the same 7.4-rc7 kernel/rootfs/ext4 4K filesystem (host -> board):

| Path | Before (`uImage.7.4-servers`) | After page_pool + NAPI fix (`uImage.7.4-pagepool`) |
|---|---:|---:|
| `iperf3 -R` normal RX | ~620 Mbit/s | **750 Mbit/s** (runs 727-755) |
| `iperf3 -R --skip-rx-copy` | ~932 Mbit/s | 914 Mbit/s (runs 908-917) |
| restic REST no-verify, buffered splice | 39.9 MiB/s | **41.5-42.1 MiB/s** |
| restic REST no-verify, O_DIRECT 4096 | 54.4 MiB/s | **56.8-57.8 MiB/s** |

An intermediate version using one full 4 KiB order-0 page per packet
regressed buffered REST upload to ~30 MiB/s (iperf still improved to
~690-740 Mbit/s); the baseline `netdev_alloc_skb()` path already used
page-frag heads from 32 KiB `page_frag` pages, so matching that 32 KiB
page locality while still recycling through page_pool was the key to
keeping buffered splice throughput at parity and improving O_DIRECT.
MTU 1500 <-> 9000 transitions and interface down/up were exercised without
warnings or leaks. The final image is
`buildroot/output/images/ix2-200/uImage.7.4-pagepool`.

#### iperf3 re-run with perf profiling

Re-ran iperf3 on the final page_pool + NAPI-fix kernel (three 10 s runs per
direction; host -> board = RX, board -> host = TX), profiling the middle
run with `perf record -e cpu-clock -a -F 99` (~1090 samples):

| Test | Runs (Mbit/s) | Average |
|---|---|---:|
| RX normal (host -> board) | 745, 719*, 748 | 737 Mbit/s |
| RX `--skip-rx-copy` | 915, 915, 914 | 915 Mbit/s |
| TX normal (board -> host) | 927, 905, 920 | 917 Mbit/s |

`*` Profiled run; it also had 51 TCP retransmits. After the runs
`rx_errors`/`rx_dropped`/`rx_overrun` were all 0, `rx_discard` = 146, and
softnet `time_squeeze` = 2.

Perf symbols (exclusive, % of all CPU samples):

- **RX normal:** `memcpy` 37.3%, `swapper` 9.2% (idle),
  `feroceon_l2_inv_range` 7.9%, GRO ~10.1%, `mv643xx_eth_poll` 3.0%,
  `arch_sync_dma_for_device` 2.0%, `memset` 2.1%,
  `__copy_to_user_memcpy` 1.6%, `napi_build_skb` 1.2%,
  `arch_sync_dma_for_cpu` 0.5%.
- **RX `--skip-rx-copy`:** `swapper` 48.3%, `feroceon_l2_inv_range` 11.5%,
  GRO ~16%, `mv643xx_eth_poll` 5.6%, `memset` 4.2%,
  `arch_sync_dma_for_device` 3.9%, `napi_build_skb` 1.8%,
  `rxq_refill` 1.6%, `memcpy` 0.3%.
- **TX normal:** `arm_copy_from_user` 22.5%, `swapper` 24.7%,
  `feroceon_l2_clean_range` 5.7%, `txq_reclaim` 4.2%,
  `mv643xx_eth_xmit` 2.8%, `tso_build_hdr` 2.2%.

Raw samples and reports are in `/tmp/opencode/iperf_perf_reports/`.

### Additional RX optimizations (7.4-rc7 `uImage.7.4-rxopt`)

Implemented and hardware-verified five targeted fixes on top of the `page_pool`
7.4-rc7 kernel (`linux/` tree, built in `/tmp/opencode/linux-7.4-build`,
packaged as `buildroot/output/images/ix2-200/uImage.7.4-rxopt` and active as
`uImage`):

1. **Skip redundant post-DMA L2 invalidation on non-speculating Feroceon**
   (`arch/arm/include/asm/outercache.h`, `arch/arm/mm/cache-feroceon-l2.c`,
   `arch/arm/mm/dma-mapping.c`): `feroceon_l2_init()` sets
   `outer_cache.non_speculating = true` (after `disable_l2_prefetch()`), so
   `arch_sync_dma_for_cpu()` skips redundant `outer_inv_range()` and the no-op
   L1 `dmac_unmap_area` walk (preserving `PG_dcache_clean` marking for
   page-sized transfers). Also raised `MAX_RANGE_SIZE` in `cache-feroceon-l2.c`
   from 1024 to 4096 (page limit) to cut range-op loop/IRQ-mask iterations 4×
   on 32 KiB `page_pool` recycles.
2. **Convert `mv643xx_eth` RX to `napi_gro_frags()`**
   (`drivers/net/ethernet/marvell/mv643xx_eth.c`): attaches `page_pool`
   fragments directly to `napi_get_frags()` so merged TCP segments reuse
   `napi->skb` (eliminating per-packet `sk_buff`/`skb_shared_info` zeroing and
   `eth_type_trans()`), shrinks MTU 1500 `rx_frag_size` from 2048 B to 1632 B
   (20 packets per 32 KiB page with ≥88 B tail padding for `pld` safety),
   adds packet-header `prefetch()`, skips the empty `page_pool_dma_sync_for_cpu`
   call when `outer_cache.non_speculating` is true, and uses 128 B SDMA bursts
   (`RX_BURST_SIZE_16_64BIT | TX_BURST_SIZE_16_64BIT`).
3. **UP non-preempt lockless fast path in `uaccess_with_memcpy.c`**
   (`arch/arm/lib/uaccess_with_memcpy.c`): under
   `!CONFIG_SMP && !CONFIG_PREEMPTION && !CONFIG_HIGHMEM`, verifies the user
   PTE via `pte_offset_kernel()` without per-fragment `mmap_read_lock()` /
   `pte_offset_map_lock()`, falling back to `__put_user()` for missing or
   read-only pages.
4. **Trim kernel preemption, tracing, and hardening overhead** in the 7.4
   `.config`: `CONFIG_PREEMPT_VOLUNTARY=y` (disabling `CONFIG_PREEMPT_RCU` and
   `CONFIG_PREEMPTION`), `CONFIG_FTRACE=n` (removing `push {lr}; mcount`
   prologues), `CONFIG_SCHEDSTATS=n`, `CONFIG_SCHED_DEBUG=n`; Stage B further
   tested `CONFIG_ARM_PAN=n` (removing CP15 DACR `mrc`/`mcr` stalls in
   `uaccess_with_memcpy` and syscall/IRQ entry) and `CONFIG_STACKPROTECTOR=n`
   (keeping `CONFIG_PERF_EVENTS=y`, `CONFIG_KALLSYMS_ALL=y`,
   `CONFIG_LEDS_TRIGGER_NETDEV=y`).
5. **Pipelined 64-bit RX descriptor reads and 1-packet-ahead header prefetch**
   (`drivers/net/ethernet/marvell/mv643xx_eth.c`): reads `cmd_sts` + `byte_cnt`
   in a single `ldrd` (`READ_ONCE(*(const u64 *)rx_desc)`), hoists per-poll
   `stats->rx_packets`/`rx_bytes` and `work_rx_refill` updates out of the
   per-packet loop, and prefetches the next packet's two 32-byte header cache
   lines only after verifying `!(next_cmd_sts & BUFFER_OWNED_BY_DMA)`.
6. **Tested and reverted:** increasing `pld` prefetch lookahead in
   `arch/arm/lib/copy_template.S` from 124 B to 252 B slightly regressed RX
   (894 vs 899 Mbit/s avg) and was reverted; smaller `iperf3` buffers (`-l 32K`
   753 Mbit/s, `-l 16K` 689 Mbit/s) also regressed due to higher syscall rate.

Hardware results (MTU 1500, 3 × 10 s runs, middle run profiled with
`perf record -e cpu-clock -a -F 99`, reports in
`/tmp/opencode/iperf_perf_reports_rxopt{1,2,A,B}/`):

| Test | `page_pool` baseline | Stage 1 (DMA/L2 + `napi_gro_frags` + config) | Stage 2 (+ UP `uaccess` + sync skip) | Final (`uImage.7.4-rxopt`, + pipelined `ldrd` + `ARM_PAN=n` + `STACKPROTECTOR=n`) | Final + `tcp_timestamps=0` |
|---|---:|---:|---:|---:|---:|
| RX normal (host -> board) | 737 Mbit/s (745, 719*, 748) | 856 Mbit/s (871, 844*, 852) | 899 Mbit/s (906, 892*, 899) | **906 Mbit/s** (915, 900*, 903; 0 retr) | **924 Mbit/s** (925, 924, 924; 0 retr) |
| RX `-P 4` | 605 Mbit/s (6.18 baseline) | 801 Mbit/s | 827 Mbit/s | — | **844 Mbit/s** |
| RX GRO off | 557 Mbit/s (6.18 baseline) | — | 673 Mbit/s | — | — |
| RX `--skip-rx-copy` | 915 Mbit/s (915, 915, 914) | 931 Mbit/s (932, 931*, 931) | 932 Mbit/s (933, 931*, 933) | **933 Mbit/s** (932, 933*, 933) | — |
| TX normal (board -> host) | 917 Mbit/s (927, 905, 920) | 934 Mbit/s (935, 933, 933) | 933 Mbit/s (932, 934, 933) | **936 Mbit/s** (936, 936, 935; 0 retr) | — |

Perf symbols on final `uImage.7.4-rxopt`:
- **RX normal (900 Mbit/s profiled):** `memcpy` **47.3%** (~52.0% of active
  CPU), `cpuidle_enter_state` 9.2% (1 s recording tail),
  `feroceon_l2_inv_range` 4.0% (down from 7.9%), `mv643xx_eth_poll` **2.8%**
  (down from 3.8%), GRO ~9.5%, `__skb_datagram_iter` 2.1%,
  `arch_sync_dma_for_device` 1.9%, `__copy_to_user_memcpy` 1.4%
  (`pin_page_for_write`, `down_read`, `pte_offset_map_lock`, `__rcu_read_*`,
  `arch_sync_dma_for_cpu` all eliminated), `handle_softirqs` 1.3%, `memset`
  0.6% (down from 2.1%).
- **RX `--skip-rx-copy` (933 Mbit/s profiled):** `cpuidle_enter_state`
  **30.4%** (up from 19.6%), `feroceon_l2_inv_range` **3.5%** (down from
  11.5%), `memset` 1.2% (down from 4.2%).

Integrity and stability checks on final `uImage.7.4-rxopt`:
- 64 MiB random TCP RX SHA-256 verification: exact match.
- 64 MiB SATA SSD write → `sync` → `drop_caches` → read SHA-256 verification:
  exact match (`SATA_DMA_OK`).
- `eth1` MTU 1500 → 9000 → 1500 transition and GRO off/on toggle: clean,
  0 `rx_errors`/`rx_dropped`/`rx_overrun`, `softnet_stat` `time_squeeze` = 0,
  no kernel warnings.

#### `rust-restic-rest` on `uImage.7.4-rxopt`: direct vs WireGuard

Tested `rust-restic-rest` on the current `uImage.7.4-rxopt` kernel
(`7.4.0-rc7 #17`, ext4 on `/dev/sda1`) with the 1.019 GiB dataset
(1 GiB random file + 5,000 small files), `restic 0.20.0`, fresh repository
per run, `--no-verify-upload`, and restored data verified with `cmp`/`diff`.
WireGuard tunnel: host `10.200.0.1` to board `10.200.0.2`, MTU 1420.
All times in seconds; restore is the zero-copy splice path.

| Path | Upload mode | Init | Backup | Backup rate | Restore | Restore rate |
|---|---|---:|---:|---:|---:|---:|
| Direct GbE | buffered splice | 3.12 | 23.08 | **45.2 MiB/s** | 10.80 | **96.6 MiB/s** |
| Direct GbE | O_DIRECT 4096 | 3.19 | 16.31 | **64.0 MiB/s** | 10.79 | **96.7 MiB/s** |
| WireGuard | buffered splice | 3.15 | 150.01 | **6.96 MiB/s** | 105.11 | **9.93 MiB/s** |
| WireGuard | O_DIRECT 4096 | 3.07 | 111.25 | **9.38 MiB/s** | 102.54 | **10.18 MiB/s** |

The WireGuard tunnel cuts backup to 15% and restore to 10% of direct
throughput. On the tunnel, O_DIRECT upload is 35% faster than buffered
splice (9.38 vs 6.96 MiB/s), and restore reaches ~10.2 MiB/s, close to the
~9.6 MiB/s (80.5 Mbit/s) raw kernel WireGuard ceiling. Relative to the
earlier rest-server WireGuard results, `rust-restic-rest` improves
no-verify backup from 5.89 to 6.96 MiB/s (buffered) or 9.38 MiB/s
(O_DIRECT) and restore from 7.38 to ~10 MiB/s. Interface counters after
the tests showed 0 RX errors/dropped/overrun and no kernel warnings.

#### WireGuard + `rust-restic-rest` optimizations (`uImage.7.4-wgopt`, 7.4-rc7 `#19`)

Profiled raw WireGuard `iperf3` and `rust-restic-rest` over WireGuard with
`perf record -e cpu-clock -a -F 99` (reports in `/tmp/opencode/wg_prof_{base,wg1,wg2,wg3}/`),
revealing five major bottlenecks on the single-core ARMv5TE Feroceon:

1. **4.35M kernel alignment traps (`do_alignment` ~1.1% CPU):**
   `struct message_data` puts `__le64 counter` at offset 8 inside 4-byte-aligned
   `skb->data`, causing GCC to emit faulting `ldrd`/`strd` instructions on every
   RX/TX packet (`decrypt_packet+0x9c`). Fixed with `get_unaligned_le64()` /
   `put_unaligned_le64()`.
2. **ARMv5TE ChaCha20 & Poly1305 assembly (`chacha_doarm` 36–38%, `poly1305_blocks_arm` 7–14%):**
   - `lib/crypto/arm/poly1305-armv4.pl` used 16 `ldrb` + 12 `orr` per 16-byte block
     on `__ARM_ARCH__ < 7` even for 4-byte-aligned buffers. Added a 4-byte-aligned
     fast loop using `ldmia lr!, {r0-r3}`, `pld [lr, #64]`, and `ldrd` on ARMv5TE
     (cutting Poly1305 per-byte time >2×, reaching the ~5.3 c/B hardware multiplier floor).
   - `lib/crypto/arm/chacha-scalar-core.S` only enabled `ldrd`/`strd` for
     `__LINUX_ARM_ARCH__ >= 6`. Enabled `ldrd`/`strd` for 8-byte-aligned `sp`-relative
     spills/reloads on ARMv5TE (keeping safe `ldr` for `state`) plus `pld [r12, #64/#96]`
     lookahead (microbenchmarked on board: 39.52 → 41.52 MiB/s, 22.97 c/B).
   - `lib/crypto/chacha20poly1305.c`: guarded empty-AD `poly1305_update` calls in
     linear encrypt/decrypt.
3. **Per-packet `skb_cow_data` copy + 400 B stack `memset` + `sg_miter`:**
   - Moved `struct scatterlist sg[MAX_SKB_FRAGS + 8]` into `noinline` slowpaths in
     `drivers/net/wireguard/{receive.c,send.c}`, disabled `CONFIG_INIT_STACK_ALL_ZERO`
     (`CONFIG_INIT_STACK_NONE=y`), skipped zero-length padding `memset` on TX, and added
     direct `chacha20poly1305_{encrypt,decrypt}` fast paths for linear skbs and uncloned
     single-frag `pp_recycle` RX skbs from `mv643xx_eth` `napi_gro_frags()` (avoiding
     `skb_cow_data`'s per-packet `kmalloc` + 1436 B `memcpy` + `kfree`).
4. **WireGuard single-core (`!CONFIG_SMP`) workqueue & threaded-NAPI thrashing:**
   Baseline backup spent 70.7% in `kworker/*` + 11.3% in `napi/wg0-0` (`finish_task_switch`
   3.8%), and restore thrashed across 5 `kworker` threads + `napi/wg0-0` + `kthreadd`.
   - `drivers/net/wireguard/device.c`: gate `netif_threaded_enable(dev)` on `CONFIG_SMP`.
   - `drivers/net/wireguard/receive.c`: on `!CONFIG_SMP`, enqueue straight to `peer->rx_queue`
     and decrypt inline in softirq `wg_packet_rx_poll()` (bypassing `decrypt_queue` and `kworker`).
   - `drivers/net/wireguard/send.c`: on `!CONFIG_SMP`, encrypt, reset, and transmit each skb
     inline in `wg_packet_create_data()` so packets stay L1-hot into `mv643xx_eth_xmit()` and
     overlap TX DMA with encryption of subsequent GSO segments.
   - `arch/arm/lib/csumpartialcopygeneric.S`: added `pld [src, #64]` and 32-byte unrolled
     aligned loop for `csum_partial_copy_nocheck` (inner TCP checksumming during `skb_gso_segment`).
5. **`rust-restic-rest` optimizations (`src/uring.rs`, `src/server.rs`):**
   - Combined `submit_and_wait` from two `io_uring_enter` syscalls into a single
     `enter(1, 1, IORING_ENTER_GETEVENTS)` call and added `SPLICE_F_MORE` for multi-chunk sends.
   - Cached the 1 MiB `O_DIRECT` `AlignedBuf` per connection (avoiding per-upload
     `posix_memalign` + 1 MiB zero-fill + `munmap`).
   - Sent large-file HTTP headers with `MSG_MORE`, added `POSIX_FADV_SEQUENTIAL` /
     `POSIX_FADV_DONTNEED` hints on large reads, and batched buffered splice uploads
     to 256 KiB in the pipe before writing to ext4.

Incremental 256 MiB & raw WireGuard `iperf3` progression (MTU 1420):

| Stage | WG `iperf3` RX | WG `iperf3` TX | WG ping min | 256 MiB O_DIRECT Backup | 256 MiB O_DIRECT Restore | Align traps |
|---|---:|---:|---:|---:|---:|---:|
| Baseline (`#17 rxopt`) | 91.6 Mbit/s | 85.8 Mbit/s | 0.94 ms | 8.89 MiB/s (28.80 s) | 9.81 MiB/s (26.09 s) | 4,346,972 |
| Stage 1 (`#18 wg1`: crypto + align + linear/pp_recycle + `INIT_STACK_NONE`) | 127 Mbit/s | 102 Mbit/s | 0.94 ms | 12.32 MiB/s (20.78 s) | 11.35 MiB/s (22.56 s) | **0** |
| Stage 2 (`#19 wg2`: + UP WireGuard fast path + `csum_partial_copy` `pld`) | **137 Mbit/s** | **116 Mbit/s** | **0.60 ms** | 14.03 MiB/s (18.25 s) | 13.42 MiB/s (19.08 s) | **0** |
| Stage 3 (`#19 wgopt` + optimized `rust-restic-rest`) | 136 Mbit/s (0 retr) | 115 Mbit/s (0 retr) | 0.60 ms | **14.57 MiB/s (17.57 s)** | **13.50 MiB/s (18.97 s)** | **0** |

Full 1.019 GiB (`1043.5 MiB` `dataset1g`, `--no-verify-upload`, ext4 `/dev/sda1`,
all modes `cmp`/`diff` verified OK, 0 alignment traps, 0 `eth1` RX errors/drops/overruns,
0 kernel warnings):

| Path | Upload mode | Baseline Backup | Optimized Backup | Gain | Baseline Restore | Optimized Restore | Gain |
|---|---|---:|---:|---:|---:|---:|---:|
| Direct GbE | buffered splice | 45.2 MiB/s (23.08 s) | **47.43 MiB/s (22.00 s)** | +4.9% | 96.6 MiB/s (10.80 s) | **99.57 MiB/s (10.48 s)** | +3.1% |
| Direct GbE | O_DIRECT 4096 | 64.0 MiB/s (16.31 s) | **66.42 MiB/s (15.71 s)** | +3.8% | 96.7 MiB/s (10.79 s) | **97.98 MiB/s (10.65 s)** | +1.3% |
| **WireGuard** | **buffered splice** | 6.96 MiB/s (150.01 s) | **14.23 MiB/s (73.32 s)** | **+104.5%** | 9.93 MiB/s (105.11 s) | **13.77 MiB/s (75.80 s)** | **+38.7%** |
| **WireGuard** | **O_DIRECT 4096** | 9.38 MiB/s (111.25 s) | **15.35 MiB/s (67.96 s)** | **+63.6%** | 10.18 MiB/s (102.54 s) | **14.09 MiB/s (74.06 s)** | **+38.4%** |

On `uImage.7.4-wgopt`, `chacha_doarm` + `poly1305_blocks_arm` now account for
~50–60% of total CPU during WireGuard transfers (Poly1305 at the ~5.3 c/B
hardware multiplier floor; the 22.97 c/B ChaCha20 "floor" was later found not
to be the true Feroceon limit — see explicit-rotate section below), with
`wg-crypt` kworkers, `napi/wg0-0`, `finish_task_switch`, and `do_alignment`
eliminated from the hot path. At this stage the active TFTP image was
`buildroot/output/images/ix2-200/uImage` (copy of `uImage.7.4-wgopt`, 4.78 MiB).

#### ChaCha20 explicit rotates on ARMv5TE (`uImage.7.4-chacharot`, 7.4-rc7 `#31`)

Microbenchmarked the exact in-kernel WireGuard primitives with a small kernel
module calling `chacha20_crypt`, `poly1305_*`, `chacha20poly1305_encrypt/decrypt`,
`blake2s_*`, and `curve25519*` directly (pinned to `performance` governor at
1.0 GHz, 250 ms per point). ALU probes showed the key Feroceon `88FR131`
property: an `add`/`eor` with a shifted-register operand costs **2 cycles**,
while an explicit rotate (`mov/ror r, r, #n`) costs **1 cycle**.

The existing `chacha-scalar-core.S` kept rows `b`/`d` in rotated representation
to fold rotates into every ALU op (636 shifted ALU ops per 64-byte block).
That is optimal on cores where shifted operands are free, but on ARMv5TE it
made ChaCha20 take 22.9–23.8 c/B. In commit `c65a737de4b6`, ARMv5
(`__LINUX_ARM_ARCH__ < 6`) now uses canonical state with explicit `ror`
instructions instead (ARMv6+ retains the original implicit-rotate form).
RFC 8439 ChaCha20 block and HChaCha20 test vectors both PASS in the kernel.

Kernel crypto microbenchmark (`/tmp/opencode/wgbench_result.txt` vs
`/tmp/opencode/wgbench_result_chacharot.txt`):

| Primitive | Size | Old c/B | New c/B | Old MiB/s | New MiB/s | Throughput gain |
|---|---:|---:|---:|---:|---:|---:|
| ChaCha20 | 1024 B | 22.97 | **18.00** | 41.52 | **52.99** | +27.6% |
| ChaCha20 | 1420 B | 23.78 | **18.62** | 40.10 | **51.21** | +27.7% |
| ChaCha20 | 4096 B | 22.88 | **17.90** | 41.68 | **53.27** | +27.8% |
| ChaCha20 | 16384 B | 22.96 | **17.97** | 41.54 | **53.06** | +27.8% |
| Poly1305 | 1420 B | 5.31 | 5.33 | 179.54 | 179.04 | unchanged |
| ChaCha20-Poly1305 enc | 1420 B | 30.61 | **25.24** | 31.15 | **37.79** | +21.3% |
| ChaCha20-Poly1305 dec | 1420 B | 30.64 | **25.23** | 31.12 | **37.79** | +21.4% |
| ChaCha20-Poly1305 enc | 4096 B | 28.19 | **23.14** | 33.83 | **41.21** | +21.8% |
| ChaCha20-Poly1305 enc | 16384 B | 27.85 | **22.83** | 34.24 | **41.77** | +22.0% |

At MTU 1420, AEAD encrypt/decrypt dropped from **43.47 / 43.51 µs** per packet
to **35.83 / 35.83 µs**; the crypto-only one-way ceiling rose from ~261 to
~317 Mbit/s. BLAKE2s and Curve25519 are unchanged (Curve25519 generic fiat32:
2.245 ms/op, ~4.5 ms initiator / ~6.7 ms responder handshake CPU cost;
BLAKE2s-256 148 B: 6.75 µs, large-buffer ~32 c/B).

Raw WireGuard `iperf3` over MTU 1420 (baseline `#30` vs new `#31`, 10 s,
same host/board setup, profiles in `/tmp/opencode/wg_prof_{base,chacharot}/`):

| Direction | Metric | Baseline `#30` | New `#31` | Gain |
|---|---|---:|---:|---:|
| host -> board (RX) | iperf3 | 137 Mbit/s sender / 136 receiver | **152 / 150 Mbit/s** | **~+10%** |
| host -> board | `wg0` RX packets/10s | 124,418 | **137,340** | +10.4% |
| board -> host (TX) | iperf3 | 114 Mbit/s | **125 Mbit/s** | +9.6% |
| board -> host | `wg0` TX packets/10s | 104,753 | **114,449** | +9.3% |
| RX | CPU busy | 90.2% | 90.8% | — |
| TX | CPU busy | 91.2% | 91.2% | — |

`perf record -e cpu-clock -a -F 99`:

| Direction | Symbol | Baseline `#30` | New `#31` |
|---|---|---:|---:|
| RX | `chacha_doarm` | 47.76% | **41.77%** |
| RX | `poly1305_blocks_arm` | 9.75% | 11.09% |
| RX | `memcpy` | 8.86% | 10.08% |
| TX | `chacha_doarm` | 46.52% | **39.91%** |
| TX | `poly1305_blocks_arm` | 8.18% | 8.41% |
| TX | `csum_partial_copy_nocheck` | 7.06% | 8.18% |
| TX | `arm_copy_from_user` | 6.28% | 6.39% |

With crypto faster, the same ~90–91% CPU busy time buys ~10% more packets/s;
the remaining time is now dominated by non-crypto stack work (`memcpy`, GRO,
checksums, copies). Active TFTP image:
`buildroot/output/images/ix2-200/uImage` (copy of `uImage.7.4-chacharot`).

#### Marvell CESA hardware offload: OpenSSL, TLS, and IPsec (CPU vs CESA vs kTLS)

Tested on `7.4-rc7` (`uImage.7.4-ipsec2` with `XFRM_USER`/`INET_ESP`/`CRYPTO_SEQIV`/
`CRYPTO_ECHAINIV` enabled and `AF_ALG_CRYPTOAPI_MASK` temporarily cleared to `0` for
userspace `AF_ALG` benchmarking; reverted afterward). Also discovered and fixed a
`DMA_BIDIRECTIONAL` L2 cache coherency bug in `arch/arm/mm/dma-mapping.c`
(`arch_sync_dma_for_cpu()` must only skip post-DMA invalidation for `DMA_FROM_DEVICE`,
not `DMA_BIDIRECTIONAL`, since `arch_sync_dma_for_device()` only cleans L2 for
bidirectional mappings such as CESA in-place encryption).

**Why stock userspace OpenSSL cannot use CESA on mainline Linux 7.4:**
1. **Hardware limits:** Kirkwood 88F6281 CESA v1 registers `cbc(aes)` / `ecb(aes)`
   (`mv-cbc-aes`, priority 300), DES/3DES, and MD5/SHA-1/HMAC-SHA1 (`mv-hmac-sha1`,
   priority 0). It has **no AES-CTR, AES-GCM, AES-CCM, ChaCha20, or SHA-256**.
2. **Mainline Linux 7.4 `AF_ALG` blocks hardware drivers:** `include/crypto/if_alg.h`
   defines `AF_ALG_CRYPTOAPI_MASK = (CRYPTO_ALG_ASYNC | CRYPTO_ALG_ALLOCATES_MEMORY |
   CRYPTO_ALG_KERN_DRIVER_ONLY)`, filtering out every `marvell-cesa` driver even when
   `AF_ALG` is enabled.
3. **OpenSSL 3.6.2 on musl:** Buildroot compiles OpenSSL 3.6.2 with `no-engine` and
   `-DOPENSSL_NO_ASYNC` (musl lacks `ucontext`), so legacy `afalg`/`devcrypto` engines
   are absent, and OpenSSL 3 ships no upstream `AF_ALG` provider.
4. **TLS 1.3 & kTLS:** Both require AEAD ciphers (AES-GCM/CCM/ChaCha20-Poly1305); CBC
   is forbidden in TLS 1.3 and unsupported by Linux kTLS.

**Raw OpenSSL 3 EVP throughput (custom `AF_ALG` CESA provider `cesa.so` with `AF_ALG_CRYPTOAPI_MASK=0`):**

| Algorithm & Backend | 1 KiB | 4 KiB | 16 KiB | 64 KiB |
|---|---:|---:|---:|---:|
| EVP AES-128-CBC CPU (`default`) | 14.20 MB/s | 14.47 MB/s | 14.17 MB/s | 14.17 MB/s |
| **EVP AES-128-CBC CESA (`cesa` AF_ALG)** | 8.33 MB/s | **17.98 MB/s** | **27.70 MB/s (1.95×)** | **31.90 MB/s (2.25×)** |
| EVP AES-256-CBC CPU (`default`) | 10.72 MB/s | 10.88 MB/s | 10.70 MB/s | 10.71 MB/s |
| **EVP AES-256-CBC CESA (`cesa` AF_ALG)** | 7.27 MB/s | **17.64 MB/s** | **21.06 MB/s (1.97×)** | **27.17 MB/s (2.54×)** |
| OpenSSL `AES-128-GCM` CPU | 7.48 MB/s | — | 7.87 MB/s | — |
| OpenSSL `ChaCha20-Poly1305` CPU | 30.93 MB/s | — | 31.21 MB/s | — |

**TLS throughput over GbE (16 KiB records, 8 s per direction, `perf` reports in `/tmp/opencode/tls_prof/`):**

| Protocol / Cipher / Backend | RX (host → board) | TX (board → host) | CESA IRQs (RX / TX) |
|---|---:|---:|---:|
| TLS 1.2 `ECDHE-ECDSA-AES128-SHA` (CPU) | 7.0 MiB/s (58.7 Mbit/s) | 7.1 MiB/s (59.1 Mbit/s) | 0 / 0 |
| TLS 1.2 `ECDHE-ECDSA-AES128-SHA` (CESA `AF_ALG`) | **8.7 MiB/s (73.2 Mbit/s)** (+25%) | **8.5 MiB/s (70.8 Mbit/s)** (+20%) | 4,562 / 4,330 |
| TLS 1.3 `TLS_AES_128_GCM_SHA256` (CPU) | 6.0 MiB/s (50.1 Mbit/s) | 6.3 MiB/s (52.6 Mbit/s) | 0 / 0 |
| TLS 1.3 `TLS_AES_128_GCM_SHA256` (kTLS) | 4.0 MiB/s (33.1 Mbit/s) | 4.1 MiB/s (34.0 Mbit/s) | 0 / 0 |
| **TLS 1.3 `TLS_CHACHA20_POLY1305_SHA256` (CPU)** | **16.0 MiB/s (133.9 Mbit/s)** | **18.1 MiB/s (151.9 Mbit/s)** | 0 / 0 |
| TLS 1.3 `TLS_CHACHA20_POLY1305_SHA256` (kTLS) | 13.2 MiB/s (110.4 Mbit/s) | 14.5 MiB/s (121.4 Mbit/s) | 0 / 0 |

**IPsec ESP transport mode over GbE (10 s `iperf3`, `perf` reports in `/tmp/opencode/ipsec_prof/`):**

| Tunnel / Cipher / Backend | RX (host → board) | TX (board → host) | Ping min RTT | CESA IRQs (RX / TX) |
|---|---:|---:|---:|---:|
| IPsec AES-128-CBC + HMAC-SHA1 (CPU, CESA unbound) | 48.0 Mbit/s | 37.4 Mbit/s | 0.453 ms | 0 / 0 |
| IPsec AES-128-CBC (CESA) + HMAC-SHA1 (CPU) | **80.1 Mbit/s** (+67%) | **45.2 Mbit/s** (+21%) | 0.856 ms | 7,870 / 34,766 |
| IPsec AES-128-GCM (CPU) | 29.0 Mbit/s | 25.3 Mbit/s | 0.407 ms | 0 / 0 |
| IPsec ChaCha20-Poly1305 (CPU) | 97.4 Mbit/s | 61.8 Mbit/s | 0.455 ms | 0 / 0 |
| **WireGuard ChaCha20-Poly1305 (CPU, `wgopt`)** | **137 Mbit/s** | **116 Mbit/s** | **0.600 ms** | 0 / 0 |

**Profiling summary:**
- **CESA TLS 1.2 RX (73.2 Mbit/s):** AES-CBC is completely offloaded, leaving
  `cpuidle_enter_state` 13.1% (synchronous wait per 16 KiB record), userspace SHA-1
  HMAC (~25–30%), and `AF_ALG` copy/DMA/switch overhead (`memcpy` 4.0%,
  `arm_copy_from_user` 2.5%, `finish_task_switch` 2.5%, `mv_cesa_dma_*` 2.0%, L1/L2
  cache sync 2.3%).
- **CESA IPsec RX (80.1 Mbit/s):** AES-CBC (`__aes_arm_decrypt` 40.5% on CPU) drops
  to 0%, leaving CPU `sha1_block_data_order` 31.1%, `cpuidle_enter_state` 11.8%
  (1,323 TCP retrs under queue pressure; TDMA chained ~9 pkts/IRQ = 7,870 IRQs),
  `memcpy` 4.3%, `csum_partial` 4.0%, `mv_cesa_*` + `dma_pool_alloc` 3.0%.
- **CESA IPsec TX (45.2 Mbit/s):** `sha1_block_data_order` 22.7%, `finish_task_switch`
  8.9% (34,766 IRQs = 1 IRQ/packet async callback + `xfrm_trans_queue_net` 1.7% +
  `mv_cesa_*` 3.3% + `dma_pool_alloc` 1.4%), `cpuidle_enter_state` 3.7%.
- **Conclusion (stock mainline CESA):** Stock CESA provides a modest speedup over CPU
  for legacy AES-CBC (+20–25% TLS 1.2, +67% IPsec RX / +21% IPsec TX), but CPU
  ChaCha20-Poly1305 wins in both TLS 1.3 (134–152 Mbit/s) and WireGuard (137/116 Mbit/s).

#### Marvell CESA driver & IPsec optimizations (`uImage.7.4-cesaopt`, 7.4-rc7 `#25`–`#26`)

Comparing mainline `drivers/crypto/marvell/cesa/` against the 88F6281 Functional
Specifications (`tclk` = `crypto` = 200 MHz, single 20-cycle/block non-pipelined AES
core, single 2 KiB SRAM, serial TDMA→AES→TDMA ceiling ~38–48 MB/s) and the Marvell
Feroceon SDK revealed seven major driver bottlenecks, all implemented and verified on
real hardware (`drivers/crypto/marvell/cesa/{cesa.h,cesa.c,tdma.c,cipher.c,hash.c,aead.c}`,
`net/xfrm/xfrm_input.c`):

1. **Native single-pass hardware `authenc(hmac(sha1),cbc(aes))` (`aead.c`, priority 4000):**
   Uses 88F6281 `CRYPTO_THEN_MAC` (encrypt) and `MAC_THEN_CRYPTO` (decrypt) in one
   SRAM/TDMA pass with a compact 128 B `op_ctx` layout (`desc` `0x00`, AES key `0x20`,
   IV `0x40`, HMAC inner/outer IV `0x50`/`0x68`, HW digest `0x80`, data `0xa0..0x7ff` =
   1888 B unfragmented / 1856 B chunks up to 65535 B), pre-built per-SA templates via
   `hmac_sha1_preparekey()`, and `CRYPTO_ALG_NEED_FALLBACK` for unaligned/edge cases.
   Eliminates software `sha1_block_data_order` completely (previously 31.1% RX / 22.7% TX CPU).
2. **Hard IRQ + immediate engine rearm + `HI_SOFTIRQ` tasklet (`cesa.c`):**
   Replaced `devm_request_threaded_irq()` (`irq/40-f1030000` kthread) with a hard IRQ
   handler that harvests completed chains into a lock-light `done_ring`, kicks the next
   queued TDMA chain immediately before leaving IRQ, and runs cleanup/callbacks in
   `tasklet_hi_schedule()`. Also skipped Orion-only `CESA_SA_FPGA_INT_STATUS` writes on
   TDMA SoCs.
3. **TDMA Outstanding Read Enable (`CESA_TDMA_OUT_RD_EN`, `0x30840` bit 4) + single-init MMIO (`tdma.c`):**
   Enabled 2 outstanding MBus reads (as in Marvell SDK for Kirkwood) and cached
   `CESA_TDMA_CONTROL` / `CESA_SA_CFG` configuration once instead of 6 MMIO accesses per kick.
4. **Pre-allocated cached descriptor/op pools + 384 B contiguous `mv_cesa_fast_slot` (`cesa.c`, `tdma.c`, `aead.c`, `cipher.c`):**
   Replaced per-chunk uncached `dma_pool_zalloc`/`free` with O(1) cached freelists and a
   contiguous 384 B fast slot (`op_ctx` + 8 TDMA descriptors) for single-chunk IPsec and
   ≤1920 B cipher requests (1 alloc, 1 `dma_sync_single_for_device(..., DMA_BIDIRECTIONAL)`
   for Feroceon L1 clean+invalidate, 1 free). Bumped engine queue depth 128 → 256.
5. **Trimmed redundant `skcipher` TDMA transfers (`cipher.c`):**
   Shrank chunk-0 `op_ctx` DMA from 128 B → 80 B (`CESA_SA_SKCIPHER_OP_SIZE`), skipped
   identical-length middle-chunk `TDMA_OP` descriptors (34 → 2 ops per 64 KiB), and
   removed the 128 B SRAM→DRAM IV readback DMA (`mv_cesa_dma_add_result_op`), reading the
   CBC next-IV from ciphertext instead.
6. **Softirq BH reinjection for async IPsec (`net/xfrm/xfrm_input.c`):**
   Switched `xfrm_trans_queue_net()` from `schedule_work()` (`system_wq` kworker) to
   `queue_work(system_bh_wq, ...)` so async decrypted TCP ACKs avoid 34k kworker context
   switches on single-core ARMv5TE.

**Raw `AF_ALG` verification & throughput (bit-exact vs OpenSSL; `AF_ALG` bypass reverted after benchmark):**

| Algorithm & Backend | 1 KiB | 4 KiB | 16 KiB | 64 KiB |
|---|---:|---:|---:|---:|
| EVP AES-128-CBC CESA (baseline `#21`) | 8.33 MB/s | 17.98 MB/s | 27.70 MB/s | 31.90 MB/s |
| **EVP AES-128-CBC CESA (optimized `#26`)** | **9.92 MB/s (+19%)** | **22.56 MB/s (+26%)** | **32.82 MB/s (+19%)** | **34.75 MB/s (+9%)** |
| EVP AES-256-CBC CESA (baseline `#21`) | 7.27 MB/s | 17.64 MB/s | 21.06 MB/s | 27.17 MB/s |
| **EVP AES-256-CBC CESA (optimized `#26`)** | **9.40 MB/s (+29%)** | **21.20 MB/s (+20%)** | **28.23 MB/s (+34%)** | **34.06 MB/s (+25%)** |
| `authenc(hmac(sha1),cbc(aes))` 2-pass (`ad=8` fallback ≥4K) | — | 9.66 MB/s | 9.66 MB/s | 10.41 MB/s |
| **`authenc(hmac(sha1),cbc(aes))` CESA 1-pass HW** | **8.62 MB/s** (1440 B: **11.11 MB/s**) | **16.88 MB/s (+75%)** | **21.74 MB/s (2.25×)** | **26.04 MB/s (2.50×)** |

**IPsec ESP transport mode over GbE (10 s `iperf3`, `perf` reports in `/tmp/opencode/ipsec_prof_opt2/`):**

| Stage / Cipher / Backend | RX (host → board) | TX (board → host) | RX TCP Retr | Ping min RTT |
|---|---:|---:|---:|---:|
| IPsec AES-128-CBC + HMAC-SHA1 (CPU) | 47.9 Mbit/s | 37.9 Mbit/s | 0 | 0.341 ms |
| IPsec AES-128-CBC + HMAC-SHA1 (CESA baseline `#21`) | 80.1 Mbit/s | 45.2 Mbit/s | 1,323 | 0.856 ms |
| IPsec AES-128-CBC + HMAC-SHA1 (CESA opt Round 1 `#25`) | 176 Mbit/s | 73.3 Mbit/s | 1,347 | **0.470 ms** |
| **IPsec AES-128-CBC + HMAC-SHA1 (CESA opt Round 2 `#26`)** | **179–181 Mbit/s (+124%)** | **83.0–83.1 Mbit/s (+84%)** | **0** | 0.535 ms |
| WireGuard ChaCha20-Poly1305 (CPU, `wgopt` reference) | 137 Mbit/s | 116 Mbit/s | 0 | 0.600 ms |

- **TLS 1.2 `ECDHE-ECDSA-AES128-SHA` (CESA `AF_ALG`, 16 KiB records):** RX 73.2 → **75.2 Mbit/s**,
  TX 70.8 → **77.6 Mbit/s** (+9.6% on `#25`; `mv_cesa_*` dropped completely below 0.8% in `perf`,
  leaving userspace OpenSSL SHA-1 and synchronous 1-record `cpuidle` 12.7–13.0% as the bottleneck).
- **Optimized IPsec `perf` summary (`#26`):** `sha1_block_data_order` (31.1% RX / 22.7% TX) and
  `dma_pool_alloc` dropped to **0%**; IPsec TX `finish_task_switch` dropped **8.87% → 0.67%** (-13×);
  total `mv_cesa_*` CPU is only **5.0%** at 181 Mbit/s RX and **3.3%** at 83.1 Mbit/s TX.
  With hardware single-pass `authenc`, **CESA IPsec RX (181 Mbit/s, 0 retr) is now 3.74× CPU AES-CBC
  and 32% faster than optimized WireGuard (137 Mbit/s)**.

#### `rust-restic-rest` backup: direct vs WireGuard vs IPsec/CESA (`7.4-rc7 #26`)

Measured on the current `7.4-rc7 #26` kernel (`uImage.7.4-rxopt` + optimized
CESA `authenc(hmac(sha1),cbc(aes))` and WireGuard fast paths), same 1.019 GiB
dataset, fresh repo per run, `--no-verify-upload`, CPU governor default.
IPsec is ESP transport mode with AES-128-CBC + HMAC-SHA1 (96-bit truncation),
with the CESA driver bound (`f1030000.crypto`); WireGuard is the kernel
ChaCha20-Poly1305 tunnel at MTU 1420. Table entries are single backups (init
3.1–3.2 s each); IPsec runs confirmed CESA activity via IRQ deltas.

| Path | Upload mode | Backup time | Rate | Rate relative to direct | Notes |
|---|---|---:|---:|---:|---|
| Direct GbE | buffered splice | 22.48 s | **46.42 MiB/s** | 100% | — |
| Direct GbE | O_DIRECT 4096 | 16.59 s | **62.90 MiB/s** | 100% | +35% vs buffered |
| IPsec/CESA | buffered splice | 66.01 s | **15.81 MiB/s** | 34% | CESA 336,267 IRQs |
| IPsec/CESA | O_DIRECT 4096 | 54.19 s | **19.26 MiB/s** | 31% | CESA 234,972 IRQs |
| WireGuard | buffered splice | 75.63 s | **13.80 MiB/s** | 30% | — |
| WireGuard | O_DIRECT 4096 | 70.47 s | **14.81 MiB/s** | 24% | +7% vs buffered |

IPsec/CESA is **15% faster than WireGuard** for buffered backup and **30%
faster** for O_DIRECT backup. O_DIRECT improves backup throughput on all
paths: +35% direct, +22% IPsec/CESA, +7% WireGuard. A repeat IPsec O_DIRECT
backup took 54.00 s (19.32 MiB/s); WG O_DIRECT and IPsec O_DIRECT repositories
were restored and verified with `cmp`/`diff`. No kernel warnings or eth1 errors
appeared during the runs.

### WireGuard crypto microbenchmarks & ARMv5TE Feroceon optimizations (`7.4-rc7 #31–#33`)

Microbenchmarked all WireGuard kernel crypto primitives (`wgbench.ko`) and Feroceon
88SV131 instruction timings at fixed **1.000 GHz** (`performance` governor) on the
ix2-200, then implemented and verified five ARMv5TE / AEAD optimizations across
`lib/crypto/` (`uImage.7.4-wgcrypto2`, `#33`):

**Feroceon 88SV131 microarchitectural timings (hardware-measured at 1.000 GHz):**
- Single-issue scalar core: plain `add`/`eor`/`ror` = **1.00 cyc/op** (1-cycle bypass);
  shifted-register ALU (`add`/`eor ..., ror/lsr #imm`) = **2.00 cyc/op**.
- Multiplier: `umull`/`mul` = **1.00 cyc/op** with no early termination (identical from
  2-bit to 32-bit operands); `umlal` has **3-cycle accumulate latency** (`3.00 cyc/op`
  same accumulator, `1.50 cyc/op` 2-way ping-pong, **1.00 cyc/op** 3-way or when
  interleaving 1 `ldr`/`mul`/`add` per 2-way pair).
- L1D load/store: `ldrd` (8 B aligned) = **1.00 cyc** (3-cycle load-use latency),
  `ldm4`/`stm4` = **3.00 cyc**, `ldm8` = **5.00 cyc**, `pld` = **1.00 cyc**;
  consecutive `strd` to the same cache line stalls (~25 cyc/op).
- ChaCha20 20-round core has a hard **960-cycle** single-issue ALU floor (+40 swap
  ops = **1,000 cyc**; measured `1,018 cyc` pure permute, `1,146 cyc` full 64 B block).
- 1-pass tiled ChaCha20+Poly1305 at 1420 B / 4096 B measured **slower** than 2-pass on
  both L1-hot and cold 4 MiB rings because 1420 B already stays L1D-resident (16 KiB).
  On cold memory, out-of-place ChaCha20 is 6.6–7.3% faster than in-place (no-write-allocate
  L1D avoids dirty evictions).
- **16 KiB L1I sensitivity:** An intermediate build (`#32`) with a separate 4.1 KiB
  `chacha20_keystream32_arm` and 4× duplicated Poly1305 loop bodies (`1,448 B`) regressed
  live WireGuard `iperf3` to 145 / 121 Mbit/s despite faster `wgbench.ko`; folding the
  32 B keygen into `chacha_doarm` (0 extra `_chacha_permute` code) and compacting
  `poly1305_blocks_arm` to `712 B` (`#33`) restored L1I locality (+8 / +7 Mbit/s).

**Optimizations implemented (`linux/` commits `c65a737de4b6` + `3cb28262916e..84457985d0a5`):**
1. Explicit rotates in `chacha-scalar-core.S` (`c65a737de4b6`): +27.7% ChaCha20.
2. Feroceon-scheduled `poly1305_blocks_arm` (`poly1305-armv4.pl`): precomputes `s1..s3`
   once per call, interleaves loads/muls into 2-way `umlal` bubbles, fuses `adc` for `h4`,
   keeps a single compact aligned loop (`712 B`), plus aligned `ldmia`/`stm` fast paths in
   `poly1305_block_init` and `poly1305_emit`.
3. Explicit rotates + 8 B-aligned `ldrd` in `blake2s-core.S`.
4. `chacha-scalar-core.S`: `stmia`/`str` prologue, fixed `x4..x7` load-use scheduling &
   `pld` offsets, aligned `<= 32 B` fast tail (no 64 B stack spill), and shared `IN == NULL`
   32 B keygen path (`chacha20_keystream32()`).
5. `chacha20poly1305.c` + `poly1305_final_aead()`: uses `chacha20_keystream32()`, single-call
   tail-pad + lengths finalization with inline zeroing (no `ZERO_PAGE` / `memset`), and
   direct `chacha_init_aead()`.

**Kernel primitive microbenchmarks (`wgbench.ko`, L1-hot, 1.000 GHz):**

| Primitive | Size | `#30` (pre-rot) | `#31` (+ChaCha rot) | `#33` (all opts) | Gain vs `#30` | Gain vs `#31` |
|---|---:|---:|---:|---:|---:|---:|
| `chacha20_stream` | 64 B | 40.29 MB/s | 50.38 MB/s | **50.20 MB/s** | +24.6% | −0.4% |
| | 1420 B | 42.05 MB/s | 53.70 MB/s | **53.86 MB/s** | +28.1% | +0.3% |
| | 4096 B | 43.70 MB/s | 55.86 MB/s | **55.91 MB/s** | +27.9% | +0.1% |
| `poly1305` | 64 B | 64.27 MB/s | 61.81 MB/s | **66.79 MB/s** | +3.9% | **+8.1%** |
| | 1420 B | 188.75 MB/s | 187.74 MB/s | **208.31 MB/s** | +10.4% | **+11.0%** |
| | 4096 B | 209.48 MB/s | 209.05 MB/s | **234.27 MB/s** | +11.8% | **+12.1%** |
| | 16 KiB | 213.84 MB/s | 213.79 MB/s | **239.37 MB/s** | +11.9% | **+12.0%** |
| `chacha20poly1305_enc` | 32 B | 7.00 MB/s | 7.95 MB/s | **9.07 MB/s** | +29.6% | **+14.1%** |
| | 64 B | 13.69 MB/s | 15.68 MB/s | **17.31 MB/s** | +26.4% | **+10.4%** |
| | 1420 B | 32.68 MB/s | 39.63 MB/s | **41.11 MB/s** (34.54 µs) | **+25.8%** | **+3.8%** |
| | 4096 B | 35.48 MB/s | 43.21 MB/s | **44.39 MB/s** | +25.1% | **+2.7%** |
| `chacha20poly1305_dec` | 1420 B | 32.63 MB/s | 39.63 MB/s | **41.11 MB/s** (34.55 µs) | **+26.0%** | **+3.7%** |
| `blake2s_256` | 64 B | 25.73 MB/s | 25.73 MB/s | **30.06 MB/s** | +16.8% | **+16.8%** |
| | 1420 B | 30.10 MB/s | 30.10 MB/s | **36.50 MB/s** | +21.3% | **+21.3%** |
| | 4096 B | 31.52 MB/s | 31.52 MB/s | **38.28 MB/s** | +21.5% | **+21.5%** |
| `blake2s_keyed16` | 64 B | 13.65 MB/s | 13.65 MB/s | **16.09 MB/s** | +17.9% | **+17.9%** |
| `curve25519` (base / DH) | — | 2.245 ms/op | 2.245 ms/op | **2.245 ms/op** (445 ops/s) | — | — |

**Live WireGuard `iperf3` over GbE (MTU 1420, 10 s TCP `-P 1`, `perf` in `/tmp/opencode/wg_prof_wgcrypto2/`):**

| Stage | RX (host → board) | TX (board → host) | TX Steady (s 1–9) |
|---|---:|---:|---:|
| `#30` (`wgopt` + `AF_PACKET` fix, pre-explicit-rot) | ~136 Mbit/s | ~106 Mbit/s | ~109 Mbit/s |
| `#31` (+ ChaCha20 explicit rotates) | 152 / 150 Mbit/s | 125 Mbit/s (0 retr) | 129–130 Mbit/s |
| `#33` (+ Poly1305, BLAKE2s, ChaCha tail, AEAD fast path) | 155 / 153 Mbit/s | 128 Mbit/s (0 retr) | 132–133 Mbit/s |
| **`#35` default (`+ POLY1305_RSIZE=1 + aligned memneq_16 + csum pld`)** | **156 / 153 Mbit/s** | **129 Mbit/s (0 retr)** | **133–134 Mbit/s** |
| **`#35` tuned (`eth1 gro off` + `tcp_timestamps=0`)** | **163 / 162 Mbit/s** (peaks 166) | **136 Mbit/s (0 retr)** | **135–136 Mbit/s** |

Follow-up commits (`35a2e7992996..a720af760603`, `#35`, `uImage.7.4-wgopt3`):
- Restricting `CRYPTO_LIB_POLY1305_RSIZE=9` to `ARM && KERNEL_MODE_NEON` shrank
  `poly1305_desc_ctx` by 168 B on ARMv5, cutting TX `memset` **1.91% → 1.01%** in `perf`
  and boosting 32/64 B `poly1305` **+5.4–5.8%** (1420 B `209.79 MB/s`).
- Aligned 4-word `__crypto_memneq_16()` shaved ~75–80 ns/decrypt (`chacha20poly1305_dec`
  64 B **+4.3%**, 1420 B **41.28 MB/s**) and dropped `__crypto_memneq` below 0.4% on RX.
- Tested & ruled out: disabling `wg0` TX offloads (`tx/sg/gso off`: 132 → 123 Mbit/s) and
  `skb_gso_segment(NETIF_F_SG)` + out-of-place TX encrypt (`#34`: 128 → 124 Mbit/s due to
  Feroceon no-write-allocate L1D causing `poly1305_blocks_arm` L1D misses, 8.3% → 11.2%).

`perf` on `#35` default (99 Hz `cpu-clock`, 0 lost samples, `/tmp/opencode/wg_prof_wgopt3/`):
- **RX (90.7% CPU):** `chacha_doarm` 43.2%, `poly1305_blocks_arm` 11.8%, `memcpy` 9.1%,
  `memset` 1.8%, `decrypt_packet` 1.6%, `inet_gro_receive` 1.6%, `wg_packet_rx_poll` 1.4%.
- **TX (91.2% CPU):** `chacha_doarm` 42.9%, `poly1305_blocks_arm` 8.4%,
  `arm_copy_from_user` 7.0%, `csum_partial_copy_nocheck` 6.5%, `feroceon_l2_clean_range` 1.9%,
  `memset` 1.0%; `poly1305_update`/`init`/`emit`, `__crypto_memneq`, and
  `__chacha20poly1305_decrypt` all dropped below 0.4%.

### IPsec ESP-null + CESA HMAC-SHA1 (`7.4-rc7 #37–#38`, `uImage.7.4-espnull`)

Added a dedicated MAC-only CESA AEAD driver (`authenc(hmac(sha1),ecb(cipher_null))`,
driver `mv-authenc-hmac-sha1-ecb-cipher-null`, priority 4000) in
`linux/drivers/crypto/marvell/cesa/{aead.c,cesa.c,cesa.h}` and enabled `CONFIG_CRYPTO_NULL=y`.
The driver uses `CESA_SA_DESC_CFG_OP_MAC_ONLY | CESA_SA_DESC_CFG_MACM_HMAC_SHA1` with the
compact 96 B hash SRAM layout (1920 B single-chunk, 4 TDMA descriptors in `mv_cesa_fast_slot`),
zero SRAM→DRAM payload writeback, and `DMA_TO_DEVICE`-only mapping for in-place IPsec packets
(eliminating post-DMA L1/L2 payload invalidation on both RX and TX).

**Raw `iperf3` TCP over GbE (MTU 1500, 10 s `-P 1`, ESP transport mode):**

| Tunnel / Cipher / Backend | RX (host → board) | TX (board → host) | Min RTT | CESA IRQs (RX / TX) |
|---|---:|---:|---:|---:|
| **IPsec ESP-null + CESA HMAC-SHA1 (`eth1 gro off`, `ts=0`)** | **208 / 205 Mbit/s** (0 retr) | **92.8 / 92.7 Mbit/s** (0 retr) | — | — |
| **IPsec ESP-null + CESA HMAC-SHA1 (default)** | **193 / 191 Mbit/s** (2 retr) | **88.9 / 88.8 Mbit/s** (0 retr) | **0.338 ms** | 117,322 / 117,809 |
| IPsec ESP-null + CPU HMAC-SHA1 (CESA unbound) | 112 / 110 Mbit/s (109 retr) | 70.8 / 70.7 Mbit/s (0 retr) | 0.299 ms | 0 / 0 |
| IPsec AES-128-CBC + CESA HMAC-SHA1 (same kernel) | 180 / 179 Mbit/s (0 retr) | 84.2 / 84.1 Mbit/s (0 retr) | 0.358 ms | 67,016 / 113,302 |

**`rust-restic-rest` 1.019 GiB (`1043.5 MiB`) backup & restore (`--no-verify-upload`, ext4, `cmp`-verified):**

| Mode | Backup | Backup rate | Restore | Restore rate | CESA IRQs (backup / restore) |
|---|---:|---:|---:|---:|---:|
| **ESP-null + CESA, O_DIRECT (`eth1 gro off`, `ts=0`)** | **50.31 s** | **20.74 MiB/s** | **95.57 s** | **10.92 MiB/s** | 516,796 / 1,150,718 |
| ESP-null + CESA, O_DIRECT (default) | 52.20 s | **19.99 MiB/s** | 96.75 s | **10.79 MiB/s** | 563,108 / 1,149,524 |
| ESP-null + CESA, buffered splice (default) | 62.22 s | **16.77 MiB/s** | — | — | 608,383 / — |

Profiling (`perf record -e cpu-clock -a -F 99`):
- CESA completely eliminates CPU `sha1_block_data_order` (**50.5% → 0%**) and drops `cpuidle`
  from 10.5% (AES-CBC) to **5.6% (`iperf3` RX) / 0% (restic backup)**.
- Remaining RX/backup ceiling is 100% per-packet Linux IPsec/TCP CPU overhead: `memcpy` 12.8%,
  software inner TCP `csum_partial` + `skb_checksum` 7.5–9.7% (`esp4` resets `CHECKSUM_NONE`),
  non-GRO IP/XFRM/TCP ~30%, and CESA/DMA mapping ~9%.
- TX/restore is serialized at ~1 packet per CESA IRQ (1.15M IRQs for 1 GiB restore;
  `handle_softirqs` 9.34%) due to lack of ESP GSO/batching, plus out-of-place `pfrag` copy on
  zero-copy `splice` GET (`!esp->inplace`).

### Plaintext (unencrypted) tunneling protocols (`7.4-rc7 #39`, `uImage.7.4-tunnels`)

Enabled `CONFIG_NET_IPIP=y`, `CONFIG_NET_IPGRE_DEMUX=y`, `CONFIG_NET_IPGRE=y`,
`CONFIG_NET_FOU=y`, `CONFIG_NET_FOU_IP_TUNNELS=y`, `CONFIG_VXLAN=y`, and `CONFIG_GENEVE=y`
to benchmark unencrypted kernel tunnels (for workloads like restic that already encrypt and
authenticate blobs client-side) over MTU 1500 GbE (8 s `iperf3 -P 1` + `perf`):

| Protocol | Encap / MTU | RX (host → board) | TX (board → host) | Min RTT | Main RX bottleneck (`perf`) |
|---|---|---:|---:|---:|---|
| Direct GbE (same kernel) | none / 1500 | **869 / 865 Mbit/s** | **907 / 906 Mbit/s** | 0.164 ms | `memcpy` + GRO |
| **FOU (IPIP over UDP)** | 28 B / 1472 | **680 / 675 Mbit/s** (0 retr) | **390 / 390 Mbit/s** | 0.277 ms | `memcpy` 36.5% (NIC UDP csum + GRO) |
| **GUE (IPIP over GUE/UDP)** | 32 B / 1468 | **671 / 667 Mbit/s** (0 retr) | **400 / 400 Mbit/s** | 0.272 ms | `memcpy` 35.5% (NIC UDP csum + GRO) |
| SIT (IPv6-in-IPv4) | 20 B / 1480 | 546 / 541 Mbit/s | 401 / 401 Mbit/s | 0.240 ms | software `csum_partial` (~24%) |
| IPIP (IPv4-in-IPv4) | 20 B / 1480 | 545 / 542 Mbit/s | 405 / 405 Mbit/s | 0.247 ms | software `csum_partial` **24.5%** |
| GRE (IPv4-in-GRE) | 24 B / 1476 | 536 / 530 Mbit/s | 407 / 407 Mbit/s | 0.241 ms | software `csum_partial` **23.9%** |
| VXLAN (L2-over-UDP) | 50 B / 1450 | 331 / 326 Mbit/s (177 retr) | 333 / 333 Mbit/s | 0.295 ms | `do_alignment` traps **50.8%** |
| GENEVE (L2-over-UDP) | 50 B / 1450 | 324 / 319 Mbit/s (172 retr) | 332 / 332 Mbit/s | 0.310 ms | `do_alignment` traps **48.6%** |
| IPsec ESP-null + `digest_null` | 20 B / 1480 | 236 / 233 Mbit/s (107 retr) | 124 / 124 Mbit/s | 0.313 ms | no RX GRO / no TX GSO + XFRM |

**`rust-restic-rest` 1.019 GiB (`1043.5 MiB`) O_DIRECT backup & splice restore (`--no-verify-upload`, ext4, `cmp`-verified):**

| Tunnel | Backup | Backup rate | Restore | Restore rate |
|---|---:|---:|---:|---:|
| **FOU (IPIP over UDP)** | **17.61 s** | **59.25 MiB/s** | **27.43 s** | **38.04 MiB/s** |
| **IPIP (IPv4-in-IPv4)** | **20.31 s** | **51.37 MiB/s** | **26.53 s** | **39.34 MiB/s** |

Key findings on ARMv5TE Kirkwood:
- **FOU/GUE beat raw IPIP/GRE by +25% on RX (680 vs 545 Mbit/s):** `mv643xx_eth` only
  hardware-verifies TCP/UDP checksums (`LAYER_4_CHECKSUM_OK`), so raw IPIP/GRE spend ~24–27%
  CPU in software `csum_partial`, whereas wrapping IPIP in UDP hits NIC checksum offload plus
  full UDP/TCP GRO (`csum_partial` drops to 2.9%), reaching **59.25 MiB/s** restic backup
  (**89% of bare GbE** and **~3.9× WireGuard**).
- **VXLAN/GENEVE are halved by ARMv5 alignment traps:** the inner 14-byte Ethernet header
  makes inner IPv4/TCP headers 2-byte misaligned, spending **48.6–50.8%** of total CPU in
  `do_alignment` / `do_DataAbort`.
- **TX across all L3 tunnels caps at ~390–407 Mbit/s** because `mv643xx_eth` lacks
  encapsulated TSO and falls back to software GSO (`skb_segment` + `csum_partial`).

### Full restic backup/restore over FOU and WireGuard with `xor_dio` v2 (`7.4-rc7 #10`)

Measured the complete `rust-restic-rest` workflow (restic 0.20.0 on the host,
fresh repository and fresh host restic cache per operation, fresh restore target,
`--no-verify-upload`, 1.019 GiB / 1043.5 MiB dataset = 1 GiB random file +
5,000 × 4 KiB random files; every restore verified with `diff -r` and the
5,001-file count) on the current `uImage.7.4-xordio-v2` kernel (`#10`, ext4
`/dev/sda1`, governor `performance`, rebuilding `xor_dio.ko` for `#10`).
Tunnels were FOU IPIP over UDP port 5555 at MTU 1472 (`10.100.0.1` ↔
`10.100.0.2`) and kernel WireGuard at MTU 1420 (`10.200.0.1` ↔
`10.200.0.2`).

Raw tunnel reference (`iperf3 -P 1 -t 10` and `ping -c 5`):

| Path | Encap / MTU | RX host → board | TX board → host | Ping min/avg RTT |
|---|---|---:|---:|---:|
| Direct GbE | none / 1500 | **932.4 Mbit/s** | **941.1 Mbit/s** | 0.106 / 0.123 ms |
| FOU | IPIP/UDP 28 B / 1472 | **782.3 Mbit/s** | **414.0 Mbit/s** | 0.148 / 0.233 ms |
| WireGuard | ChaCha20-Poly1305 / 1420 | **158.9 Mbit/s** | **132.4 Mbit/s** | 0.297 / 0.351 ms |

The `#10` RX ring/coalescing changes also raise raw FOU RX from 680 to
782 Mbit/s vs the earlier `#39` kernel; FOU TX remains software-encap limited
at ~414 Mbit/s. Restic full-matrix results (medians of 3 timed runs for direct
and FOU; 1 timed run for WireGuard, confirmed by the profiled run; restore is
the same io_uring splice GET path regardless of the server's upload mode):

| Path | Upload mode | `trust_pp_pages` | Backup | Backup rate | Restore | Restore rate |
|---|---|---:|---:|---:|---:|---:|
| Direct GbE | buffered splice | 0 | 20.89 s | **49.95 MiB/s** | 10.64 s | **98.08 MiB/s** |
| Direct GbE | `--direct-io` | 0 | 14.37 s | **72.62 MiB/s** | 10.65 s | **97.98 MiB/s** |
| Direct GbE | `--direct-xor` safe | 0 | 11.67 s | **89.42 MiB/s** | 10.63 s | **98.17 MiB/s** |
| Direct GbE | `--direct-xor` fast | 1 | 11.53 s | **90.51 MiB/s** | 10.57 s | **98.73 MiB/s** |
| FOU | buffered splice | 0 | 23.10 s | **45.17 MiB/s** | 27.42 s | **38.06 MiB/s** |
| FOU | `--direct-io` | 0 | 16.70 s | **62.49 MiB/s** | 27.35 s | **38.15 MiB/s** |
| FOU | `--direct-xor` safe | 0 | 13.98 s | **74.65 MiB/s** | 27.33 s | **38.18 MiB/s** |
| FOU | `--direct-xor` fast | 1 | 14.36 s | **72.67 MiB/s** | 27.55 s | **37.88 MiB/s** |
| **WireGuard** | buffered splice | 0 | 70.97 s | **14.70 MiB/s** | 68.36 s | **15.27 MiB/s** |
| **WireGuard** | `--direct-io` | 0 | 61.58 s | **16.95 MiB/s** | 67.08 s | **15.56 MiB/s** |
| **WireGuard** | `--direct-xor` safe | 0 | 60.81 s | **17.16 MiB/s** | 67.88 s | **15.37 MiB/s** |

One early FOU `--direct-io` restore run hit a restic `Load(...) request timeout`
retry on a single blob and took 303.12 s; the other runs were 27.3–27.4 s, so
that run is excluded from the median above. All repos/restores were verified
byte-for-byte; no kernel warnings or eth1 RX errors/drops/overruns appeared.

Observations:

- **`xor_dio` helps every path's backup.** vs buffered splice it raises direct
  backup **+81%** (49.95 → 90.51 MiB/s), FOU **+65%** (45.17 → 74.65 MiB/s,
  ~83% of direct), and WireGuard **+17%** (14.70 → 17.16 MiB/s). For FOU this
  turns the earlier plaintext O_DIRECT result (59.25 MiB/s) into a much faster
  ~75 MiB/s tunnel backup.
- **`trust_pp_pages=1` is not worth the risk end-to-end:** direct `--direct-xor`
  changed only +1.2% (89.42 → 90.51) and FOU `--direct-xor` was −2.7% within
  run noise. Keep the safe default `trust_pp_pages=0`; WireGuard must use 0
  because in-place decrypt dirties page_pool pages.
- **FOU restore is ~39% of direct** (~38 MiB/s / ~300 Mbit/s payload) because
  TX falls back to software encapsulated GSO/segmentation and checksums.
- **WireGuard backup/restore are ~19% / ~16% of direct**, matching the raw
  tunnel ceiling (132–159 Mbit/s, ~15–19 MiB/s). `xor_dio` recovers most of
  the server-side upload CPU, leaving WireGuard crypto as the limit.

#### Perf profiles (`perf record -e cpu-clock -a -F 99`, 8 s window, 0 lost samples)

Profiles were taken with the unstripped `rest-prof` binary during a separate
run per path/mode (profiled throughput was slightly lower because `perf`
start/stop overhead overlaps short transfers; full reports in
`logs/tunnel-perf/`, summary in `logs/tunnels-perf-summary.txt`):

| Path / operation / mode | CPU busy | Top exclusive symbols (% of all CPU samples) |
|---|---:|---|
| Direct backup, buffered | ~99% | `memcpy` 23.3, `get_page_from_freelist` 9.7, `ata_scsi_queuecmd` 2.9, `mv643xx_eth_poll` 2.3, `mark_buffer_dirty` 2.1, `__filemap_add_folio` 2.0, GRO ~6; 5× `iou-wrk` ~71%, `kswapd0` 7.3% |
| Direct backup, `--direct-xor` fast | ~59% (swapper 41%) | `cpuidle_enter_state` 40.8 (idle), `mv_xor_memcpy_batch` 4.8, `ata_scsi_queuecmd` 3.7, `feroceon_l2_inv_range` 2.6, `inet_gro_receive` 2.4, `dev_gro_receive` 2.3, `mv643xx_eth_poll` 2.1, `tcp_gro_receive` 2.0, `splice_to_pipe` 1.9, `xor_dio_splice_write` 1.8, `mv_chan_slot_cleanup` 1.5 |
| Direct restore | ~50% (swapper 45–51%) | `cpuidle_enter_state` 44.5 (idle), `txq_reclaim` 3.6, `ata_scsi_queuecmd` 3.1, `feroceon_l2_clean_range` 3.1, `__remove_mapping` 2.5, `memcpy` 2.4, `mv643xx_eth_xmit` 2.4; 5× `iou-wrk` ~32–38% |
| FOU backup, buffered | ~99% | `memcpy` 20.4, `get_page_from_freelist` 6.8, `ata_scsi_queuecmd` 3.0, `feroceon_l2_inv_range` 1.8, GRO/UDP ~6.5, page-cache writeback ~4; 5× `iou-wrk` ~71%, `kswapd0` 6.2%, kworkers ~12%, `ksoftirqd/0` 3.9% |
| FOU backup, `--direct-xor` fast | ~75% (swapper 24.6%) | `cpuidle_enter_state` 24.3 (idle), `mv_xor_memcpy_batch` 5.3, `inet_gro_receive` 3.4, `feroceon_l2_inv_range` 2.9, `mv643xx_eth_poll` 2.9, `ata_scsi_queuecmd` 2.6, `csum_partial` 2.6, `xor_dio_splice_write` 2.6, `dev_gro_receive` 2.4, UDP GRO/lookup ~3.3, `xor_dio_actor` 1.3; `rest-prof` 64.5% (kernel time in splice/XOR syscalls) |
| FOU restore (buf/xor) | ~100% | `memcpy` 18.7–19.1, `csum_partial` 11.4–12.0, `handle_softirqs` 2.8–3.0, `skb_segment` 2.9–3.1, `tcp_gso_segment` 1.6–2.0, `inet_gso_segment` ~1.0, `ata_scsi_queuecmd` 1.9–2.5, `mv643xx_eth_xmit` 2.1–2.4, `feroceon_l2_clean_range` 2.0–2.1, `memset` 0.9–2.1, `skb_copy_bits` 1.3–1.5; 5× `iou-wrk` ~95% |
| WireGuard backup, buffered | ~100% | `chacha_doarm` 32.1, `memcpy` 15.2, `poly1305_blocks_arm` 9.5, `wg_packet_rx_poll` 1.7, `decrypt_packet` 1.4, `memset` 1.1; 5× `iou-wrk` ~78%, `ksoftirqd/0` 7.1%, kworkers/`kswapd0` ~11% |
| WireGuard backup, `--direct-xor` safe | ~100% | `chacha_doarm` 36.1, `poly1305_blocks_arm` 11.3, `memcpy` 10.0, `dev_gro_receive` 1.7, `decrypt_packet` 1.5, `memset` 1.5, `wg_packet_rx_poll` 1.2, `mv643xx_eth_poll` 1.1; `rest-prof` 88.9%, `ksoftirqd/0` 7.3% |
| WireGuard restore (buf/xor) | ~100% | `chacha_doarm` 38.5–39.5, `poly1305_blocks_arm` 7.1–9.4, `csum_partial_copy_nocheck` 6.3–7.0, `memset` 1.6, `feroceon_l2_clean_range` 1.5–1.6, `ip_finish_output2`/`iptunnel_xmit`/`wg_xmit` ~1–1.4; 5× `iou-wrk` ~97–98% |

Interpretation:

- **Direct `--direct-xor` backup has CPU headroom** (~59% busy in the profiled
  8 s window with 41% swapper idle) and replaces the buffered path's page-cache
  costs (`iou-wrk` splice workers + `memcpy`/`get_page_from_freelist`/`kswapd`).
- **FOU XOR backup still has ~25% idle**, but adds UDP GRO/lookup and
  `csum_partial` (~2.6%) and reaches ~75% busy; its limit is the
  software-encapsulated RX path plus per-file upload work, not the disk.
- **FOU restore saturates the core** in software GSO/checksum/copy
  (`skb_segment`, `tcp_gso_segment`, `csum_partial`, `memcpy`) with no idle
  time, explaining the ~38 MiB/s ceiling.
- **WireGuard is CPU-saturated in both directions**: ChaCha20-Poly1305 alone is
  ~46–48% of all samples (plus `csum_partial_copy_nocheck` ~7% on restore and
  ~10–15% `memcpy` on RX). `xor_dio` removes the page-cache/splice overhead on
  backup so the remaining limit is crypto + network stack.

### Cleaned-up 7.4.0 kernel + spinning HDD: FOU and WireGuard restic benchmarks

Re-ran the same full restic workflow on the cleaned-up Buildroot-built
`7.4.0 #1` kernel (`image.itb`, local `linux` ix2-200 branch at
`29ef590ac7a5`; XFS/CIFS/NFS/SMB/CESA-IPsec paths trimmed, `eth0` naming) and
on a spinning disk instead of the SSD:

- Disk: **WDC WD20EFRX-68EUZN0 (WD Red 2 TB, 5400 rpm, `rotational=1`)** on
  SATA II at 3.0 Gbit/s; `/dev/sda1` is **XFS v5** (`crc=1`, `reflink=1`,
  `rmapbt=1`, `bigtime=1`, 4 KiB blocks, label `DATA`), mounted `/mnt/hdd`;
  repository at `/mnt/hdd/repo`.
- Kernel module `xor_dio.ko` was rebuilt against
  `buildroot/output/build/linux-ix2-200` (vermagic `7.4.0`), same
  `rust-restic-rest` release/profiling binaries, governor `performance`.
- Same dataset (1.019 GiB / 1043.5 MiB), fresh repo + fresh host restic cache
  per operation, `--no-verify-upload`, fresh restore target, every restore
  verified with `diff -r` and the 5,001-file count. 3 timed runs for direct/FOU;
  WireGuard values combine timed runs and the profiled confirmation runs.

Raw tunnel reference (`iperf3 -P 1 -t 10`, `ping -c 5`; previous SSD `#10`
values in parentheses):

| Path | Encap / MTU | RX host → board | TX board → host | Ping min/avg RTT |
|---|---|---:|---:|---:|
| Direct GbE | none / 1500 | **932.0 Mbit/s** (932.4) | **941.1 Mbit/s** (941.1) | 0.110 / 0.196 ms |
| FOU | IPIP/UDP 28 B / 1472 | **802.5 Mbit/s** (782.3) | **424.5 Mbit/s** (414.0) | 0.181 / 0.307 ms |
| WireGuard | ChaCha20-Poly1305 / 1420 | **160.6 Mbit/s** (158.9) | **134.5 Mbit/s** (132.4) | 0.283 / 0.478 ms |

The cleaned config/rename costs no tunnel throughput; FOU RX and WireGuard RX
are slightly higher than the previous `#10` kernel.

Restic full matrix on the spinning XFS HDD (medians):

| Path | Upload mode | `trust_pp_pages` | Backup | Backup rate | Restore | Restore rate |
|---|---|---:|---:|---:|---:|---:|
| Direct GbE | buffered splice | 0 | 23.41 s | **44.58 MiB/s** | 13.31 s | **78.40 MiB/s** |
| Direct GbE | `--direct-io` | 0 | 30.68 s | **34.01 MiB/s** | 12.67 s | **82.36 MiB/s** |
| Direct GbE | `--direct-xor` safe | 0 | 31.03 s | **33.63 MiB/s** | 13.08 s | **79.78 MiB/s** |
| Direct GbE | `--direct-xor` fast | 1 | 31.33 s | **33.31 MiB/s** | 12.60 s | **82.82 MiB/s** |
| FOU | buffered splice | 0 | 24.50 s | **42.59 MiB/s** | 27.46 s | **38.00 MiB/s** |
| FOU | `--direct-io` | 0 | 31.59 s | **33.03 MiB/s** | 27.25 s | **38.29 MiB/s** |
| FOU | `--direct-xor` safe | 0 | 29.46 s | **35.42 MiB/s** | 27.21 s | **38.35 MiB/s** |
| FOU | `--direct-xor` fast | 1 | 30.31 s | **34.43 MiB/s** | 27.17 s | **38.41 MiB/s** |
| **WireGuard** | buffered splice | 0 | 68.00 s | **15.35 MiB/s** | 68.69 s | **15.19 MiB/s** |
| **WireGuard** | `--direct-io` | 0 | 60.41 s | **17.27 MiB/s** | 67.63 s | **15.43 MiB/s** |
| **WireGuard** | `--direct-xor` safe | 0 | 61.59 s | **16.94 MiB/s** | 68.02 s | **15.34 MiB/s** |

Observations: SSD vs spinning HDD:

- **The HDD is now the direct/FOU backup limit, and it reverses the upload-mode
  ranking.** On the SSD `--direct-xor` was ~2× buffered splice (90.5 vs
  49.95 MiB/s direct; 74.65 vs 45.17 MiB/s FOU). On the WD Red HDD the buffered
  page-cache path is fastest (44.58 MiB/s direct, 42.59 MiB/s FOU), while
  `--direct-io` and `--direct-xor` drop to ~33–35 MiB/s. With 5 concurrent
  restic connections, 512 KiB/1 MiB `O_DIRECT` writes interleave across WIP pack
  files plus per-file `fsync()`/barrier on a 5400 rpm disk, causing seek/barrier
  stalls; the buffered path absorbs writes in page cache and XFS writeback
  coalesces them. `trust_pp_pages=1` again gives no gain on HDD (~±2% noise).
- **Direct restore drops from ~98 to ~78–83 MiB/s** on the HDD (CPU ~47–53%
  idle), matching the disk's sequential/restic blob-read rate rather than the
  network or server CPU.
- **FOU restore (~38 MiB/s) and WireGuard backup/restore (~15–17.3 MiB/s) are
  unchanged** from the SSD run: both tunnels saturate the ARMv5 core
  (software-encap GSO/checksums for FOU TX, ChaCha20-Poly1305 for WireGuard),
  so the 2 TB HDD feeds them easily. WireGuard buffered backup/restore are
  ~15.3/15.2 MiB/s; `--direct-io` 17.3/15.4; `--direct-xor` 16.9/15.3.
- New clean kernel config (`eth0`, XFS built-in, unused IPsec/CESA/NFS/SMB
  removed) preserves all previous tunnel/network numbers and crypto profiles.

#### Single restic connection vs 5 parallel (`-o rest.connections=1`, direct GbE)

Tested on the same HDD/XFS setup with 2 runs per mode (raw log:
`logs/tunnels-hdd-conn1-results.txt`):

| Upload mode | 1-conn backup | 5-conn backup | 1-conn restore | 5-conn restore |
|---|---:|---:|---:|---:|
| buffered splice | 33.77 MiB/s | **44.58 MiB/s** | 61.73 MiB/s | **78.40 MiB/s** |
| `--direct-io` | **39.98 MiB/s** | 34.01 MiB/s | 62.69 MiB/s | **82.36 MiB/s** |
| `--direct-xor` safe | **48.06 MiB/s** | 33.63 MiB/s | 61.77 MiB/s | **79.78 MiB/s** |
| `--direct-xor` fast | **48.58 MiB/s** | 33.31 MiB/s | 62.38 MiB/s | **82.82 MiB/s** |

A single connection is faster **for backup only with O_DIRECT/XOR on the
spinning HDD**: `--direct-xor` rises from ~33.6 to ~48 MiB/s (+43%) and
`--direct-io` from ~34 to ~40 MiB/s (+18%), because serializing the pack writes
eliminates HDD seeks between the 5 concurrent WIP files. Buffered backup is
still faster with 5 connections (page cache/writeback batching), and restore is
always faster with 5 connections (~62 vs ~80–83 MiB/s) because multiple
connections hide per-blob HTTP/HDD latency and increase read queue depth.
Use `-o rest.connections=1` only for `--direct-xor`/`--direct-io` **backup** on
this HDD; keep the default 5 for buffered uploads and restores.

#### XFS I/O during backup and `--direct-syncfs` optimization

Instrumented one 1.019 GiB backup with `/proc/fs/xfs/stat` and
`/sys/block/sda/stat` deltas (details/raw stats in
`logs/xfs-hdd-io-probe.txt` and `logs/xfs-hdd-sync-optimization.txt`):

- Restic uploads **62 data pack files** (~1.095 GB total with headers) for the
  1 GiB dataset. On the HDD this is ~2,140,000 512-byte write sectors.
- Per pack, the server creates a temp file `O_DIRECT`, optionally
  `fallocate()`s it, writes it with 512 KiB async XOR/O_DIRECT writes, then
  `fsync(file)`, `rename()`, and `fsync(parent dir)`. `file.set_len()` handles
  the final unaligned tail.
- `--direct-prealoc` cuts XFS extent metadata dramatically:
  `extent_alloc` allocated extents 2156 → 66 (~1/file), `blk_map` writes
  4314 → 2325, `trans` 10895 → 6865, `log` blocks 5072 → 3448, `rmapbt` ops
  48930 → 17781. End-to-end gain was hidden on the HDD because disk barriers
  and seeks dominate (CPU is mostly idle in the profile).
- **The dominant XFS cost is log barriers:** each `fsync` triggers an XFS log
  write using `REQ_PREFLUSH | REQ_FUA`, which produces **2 ATA cache-flush
  requests** per log write. With 2 fsyncs per pack (file + dir), the backup
  issues **~244–264 flush requests** for 62 files. On 5 connections,
  `flush_ticks` alone reached ~19.7 s of a 29.8 s backup (and 4.1 s of a 20.8 s
  single-connection backup); five concurrent flushes also wait far longer
  (avg ~75 ms vs ~17 ms).
- **HDD seeks from 5 concurrent direct streams:** `write_ticks` was 123 s
  (sum of request service times) and `io_ticks` 28.4 s on 5 connections vs
  14–17 s / 15.5 s on one connection, for the same 1.095 GB. This is why
  5-conn direct-XOR is ~34 MiB/s while 1-conn is ~47–50 MiB/s.

Measured optimizations (direct GbE, HDD, `--direct-xor --direct-prealoc`):

| Configuration | 5-conn backup | 1-conn backup | Flush I/Os (5-conn) |
|---|---:|---:|---:|
| Baseline (`fsync(file)` + `fsync(dir)`) | 33.4–35.0 MiB/s | 46.8–50.2 MiB/s | 244–258 |
| `staging_kb=1024` / `2048` | 32.3 / 34.1 MiB/s | 51.1 / 50.6 MiB/s | 261 / 247 |
| scheduler `bfq` / `none` / `mq-deadline` | 35.0 / 34.4 / 33.4 MiB/s | — | 253 / 244 / 258 |
| **`--direct-syncfs`** (one `syncfs` after rename) | **41.5–44.0 MiB/s** | **53.3–55.1 MiB/s** | **~131** |
| skip all file+dir sync (unsafe upper bound) | 62.7 MiB/s | 67.1 MiB/s | 7–9 |

- Added **`--direct-syncfs`** (now **on by default**, with
  `--no-direct-syncfs` to restore the old behavior) and made
  **`--direct-prealoc`** on by default (`--no-direct-prealoc` to disable):
  for O_DIRECT uploads it skips the separate `fsync(file)` + `fsync(dir)` pair
  and performs one `syncfs(repo_root)` after `rename()`. On XFS this writes one
  log record with PREFLUSH/FUA, halving the flush barrier count while keeping
  the file data, inode metadata, and directory entry durable before the HTTP
  200 (verified by a full backup + restore + `diff -r` / 5,001-file check at
  both 5 and 1 connections). `--no-direct-syncfs` is available because
  `syncfs` flushes the whole filesystem and may be undesirable on a shared FS.
- `staging_kb=1024` gives a small/noisy ~9% single-connection gain, no 5-conn
  gain; scheduler choice and prealloc are not the bottleneck. Group-commit
  experiments with `rest.connections=5` only reduced flushes to ~111–131
  because restic's five connections dephase; lockstep batches would stall the
  fastest connections. Keeping 5-connection durability near the skip-both
  upper bound would require deferring data-blob syncs until an index/snapshot
  barrier (a protocol semantics change), not recommended as a default.

#### Full HDD optimization sweep: client, server, `xor_dio`, and XFS vs ext4 (`logs/hdd-tuning-results.txt`)

Systematically tested all HDD bottlenecks on the same WD Red 2 TB 5400 rpm
drive (`7.4.0 #1`, direct GbE, 1.019 GiB dataset, `--no-verify-upload`, cold
restores after `echo 3 > /proc/sys/vm/drop_caches`, key runs verified
byte-for-byte with `diff -rq` + 5,001-file count):

1. **Client `--pack-size` (no server changes, default XFS `agcount=4`):**
   Raising restic `--pack-size` from `16` → `32` → `64` → `128` MiB cut pack
   count `63 → 33 → 18 → 10` and lifted 5-conn `--direct-xor` from
   **38.64 → 46.34 → 50.51 → 54.78 MiB/s**, 1-conn `--direct-xor` from
   **56.40 → 59.21 → 63.12 → 65.17 MiB/s**, and 5-conn buffered splice from
   **45.99 → 51.56 → 51.75 → 54.64 MiB/s**.
2. **XFS mount & block-layer tuning (no reformat):**
   - Mounting XFS with `noatime,inode32,logbufs=8,logbsize=256k,allocsize=64m,largeio`
     lifted 5-conn `p64` `--direct-xor` from **50.51 → 57.48 MiB/s** and
     buffered `p64` from **51.75 → 55.07 MiB/s**.
   - `mq-deadline` beat `bfq` and `none` (`55.86` vs `54.37`/`52.67` buffered `p64`).
   - Raising `vm.dirty_background_bytes=48M / dirty_bytes=96M` **regressed**
     buffered `p16` (`47.00 → 39.81 MiB/s`) due to synchronous `fsync` stalls;
     `dirty_background_ratio=5 / dirty_ratio=40` was neutral/slightly better
     (`55.86` vs `55.07`).
   - Restore `read_ahead_kb` sweep (`256`..`8192` KiB) peaked at **`4096` KiB**
     (**83.06 MiB/s** vs `73.87` at 256 KiB and `80.92` at 8192 KiB); increasing
     `rest.connections` to 8–10 gave no gain over 5.
3. **Server (`rust-restic-rest`) and `xor_dio` optimizations (ablation on tuned XFS `agcount=4`, 5 client conns):**
   - **Buffered tail + `FALLOC_FL_KEEP_SIZE` (`--direct-buffered-tail`, now default ON):**
     Eliminated all 64 hidden 4 KiB HDD reads (`rIO=64/1984ms → 0/0ms`) caused by
     `ftruncate()` (`iomap_truncate_page()`) shrinking padded O_DIRECT tails;
     `p16` 5-conn `--direct-xor` rose **43.01 → 47.30 MiB/s**.
   - **Single-AG `repo/.tmp/` staging (`--tmp-dir`, now default ON):**
     Creating `Kind::Data` temp files in `repo/.tmp/` instead of `data/00..ff/`
     keeps pack extents contiguous in AG 0 (outermost tracks) instead of seeking
     across all AGs; `p16` rose **47.30 → 54.15 MiB/s**, `p64` jumped to
     **70.71 MiB/s**, and cold HDD restores rose from **~81 → 92–95.9 MiB/s**.
   - **Server-side write serialization (`--max-concurrent-writes 1`):**
     Serializes large `Data` writes while keeping 5 client connections open for
     pipelining and full-speed 5-conn restores: `p16` `syncfs` rose to
     **61.00 MiB/s** (restore **95.88 MiB/s**), `p64` to **77.37 MiB/s**, and
     `p128` to **79.31 MiB/s**. Explicitly forcing `SO_RCVBUF=2M` broke Linux
     TCP autotuning (4–6 MiB/s) and was removed.
   - **Sync modes (`--sync-mode group` and `--sync-mode barrier`):**
     Fixed-tick group-commit `syncfs` (`--sync-mode group --group-sync-ms 30 --group-sync-batch 5`)
     lifted buffered `p16` from **46.51 → 55.43 MiB/s** (`+19%`, restore
     **95.80 MiB/s**) and `p64` to **57.22 MiB/s**. Opt-in `--sync-mode barrier`
     (defers `syncfs` to `index/`/`snapshots/`/`keys/`/`config`) lifted `p64`
     `maxw=1` `--direct-xor` to **84.39 → 89.03 MiB/s**.
   - **`xor_dio` 2 MiB staging (`XD_MAX_STAGING_PAGES=512`, matching `--xor-batch-kb`):**
     `staging_kb=1024`/`2048` (`max_inflight=1`) lifted `p64` `maxw=1` `syncfs`
     from **77.37 → 80.08 MiB/s** and `barrier` from **84.39 → 89.03 MiB/s**.
     `max_inflight=2` regressed barrier writes to ~60 MiB/s (keep default `1`).
4. **Filesystem format comparison on `/dev/sda1` (1.8 TiB HDD, 5 client conns):**

| Filesystem & format/mount | `buf p16 group30` | `buf p64 syncfs` | `xor1M p16 maxw1 syncfs` | `xor1M p64 maxw1 syncfs` | `xor2M p64 maxw1 barrier` | Restore (cold) |
|---|---:|---:|---:|---:|---:|---:|
| **XFS `agcount=2, log agnum=0, reflink=0, rmapbt=0`** (3-run medians) | **57.08 MiB/s** | **56.51 MiB/s** | **66.09 MiB/s** | **80.85 MiB/s** (xor2M: **83.28**) | **86.89 MiB/s** (p128: **87.59**) | **93.6–96.3 MiB/s** |
| XFS `agcount=2, reflink=0, rmapbt=0` (default log AG) | 56.38 MiB/s | 57.19 MiB/s | 67.72 MiB/s | 78.59 MiB/s | 87.18 MiB/s | 86.3–97.0 MiB/s |
| ext4 default (`-m 0`, `noatime`) | 37.95 MiB/s | 47.82 MiB/s | 42.52 MiB/s | 60.72 MiB/s | 69.34 MiB/s | 89.9–94.0 MiB/s |
| ext4 `noatime,buffered_iomap` | 42.26 MiB/s | 54.65 MiB/s | 42.35 MiB/s | 58.20 MiB/s | 69.18 MiB/s | 89.2–93.0 MiB/s |
| ext4 `buffered_iomap,data=writeback,commit=60` | 43.63 MiB/s | 53.22 MiB/s | 42.86 MiB/s | 58.87 MiB/s | 62.67 MiB/s | 90.9–94.8 MiB/s |
| ext4 `bigalloc -C 65536 -T largefile4` + `buffered_iomap` | 50.88 MiB/s | 54.41 MiB/s | 43.60 MiB/s | 59.94 MiB/s | 70.27 MiB/s | 87.3–94.4 MiB/s |

- `mkfs.xfs -d agcount=1` is rejected on 1.8 TiB (max XFS AG size is 1 TiB), so
  `agcount=2` is the minimum. Adding `-l agnum=0` places the internal journal
  in AG 0 alongside the `.tmp/`-allocated data extents, raising full-durability
  `xor2M p64 maxw1 syncfs` to a **83.28 MiB/s** median (vs 33.63 MiB/s
  baseline, **2.48× faster**, with **94.09 MiB/s** cold restore).
- `ext4` suffered 627–858 metadata bitmap reads on buffered `p16` (fixed by
  `bigalloc -C 65536 -T largefile4`, raising `buf p16` from 37.95 → 50.88 MiB/s),
  and still did ~2× as many flushes and +800–1000 extra writes vs XFS on
  `O_DIRECT`/`xor_dio`. `/dev/sda1` was left cleanly formatted with the winning
  `mkfs.xfs -f -d agcount=2 -l agnum=0 -m reflink=0,rmapbt=0 -L DATA` layout.

#### Perf profiles (cleaned kernel + HDD, 8 s window, 0 lost samples)

Profiles taken with `perf record -e cpu-clock -a -F 99 -- sleep 8` starting
~1 s into each operation with the unstripped `rest-prof` binary; raw reports in
`logs/tunnel-perf-hdd/`, summary in `logs/tunnels-hdd-perf-summary.txt`:

| Path / operation / mode | CPU busy | Top exclusive symbols (% of all CPU samples) |
|---|---:|---|
| Direct backup, buffered | ~79% (swapper 21.2%) | `cpuidle_enter_state` 20.7 (idle), `memcpy` 23.1, `get_page_from_freelist` 4.3, `ata_scsi_queuecmd` 2.8, `dev_gro_receive` 2.1, `__remove_mapping` 2.0, `mv643xx_eth_poll` 2.0, `__filemap_add_folio` 1.9, `tcp_gro_receive` 1.9, `feroceon_l2_inv_range` 1.6; 5× `iou-wrk` ~62%, kworker/writeback ~8%, `kswapd0` 3.5%, `rest-prof` 3.0% |
| Direct backup, `--direct-xor` fast | ~31% (swapper 68.8%) | `cpuidle_enter_state` 64.9 (idle), `mv_xor_memcpy_batch` 4.0, `ata_scsi_queuecmd` 2.3, `mv643xx_eth_poll` 1.6, `feroceon_l2_inv_range` 1.5, `dev_gro_receive` 1.4, `xor_dio_splice_write` 1.3, `inet_gro_receive` 1.1, `feroceon_l2_clean_range` 1.0; `rest-prof` 25.1% |
| Direct restore (buf/xor) | ~47–53% (swapper 47–53%) | `cpuidle_enter_state` 31.4–34.7 (idle), `feroceon_l2_clean_range` 4.2–4.4, `ata_scsi_queuecmd` 4.0, `txq_reclaim` 3.3–3.5, `copy_page` 3.3 (buf), `mv643xx_eth_xmit` 2.8, `__filemap_add_folio` 2.2–2.6, `__remove_mapping` 2.7–2.9, `memcpy` 2.3–2.9; 5× `iou-wrk` ~32%, `rest-prof` ~13% |
| FOU backup, buffered | ~86% (swapper 14.1%) | `cpuidle_enter_state` 13.9 (idle), `memcpy` 25.1, `inet_gro_receive` 3.6, `ata_scsi_queuecmd` 3.3, `feroceon_l2_inv_range` 2.9, `mv643xx_eth_poll` 2.1, `__filemap_add_folio` 2.0, `filemap_dirty_folio` 1.8, `tcp_gro_receive` 1.6, `dev_gro_receive` 1.5, `get_page_from_freelist` 1.5, `iomap_write_begin` 1.3, `__udp4_lib_lookup` 1.0; 5× `iou-wrk` ~63%, kworker/`kswapd0` ~10%, `rest-prof` 3.8% |
| FOU backup, `--direct-xor` fast | ~43% (swapper 56.7%) | `cpuidle_enter_state` 53.5 (idle), `mv_xor_memcpy_batch` 2.7, `ata_scsi_queuecmd` 2.3, `inet_gro_receive` 2.2, `csum_partial` 1.9, `feroceon_l2_inv_range` 1.5, `mv_chan_slot_cleanup` 1.5, `dev_gro_receive` 1.3, `mv643xx_eth_poll` 1.3, `tcp_gro_receive` 1.3, `xor_dio_splice_write` 0.9, `fou_gro_receive` 0.5; `rest-prof` 34.7% |
| FOU restore (buf/xor) | ~100% | `memcpy` 17.7–21.7, `csum_partial` 12.2–13.5, `skb_segment` 2.8–3.2, `feroceon_l2_clean_range` 2.4, `handle_softirqs` 2.0–2.3, `txq_reclaim` 1.8 (buf), `mv643xx_eth_xmit` 1.6 (buf), `ip_send_check` 1.5 (buf), `tcp_gso_segment` 1.4–1.6, `inet_gso_segment` 1.1–1.5, `skb_copy_bits` 1.5 (xor), `kfree` 1.3–1.8; 5× `iou-wrk` ~93–96%, `rest-prof` ~4–4.3% |
| WireGuard backup, buffered | ~100% | `chacha_doarm` 33.0, `memcpy` 17.2, `poly1305_blocks_arm` 7.6, `wg_packet_rx_poll` 2.0, `mv643xx_eth_poll` 1.9, `__skb_splice_bits` 1.4, `feroceon_l2_inv_range` 1.1, `inet_gro_receive` 1.1, `lookup` 1.0, `memset` 1.0; 5× `iou-wrk` ~78%, `ksoftirqd/0` 7.7%, kworker/xfs/`kswapd` ~10%, `rest-prof` 3.7% |
| WireGuard backup, `--direct-xor` safe | ~98% (swapper 2.0%) | `chacha_doarm` 35.1, `poly1305_blocks_arm` 11.0, `memcpy` 9.6, `__skb_splice_bits` 2.0, `dev_gro_receive` 2.0, `decrypt_packet` 1.8, `inet_gro_receive` 1.5, `tcp_gro_receive` 1.4, `cpuidle_enter_state` 1.3, `memset` 1.1; `rest-prof` 87.4%, `ksoftirqd/0` 6.1%, kworker/dio 3.0% |
| WireGuard restore (buf/xor) | ~100% | `chacha_doarm` 39.4–41.4, `poly1305_blocks_arm` 7.4–7.8, `csum_partial_copy_nocheck` 7.0, `feroceon_l2_clean_range` 1.6–1.8, `memset` 1.4, `siphash_3u32` 1.0–1.3, wg/ip/udp TX ~1–2 each; 5× `iou-wrk` ~95–98%, `rest-prof` 1.9–2.3% |

Interpretation on HDD: the direct and FOU `--direct-xor` backup profiles now
spend most time in `cpuidle_enter_state` (64.9% direct, 53.5% FOU) and the
process is only ~31–43% CPU busy: the 5400 rpm disk + per-pack fsync, not the
CPU or `xor_dio`, is the ceiling. The buffered path stays busier because page
cache/splice workers and XFS writeback are active, and reaches higher HDD
throughput via better write batching. FOU restore and WireGuard remain
CPU-saturated with the same GSO/checksum and ChaCha20-Poly1305 hotspots as on
the SSD; the HDD is irrelevant at those rates.

### Applied configuration changes

- `buildroot/board/ix2-200/linux.fragment`:
  - `# CONFIG_HIGHMEM is not set` (major network fix)
  - LUKS/dm-crypt: `CONFIG_MD=y`, `CONFIG_BLK_DEV_DM=y`, `CONFIG_DM_CRYPT=y`,
    `CONFIG_CRYPTO_XTS=y`, `CONFIG_CRYPTO_CBC=y`, `CONFIG_CRYPTO_ESSIV=y`
  - crypto userspace API options for diagnostics
  - `CONFIG_WIREGUARD=y`, `CONFIG_TUN=y`
  - kTLS: `CONFIG_TLS=y`, `CONFIG_CRYPTO_CHACHA20POLY1305=y`
  - XFS: `CONFIG_XFS_FS=m` (module keeps uImage under U-Boot's 8 MiB limit)
  - Btrfs: `CONFIG_BTRFS_FS=m`
- `buildroot/configs/ix2_200_debug_defconfig`:
  - added OpenSSL 3.6.2 (`openssl` CLI), cryptsetup 2.8.4, WireGuard tools,
    xfsprogs, btrfs-progs
  - added nfs-utils/rpcbind and ksmbd-tools for the kernel file-server benchmarks
- `buildroot/patches/0001-libopenssl-enable-ktls.patch`:
  - adds `enable-ktls` to Buildroot's `libopenssl` Configure options
  - `buildroot/Makefile` applies it automatically to the upstream clone

Final SSD state: clean single GPT partition `/dev/sda1`, ext4 label
`ix2bench`, trimmed with `fstrim`. Test interfaces/servers were cleaned up.

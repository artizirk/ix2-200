# xor-dio — Kirkwood XOR DMA splice → O_DIRECT sink

Experimental kernel misc device `/dev/xor_dio` that receives zero-copy pipe/skb
pages via `splice(pipe → /dev/xor_dio)`, gathers them with the Orion/Kirkwood
XOR DMA engine (`mv_xor`, `DMA_MEMCPY`) into page-aligned staging pages, and
submits those pages to an O_DIRECT file with `vfs_iter_write()`. This removes
the socket-skb → user-buffer `memcpy` and GUP from the `--direct-io` upload
path of `rust-restic-rest`.

## Files

- `xor_dio.c` — kernel module (`/dev/xor_dio`, miscdevice).
- `xor_dio_test.c` — functional test (aligned, unaligned pipe chunks, tail,
  cross-page tiny split, multi-batch; verifies bytes).
- `xor_dio_bench.c` — synthetic device microbenchmark: `vmsplice` aligned
  user pages → pipe → `/dev/xor_dio` vs raw `pwrite(O_DIRECT)` baseline.
- `Makefile` — out-of-tree module build.

## Device API

```
open("/dev/xor_dio", O_RDWR)
ioctl(fd, XOR_DIO_SET_TARGET, &target_fd)  // O_DIRECT regular file, offset 0
splice(socket -> pipe)                     // existing zero-copy path
splice(pipe -> xor_dio_fd)                 // XOR gathers into staging pages
ioctl(fd, XOR_DIO_FINISH)                  // pad + direct-write final block
ftruncate(target_fd, content_length)       // trim tail padding
ioctl(fd, XOR_DIO_RESET)                   // drop target file reference
```

ioctl encodings (ARM `asm-generic/ioctl.h`):

- `XOR_DIO_SET_TARGET = _IOW('X', 1, int)` → `0x40045801`
- `XOR_DIO_FINISH = _IO('X', 2)` → `0x5802`
- `XOR_DIO_RESET = _IO('X', 3)` → `0x5803`

Module parameter: `staging_kb` (default `512`, 16–256 pages of 4 KiB).

Implementation notes:

- `splice_write` uses exported `pipe_lock()` + `__splice_from_pipe()` with an
  actor that holds extra `try_get_page()` refs; the pipe lock is dropped before
  any DMA wait or `vfs_iter_write()`.
- Pipe buffers are split at source/dest page boundaries into XOR descriptors;
  chunks `< 128` bytes (XOR minimum) are copied by CPU after DMA before the
  next dirty-line clean.
- Source pages are mapped once per compound page per batch (`compound_head()`)
  with `DMA_TO_DEVICE`; destination staging pages are mapped with
  `DMA_BIDIRECTIONAL` so CPU-written tiny bytes/padding survive before the
  next DMA write, then unmapped (cache invalidated) before SATA maps them.
- Descriptor chains set `DMA_CTRL_ACK` on every descriptor and
  `DMA_PREP_INTERRUPT` only on the last. Callbacks are cleared on every
  descriptor before submit because `mv_xor` reuses descriptor slots without
  clearing callback pointers.
- `vfs_iter_write()` submits an `ITER_BVEC` of page-aligned staging pages to
  the target O_DIRECT file, so ext4/XFS see aligned bvecs without a pipe→DIO
  bounce or GUP.
- `rust-restic-rest --direct-xor` uses this path for large no-verify uploads
  and falls back to the existing `--direct-io` read+pwrite path if
  `/dev/xor_dio` is absent or `SET_TARGET` fails before body consumption.

## Build

```sh
make -C ../linux O=/tmp/opencode/linux-7.4-build ARCH=arm \
  CROSS_COMPILE=$PWD/../buildroot/output/host/bin/arm-buildroot-linux-musleabi- \
  M=$PWD modules

$PWD/../buildroot/output/host/bin/arm-buildroot-linux-musleabi-gcc -static -O2 \
  -o xor_dio_test xor_dio_test.c
$PWD/../buildroot/output/host/bin/arm-buildroot-linux-musleabi-gcc -static -O2 \
  -o xor_dio_bench xor_dio_bench.c

# rust-restic-rest
make -C ../rust-restic-rest build
```

On the board:

```sh
mkdir -p /mnt/ssd && mount -t ext4 /dev/sda1 /mnt/ssd
insmod /tmp/xor_dio.ko staging_kb=512
/tmp/xor_dio_test /mnt/ssd
```

## Verification

Functional test passed on ext4 (`/mnt/ssd`) and loop-mounted XFS v5:

```text
CASE aligned_64k                65536 bytes OK
CASE unaligned_chunks          300000 bytes OK
CASE tail_12345                 12345 bytes OK
CASE cross_page_tiny             5000 bytes OK
CASE multi_batch              1200000 bytes OK
XFS_TEST_OK
```

HTTP upload through `rust-restic-rest --direct-xor` of a random
5,244,114-byte (non-4K-aligned) blob returned 200 and the server file SHA-256
matched the client payload (`e5ec1653…848e`).

## Benchmark: before vs after (direct GbE, 260 MiB, 5 conns × 4 × 13 MiB)

Server: profiling/release `rust-restic-rest --no-verify-upload`;
before = `--direct-io` (read → 1 MiB aligned buffer → `pwrite(O_DIRECT)`),
after = `--direct-xor` (socket → pipe → `/dev/xor_dio` → O_DIRECT ext4).
CPU governor `performance`, ext4 4 KiB on `/dev/sda1`.

| Round | `--direct-io` | `--direct-xor` |
|---|---:|---:|
| 1 | 71.95 MiB/s | 66.47 MiB/s |
| 2 | 69.80 MiB/s | 67.94 MiB/s |
| 3 | 69.98 MiB/s | 67.37 MiB/s |
| **Mean** | **70.58 MiB/s** | **67.26 MiB/s** |

The XOR path removes the large `memcpy`, but as implemented is ~4.7% slower
on this workload. Profiling (520 MiB, 8 s window, 990 samples, `cpu-clock`
99 Hz) shows where the CPU moved:

| Symbol | `--direct-io` | `--direct-xor` |
|---|---:|---:|
| `cpuidle_enter_state` (idle tail) | 28.48% | 27.58% |
| `memcpy` | **27.88%** | **1.31%** |
| `feroceon_flush_user_cache_range` | 4.55% | — |
| `feroceon_l2_clean_range` | — | 5.86% |
| `feroceon_l2_inv_range` | 2.93% | 2.63% |
| `ata_scsi_queuecmd` | 3.23% | 3.64% |
| `mv_xor_prep_dma_xor` | — | 2.53% |
| `mv_xor_tx_submit` | — | 2.12% |
| `mv_chan_slot_cleanup` | — | 3.23% |
| `xor_dio_splice_write` | — | 4.75% |
| `arch_sync_dma_for_device` | 0.61% | 1.31% |
| `splice_to_pipe` / splice helpers | — | ~4% |
| `dev_gro_receive` + `tcp_gro_receive` + `inet_gro_receive` | ~4.1% | ~4.0% |

The removed skb→user `memcpy` (~28% of samples) is largely replaced by:

- per-fragment XOR descriptor creation/submission/cleanup (~8%),
- VIVT cache maintenance and streaming DMA map/unmap (~8–10%),
- module splice/refcount/tiny-copy bookkeeping (~7%),
- `splice_to_pipe`/pipe metadata work.

The staging/descriptor/cache overhead currently equals the CPU copy it
replaces, so end-to-end throughput is not improved. This is still useful as a
working baseline for further work:

- bypass dmaengine descriptor allocation (`mv_xor_prep/tx_submit/cleanup`) by
  building XOR hardware descriptors directly or batching larger chains,
- use coherent/uncached staging pages to avoid destination cache flush/sync
  (note: block-layer `sata_mv` still maps staging pages for DMA_TO_DEVICE),
- larger staging/batch sizes and fewer `splice`/wakeup transitions,
- skip source cache maintenance only when payload pages are known CPU-clean
  (unsafe for WireGuard/kTLS without explicit clean).

## Synthetic device microbenchmark

`xor_dio_bench /mnt/ssd 512 256` (256 MiB, 512 KiB chunks; `vmsplice` aligned
user pages → pipe → device, compared with raw `pwrite(O_DIRECT)` from the same
buffer):

```text
pwrite_o_direct     146.42 MiB/s  wall=1.748s cpu=0.728s cpu=2.84 ms/MiB
xor_dio staging      91.39 MiB/s  wall=2.801s cpu=1.300s cpu=5.08 ms/MiB
```

The device path costs roughly 2.2 ms/MiB extra CPU over raw O_DIRECT for the
XOR/cache/staging path even with page-aligned 4 KiB source pages; TCP's
~1.4 KiB fragments add more descriptor/mapping overhead.

## Logs

Benchmark, microbenchmark, XFS test and perf reports are in `../logs/`:

- `xor-dio-benchmark.txt`
- `xor-dio-microbench.txt`, `xor-dio-microbench-opt.txt`
- `xor-dio-xfs-test.txt`
- `report_before_symbols.txt`, `report_before_comm.txt`
- `report_after_symbols.txt`, `report_after_comm.txt`
- `report_afteropt_symbols.txt`, `report_afteropt_comm.txt`

# xor-dio — Kirkwood XOR DMA splice → O_DIRECT sink

Experimental kernel misc device `/dev/xor_dio` that receives zero-copy pipe/skb
pages via `splice(pipe → /dev/xor_dio)`, gathers them with the Orion/Kirkwood
XOR DMA engine (`mv_xor`, `DMA_MEMCPY`) into a CMA-backed physically contiguous
staging buffer, and submits the staging pages to an O_DIRECT file with
`vfs_iter_write()`. This removes the socket-skb → user-buffer `memcpy` and GUP
from the `--direct-io` upload path of `rust-restic-rest`.

## Files

- `xor_dio.c` — kernel module (`/dev/xor_dio`, miscdevice).
- `xor_dio_test.c` — functional test (aligned, unaligned pipe chunks, tail,
  cross-page tiny split, multi-batch; verifies bytes).
- `xor_dio_bench.c` — synthetic device microbenchmark: `vmsplice` aligned
  user pages → pipe → `/dev/xor_dio` vs raw `pwrite(O_DIRECT)` baseline.
- `Makefile` — out-of-tree module build.

## Requirements

The kernel must have CMA enabled for the physically contiguous uncached staging
buffer:

```
CONFIG_CMA=y
CONFIG_DMA_CMA=y
CONFIG_CMA_SIZE_MBYTES=32
```

and the `mv_xor` batch helper patch in `linux/drivers/dma/mv_xor.c` /
`linux/include/linux/platform_data/dma-mv_xor.h`:

```c
int mv_xor_memcpy_batch(struct dma_chan *chan,
                        const struct mv_xor_memcpy_op *ops, unsigned int n,
                        dma_async_tx_callback callback, void *callback_param,
                        dma_cookie_t *cookie);
```

The helper builds and activates the complete descriptor chain under one
`mv_xor` lock, avoiding per-descriptor dmaengine prep/submit spinlocks and the
incremental activation race in `mv_xor_tx_submit()`.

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

Module parameters:

- `staging_kb` (default `512`, 16–256 pages of 4 KiB): CMA staging size.
- `trust_pp_pages` (default `0`): opt-in reuse of `page_pool` DMA addresses on
  source pages without `DMA_TO_DEVICE` cache maintenance. Safe for plain
  HTTP/TCP RX where the CPU only reads headers; **unsafe for in-place CPU
  decryption such as kTLS** on page_pool pages. The benchmark results below
  were measured with `insmod xor_dio.ko trust_pp_pages=1`; with the safe default
  all source pages are mapped/cleaned `DMA_TO_DEVICE`.

## Implementation notes

- `splice_write` uses exported `pipe_lock()` + `__splice_from_pipe()` with an
  actor that holds extra `try_get_page()` refs; collection uses
  `SPLICE_F_NONBLOCK` so it never sleeps on an empty pipe while holding the
  per-context mutex. The pipe lock is dropped before any DMA wait or
  `vfs_iter_write()`.
- Staging is allocated with `dma_alloc_coherent()` from CMA. On this ARMv5
  kernel (`HIGHMEM=n`) this returns a physically contiguous, uncached linear
  mapping: the CPU can zero-pad/copy tail bytes without dirtying cache, XOR
  writes directly to `staging_dma + dst_off` without per-batch destination
  `dma_map()/dma_unmap()`, and bvecs use the corresponding `struct page`s.
- A pipe segment is one XOR descriptor (no 4 KiB destination splitting).
  Segments are split only if they exceed the source compound-page bounds;
  pieces `< 128 B` (XOR minimum) are copied by CPU via the uncached staging
  vaddr after DMA.
- Source pages: `page_pool` RX pages reuse `page_pool_get_dma_addr()` (no
  mapping, no cache clean); other pipe pages are mapped `DMA_TO_DEVICE` once
  per compound page per batch (handles WireGuard/kTLS/user/vmsplice dirty
  pages). Consecutive segments usually share one compound page; the last
  `src_maps` entry is checked first.
- Both available XOR channels (`dma0chan0`, `dma1chan0`) are requested and
  used round-robin with per-channel mutexes. The batch helper sets
  `DMA_CTRL_ACK` on every descriptor, clears callback pointers on each reused
  slot, and sets the completion callback only on the last descriptor.
- `vfs_iter_write()` submits an `ITER_BVEC` of page-aligned staging pages to
  the target O_DIRECT file, so ext4/XFS see aligned bvecs without a pipe→DIO
  bounce or GUP.
- `rust-restic-rest --direct-xor` uses this path for large no-verify uploads
  and falls back to the existing `--direct-io` read+pwrite path if
  `/dev/xor_dio` is absent or `SET_TARGET` fails before body consumption.

## Safety fixes from code review

- Batch descriptor construction is all-or-nothing with rollback to
  `free_slots` on failure (no leaked `allocated_slots`).
- Timeout/error after hardware was activated poisons the context permanently,
  pins the module (`try_module_get`) and deliberately leaks the context,
  mappings and page refs rather than unmapping/freeing pages the XOR engine
  may still own (avoids the previous UAF / stale callback risk).
- Partial `vfs_iter_write()` errors poison the context and reset state only on
  `XOR_DIO_RESET`; retries cannot duplicate a partially written staging block.
- `XOR_DIO_SET_TARGET` requires a regular non-append O_DIRECT file and rejects
  the xor_dio device itself to avoid recursive deadlock.
- `XOR_DIO_FINISH`/`splice_write`/`write_iter` refuse poisoned contexts; flush
  errors propagate instead of returning positive partial progress.
- Content-Length > `usize::MAX` is rejected with 413 on the 32-bit target.

## Build

```sh
make -C ../linux O=/tmp/opencode/linux-7.4-build ARCH=arm \
  CROSS_COMPILE=$PWD/../buildroot/output/host/bin/arm-buildroot-linux-musleabi- \
  M=$PWD modules

$PWD/../buildroot/output/host/bin/arm-buildroot-linux-musleabi-gcc -static -O2 \
  -o xor_dio_test xor_dio_test.c
$PWD/../buildroot/output/host/bin/arm-buildroot-linux-musleabi-gcc -static -O2 \
  -o xor_dio_bench xor_dio_bench.c

make -C ../rust-restic-rest build profiling
```

Kernel image with CMA + mv_xor batch helper:
`buildroot/output/images/ix2-200/uImage.7.4-xordio-cma` (also copied to
`/tmp/opencode/bootroot/uImage` for TFTP boot).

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
matched the client payload.

## Benchmark: before vs after (direct GbE, 260 MiB, 5 conns × 4 × 13 MiB)

Final kernel `7.4-rc7 #7` (CMA 32 MiB + batch cleanup fixes), server release
binary, `--no-verify-upload`, ext4 4 KiB on `/dev/sda1`, CPU governor
`performance`, module loaded with `trust_pp_pages=1`.
Before = `--direct-io` (read → 1 MiB aligned buffer → `pwrite(O_DIRECT)`),
after = `--direct-xor`.

| Round | `--direct-io` | `--direct-xor` |
|---|---:|---:|
| 1 | 72.52 MiB/s | 81.60 MiB/s |
| 2 | 70.19 MiB/s | 81.95 MiB/s |
| 3 | 64.28 MiB/s | 81.04 MiB/s |
| 4 | 69.85 MiB/s | 82.73 MiB/s |
| 5 | 69.98 MiB/s | 81.84 MiB/s |
| **Mean** | **69.36 MiB/s** | **81.83 MiB/s** |

**+18.0% throughput** (median 70.0 vs 81.8 MiB/s, +16.9%) with CMA +
contiguous staging + `mv_xor_memcpy_batch` (previous version was 67.26 vs
70.58 MiB/s, -4.7%).

## Perf profile highlights (520 MiB, 10 s window, 990 samples, final kernel #7)

| Symbol | `--direct-io` | `--direct-xor` |
|---|---:|---:|
| `cpuidle_enter_state` | 29.49% | 41.72% |
| `memcpy` | **24.44%** | **1.52%** |
| `feroceon_flush_user_cache_range` | 5.35% | — |
| `feroceon_range_flush_kern_dcache_area` | 1.62% | — |
| `feroceon_l2_clean_range` | — | 2.32% |
| `feroceon_l2_inv_range` | 2.63% | 1.92% |
| `ata_scsi_queuecmd` | 1.62% | 2.83% |
| `mv_xor_memcpy_batch` | — | 4.24% |
| `mv_chan_slot_cleanup` | — | 1.62% |
| `xor_dio_splice_write` | — | 1.41% |
| `splice_to_pipe` / `__splice_segment` | — | 1.21% / 1.21% |
| `arch_sync_dma_for_device` | 0.51% | — |
| `mv643xx_eth_poll` | 1.11% | 2.53% |
| GRO (`inet_gro` + `tcp_gro` + `dev_gro` + `napi_gro_frags` + `skb_gro_receive`) | ~7.9% | ~6.6% |

Perf-run throughput: before 70.36 MiB/s, after 85.78 MiB/s (+21.9%). The 24%
`memcpy` is gone; VIVT cache maintenance dropped substantially, and descriptor
prep/submit collapsed into one `mv_xor_memcpy_batch` symbol. The after profile
shows much more `cpuidle` (partly the post-transfer tail because the transfer
is faster), so the path no longer saturates the CPU for the whole transfer.

## Synthetic device microbenchmark

`xor_dio_bench /mnt/ssd 512 256` (256 MiB, 512 KiB chunks; `vmsplice` aligned
user pages → pipe → device vs raw `pwrite(O_DIRECT)` from the same buffer):

```text
pwrite_o_direct     148.71 MiB/s  wall=1.722s cpu=0.738s cpu=2.88 ms/MiB
xor_dio staging      95.21 MiB/s  wall=2.689s cpu=1.084s cpu=4.23 ms/MiB
pwrite_o_direct     149.09 MiB/s  wall=1.717s cpu=0.730s cpu=2.85 ms/MiB
xor_dio staging      97.82 MiB/s  wall=2.617s cpu=1.084s cpu=4.23 ms/MiB
```

Previous version: ~91 MiB/s / 5.08 ms/MiB (and ~79-95 with variance). The
CMA/batch version is ~95-98 MiB/s at ~4.23 ms/MiB, ~1.4 ms/MiB of extra CPU
over raw O_DIRECT (mostly XOR DMA + block-layer cache maintenance on staging).

## v2 Optimizations (async double-buffered staging, RX=1024, mv_xor SDRAM fast-path)

Implemented on Linux `7.4-rc7 #9` (`uImage.7.4-xordio-v2`):

- **Double-buffered async O_DIRECT flush (`xor_dio.c`):** two `staging_kb` CMA
  buffers per open context (`2 × 512 KiB` default) with pre-populated `bio_vec`
  arrays; full buffers submit asynchronously via `call_write_iter()`
  (`IOCB_DIRECT` + `ki_complete`) while the alternate buffer accepts the next
  `splice(sock → pipe)` + `mv_xor` batch. At most one `write_iter` stays in
  flight per context to preserve strict file-offset ordering.
- **Per-chunk owned source DMA mapping outside `xor_locks[]`:** removes lock
  contention during `trust_pp_pages=0` cache cleaning, avoids overlapping
  unowned RX fragments in shared 32 KiB `page_pool` pages, and sleeps with
  `usleep_range(50, 200)` on `-EBUSY`.
- **`mv_xor_add_io_win()` SDRAM fast-path (`drivers/dma/mv_xor.c`):** skips the
  global `mv_xor_win_lock` spinlock and MBus lookup for static SDRAM windows.
- **`mv643xx_eth` RX ring & TX timeout fixes (`mv643xx_eth.c`):** raised
  `DEFAULT_RX_QUEUE_SIZE` from `128` to `1024` (with `page_pool` `pool_size`
  sized in pages rather than descriptors) and wrapped `tx_timeout_task()` in
  `rtnl_lock()` + `mv643xx_eth_stop()/open()` to avoid `phy_start()` warnings
  and stop/remove races.
- **Boundary-aligned pipe batching (`rust-restic-rest/src/server.rs`):** aligns
  `splice(sock → pipe)` to 512 KiB staging boundaries using blocking first read
  + `SPLICE_F_NONBLOCK` follow-up drains.

Measured on ix2-200 (MTU 1500, direct GbE, ext4 `/dev/sda1`, governor
`performance`, `--no-verify-upload --direct-xor --direct-prealoc`):

| Workload | `--direct-io` | v1 (`#7`) | v2 (`#8/#9`) |
|---|---:|---:|---:|
| 5 conns × 4 × 13 MiB (`trust_pp=1`) | 70.8 MiB/s | 86.2 MiB/s | **91.6–92.3 MiB/s** |
| 5 conns × 1 × 52 MiB (`trust_pp=1`) | ~73 MiB/s | 94.8 MiB/s | **96.2–96.4 MiB/s** |
| 1 conn × 20 × 13 MiB (`trust_pp=1`) | 65.2 MiB/s | 70.6 MiB/s | **87.7 MiB/s** |
| 1 conn × 1 × 260 MiB (`trust_pp=1`) | — | 79.8 MiB/s | **91.2–93.6 MiB/s** |
| 5 conns × 4 × 13 MiB (`trust_pp=0` safe) | 70.8 MiB/s | 83.6 MiB/s | **87.7 MiB/s** (93.2 on 5×52M) |
| 1,040 MiB sustained (`perf`, `pp1`) | 70.2 MiB/s (68% CPU) | 86.7 MiB/s (46% CPU) | **88.1 MiB/s (39% CPU)** |

## Logs

- `../logs/xor-dio-benchmark.txt`
- `../logs/xor-dio-microbench-cma.txt`
- `../logs/xor-dio-functional-test.txt`
- `../logs/xor-dio-xfs-test.txt`
- `../logs/report_before_final_{symbols,comm}.txt`
- `../logs/report_after_final_{symbols,comm}.txt`
- Earlier CMA logs: `report_{before,after}_cma_*`
- Older pre-CMA logs: `report_{before,after,afteropt}_*`, `xor-dio-microbench{,-opt}.txt`

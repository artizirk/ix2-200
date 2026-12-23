# rust-restic-rest

Minimal Rust implementation of the [restic REST backend](https://restic.readthedocs.io/en/latest/100_references.html#rest-backend)
for the Iomega StorCenter ix2-200 (Marvell Kirkwood 88F6281, single
Feroceon 88FR131 core @ 1 GHz, ARMv5TE, VIVT caches, 256 MB RAM).

The data path uses **io_uring zero-copy TCP**:

- **GET (download):** `IORING_OP_SPLICE` moves pages from the repository
  file into a pipe, then from the pipe into the TCP socket
  (`MSG_SPLICE_PAGES`). Page-cache pages go straight into the network skb;
  no userspace copy and no syscall per chunk besides the io_uring SQ/CQ
  submission/completion.
- **POST (upload, `--no-verify-upload`):** `IORING_OP_SPLICE` moves pages
  from the TCP socket into a pipe and from the pipe into the temporary
  file, avoiding the userspace `recv()`/`write()` copies.
- Small files and chunked/verified uploads use a buffered path.
- Verified uploads hash with OpenSSL SHA-256 (static libcrypto) while
  receiving, or over an `mmap()` of the completed temporary file for the
  splice upload path.
- `--no-zero-copy` falls back to kernel `sendfile()` for comparison.

## VIVT kernel requirement

The Feroceon core has VIVT data caches. io_uring normally shares the SQ/CQ
rings between userspace and kernel via a cached mapping; on VIVT ARM the
two mappings are cache aliases and are not coherent. This causes io_uring
submissions to hang (the same reason the previous `fio` io_uring benchmark
hung on this board).

`kernel/0001-io_uring-vivt-uncached-rings.patch` fixes this by mapping
io_uring ring memory uncached on both the kernel side (`vmap` with
`pgprot_noncached`) and the userspace side (`vm_insert_pages` with
`pgprot_noncached`) when `cache_is_vivt()` is true.

The patch is also integrated into the ix2-200 Buildroot image:

- `buildroot/patches/0002-linux-io_uring-vivt-uncached-rings.patch`
- `buildroot/configs/ix2_200_debug_defconfig` sets
  `BR2_LINUX_KERNEL_PATCH` to that patch.

To rebuild and boot the kernel image:

```sh
cd ..
make -C buildroot linux-rebuild
HOST_DIR=$PWD/buildroot/output/host sh buildroot/board/ix2-200/post-image.sh \
    $PWD/buildroot/output/images
```

## Building

The Rust target is `armv5te-unknown-linux-musleabi`. `.cargo/config.toml`
uses the Buildroot cross linker at
`../buildroot/output/host/bin/arm-buildroot-linux-musleabi-gcc.br_real`,
and `build.rs` links the static `libcrypto.a` from the Buildroot sysroot.
`libc` 0.2.191 is expected in the local Cargo cache (offline build).

```sh
cd rust-restic-rest
make build         # release binary, stripped, ~0.5 MiB
make profiling     # release + debug info for perf symbolization
```

Output: `target/armv5te-unknown-linux-musleabi/release/rust-restic-rest`.

## Running

```sh
# on the ix2-200 (initramfs example; repo on /mnt/ssd)
/tmp/rust-restic-rest --path /mnt/ssd/restic-repo \
    --listen 0.0.0.0:8000 --no-auth --no-verify-upload

# from the host
RESTIC_PASSWORD=... restic -r rest:http://192.168.122.101:8000/ init
RESTIC_PASSWORD=... restic -r rest:http://192.168.122.101:8000/ backup /data
RESTIC_PASSWORD=... restic -r rest:http://192.168.122.101:8000/ restore latest --target /restore
```

Options:

| Option | Meaning |
|---|---|
| `--path DIR` | data directory (default `/tmp/restic`) |
| `--listen ADDR` | listen address (default `0.0.0.0:8000`) |
| `--no-auth` | accepted for rest-server compatibility; auth is not implemented |
| `--no-verify-upload` | skip SHA-256 verification of uploaded blobs |
| `--append-only` | allow DELETE only for `locks/` |
| `--no-zero-copy` | use `sendfile()` instead of io_uring splice |
| `--direct-io` | `O_DIRECT` temp files for large no-verify uploads |
| `--direct-xor` | large no-verify uploads via `/dev/xor_dio` XOR DMA splice sink (experimental; see `../xor-dio/`) |
| `--direct-align N` | O_DIRECT alignment/padding (default 4096, min 512) |
| `--direct-prealoc` | `fallocate()` temp file before O_DIRECT upload (default: on) |
| `--no-direct-prealoc` | disable `fallocate()` before O_DIRECT upload |
| `--direct-syncfs` | replace `fsync(file)`+`fsync(dir)` with one `syncfs(repo)` after rename for O_DIRECT uploads (default: on; halves XFS/HDD log-flush barriers) |
| `--no-direct-syncfs` | use separate `fsync(file)`+`fsync(dir)` for O_DIRECT uploads |
| `--direct-buffered-tail` | preallocate with `FALLOC_FL_KEEP_SIZE` and write unaligned `<4 KiB` tails buffered to avoid `ftruncate()` read-modify-write (default: on) |
| `--no-direct-buffered-tail` | zero-pad final O_DIRECT block and call `ftruncate()` |
| `--tmp-dir` | stage `data/` temp files in `repo/.tmp/` for single-AG XFS outer-track locality (default: on) |
| `--no-tmp-dir` | stage temp files inside target `data/xx/` subdirectory |
| `--buffered-prealloc` | `fallocate(FALLOC_FL_KEEP_SIZE)` before buffered splice uploads |
| `--buffered-dontneed` | `POSIX_FADV_DONTNEED` after buffered upload sync to limit page-cache churn |
| `--sync-mode MODE` | sync policy for all uploads: `default`, `fsync`, `syncfs`, `group`, or `barrier` (defers `syncfs` to `index/`/`snapshots/`/`keys/`/`config`) |
| `--group-sync-ms N` | tick window in ms for `--sync-mode group` (default: 25) |
| `--group-sync-batch N` | batch size target for `--sync-mode group` (default: 5) |
| `--max-concurrent-writes N` | serialize large `data/` uploads to `N` concurrent disk writers (`0`=unlimited; use `1` on spinning HDDs to avoid seeks while keeping 5-conn restores) |
| `--xor-batch-kb N` | `xor_dio` splice batch size in KiB (default: 512; match `xor_dio.ko` `staging_kb`, e.g. 1024 or 2048) |
| `-h`, `--help`, `-V`, `--version` | usage/version |

The server implements the restic REST protocol used by restic 0.20:
`POST /?create=true`, `config` HEAD/GET/POST/DELETE, blob listing (v1 and
v2 JSON), blob HEAD/GET/POST/DELETE, `data/xx/<id>` sharding, up to two
subrepo path segments, chunked request bodies, `Expect: 100-continue`,
basic single-range GET, atomic temp-file rename, and file/directory fsync.
It is intentionally single-purpose: plain HTTP, no auth/TLS, one
connection thread per client. Put it on a trusted LAN or behind SSH/WireGuard.

## Performance on ix2-200

Measured with restic 0.20.0 on the host against the ix2-200 over direct
GbE (`192.168.122.101`), Linux 6.18.33 `#13` with the VIVT io_uring patch,
CPU governor `performance`, ext4 on the SATA SSD.

Dataset: **1.019 GiB** = one 1 GiB random incompressible file +
5,000 × 4 KiB random files (same shape as the rest-server benchmark in
`BENCHMARKS.md`).

| Operation | Time | Throughput |
|---|---:|---:|
| `restic init` | 3.03–3.21 s | — |
| Initial backup, verified upload | 81.18 s | **12.9 MiB/s** |
| Initial backup, `--no-verify-upload` | 27.10 s | **38.5 MiB/s** |
| Restore latest (verified repo) | 12.05 s | **86.6 MiB/s** |
| Restore latest (`--no-verify-upload` repo) | 11.71 s | **89.1 MiB/s** |
| Restore with `--no-zero-copy` (`sendfile`) | 12.75 s | 81.8 MiB/s |

For comparison from the earlier rest-server work (`BENCHMARKS.md`):
Go rest-server default verified backup 6.5 MiB/s, `--no-verify-upload`
28.3 MiB/s, restore 34.7 MiB/s, Go sendfile prototype restore 79.3 MiB/s.
The io_uring splice restore is ~5–8% faster than the `sendfile` fallback
on the same repo.


## O_DIRECT upload path

`--direct-io` enables an `O_DIRECT` path for large `Content-Length`
uploads when `--no-verify-upload` is in use (chunked, small and verified
uploads stay on the buffered/splice path).

Implementation: the temp file is opened with `O_DIRECT`; body bytes are
read into a reusable page-aligned 1 MiB buffer and written with
`pwrite()` in aligned chunks. The final partial block is zero-padded to
the alignment, written directly, and the file is `ftruncate()`d back to
the exact `Content-Length`. By default (`--direct-prealoc`)
it reserves the padded file size with `fallocate()` first; use
`--no-direct-prealoc` to disable. For durability, O_DIRECT uploads default to
one `syncfs(repo)` after `rename()` (`--direct-syncfs`); use
`--no-direct-syncfs` for separate `fsync(file)` + `fsync(dir)`.

Note: an initial attempt to pipe `IORING_OP_SPLICE` directly from the
socket pipe into the `O_DIRECT` file returned `EINVAL` because TCP-spliced
pipe buffers have arbitrary page offsets/lengths, while the ext4/XFS DIO
path rejects non-sector-aligned bvecs. The aligned user-buffer +
`pwrite()` path avoids that and still bypasses the page cache entirely.
This was re-verified on 7.4-rc7 for both ext4 and XFS (loop-mounted XFS v5):
a pipe buffer with offset 0/len 4096 or offset 512/len 3584 splices
successfully, while a 100-byte length or a 4096-byte total with a bvec at
offset 100 both return `EINVAL` on either filesystem.

### XOR DMA splice experiment (`--direct-xor`)

`--direct-xor` replaces the aligned user buffer + `pwrite()` with
`splice(socket → pipe)` followed by `splice(pipe → /dev/xor_dio)`: the
`xor_dio` kernel module (`../xor-dio/`) gathers pipe/skb pages with the
Kirkwood XOR DMA engine into aligned staging pages and writes them to the
O_DIRECT file from kernel context (`vfs_iter_write()`), eliminating the
skb→user `memcpy` and GUP. It falls back to the normal `--direct-io` path if
the device is absent.

Functionally verified on ext4 and loop-mounted XFS (unaligned chunks,
non-4K tails, cross-page tiny splits, multi-batch) and by HTTP SHA-256
verification. With `CONFIG_CMA` enabled for contiguous staging and the
`mv_xor_memcpy_batch()` driver helper, the 260 MiB / 5-connection direct-GbE
benchmark is **81.83 MiB/s vs 69.36 MiB/s** for `--direct-io` (+18.0%, mean of
5 paired rounds on kernel `7.4-rc7 #7`; module loaded with `trust_pp_pages=1`,
which is opt-in and not the default). The 24% `memcpy` hot spot is gone;
remaining CPU is XOR DMA, block-layer SATA cache maintenance, GRO/TCP and
splice bookkeeping. Details, benchmark, microbenchmark and perf profiles are
in `../xor-dio/README.md` and `../logs/`.

### Filesystem block size limitation

512-byte filesystem blocks could not be tested on this platform:

- `mkfs.ext4 -b 512` rejects it; ext4 minimum block size is 1024 bytes.
- XFS v5 (`crc=1`) minimum block size is 1024 bytes. 512-byte XFS
  requires deprecated v4 (`crc=0`), and this kernel is built with
  `# CONFIG_XFS_SUPPORT_V4 is not set`.

So the matrix below uses 1 KiB (closest to 512) and 4 KiB filesystem
blocks on both filesystems, plus `--direct-align 512` and `4096`.

### O_DIRECT benchmark results

No-verify upload, same 260 MiB dataset, 5-connection restic backup,
CPU governor `performance`, ext4/XFS mounted fresh per run. Buffered and
O_DIRECT numbers are the mean of two runs (except `direct512`, one run).
Every O_DIRECT run was followed by a restore + `cmp` verification.

| Filesystem | Block size | Buffered splice | O_DIRECT align 4096 | O_DIRECT align 512 | O_DIRECT gain |
|---|---:|---:|---:|---:|---:|
| ext4 | 4 KiB | 37.9 MiB/s | 47.4 MiB/s | 47.6 MiB/s | **+25%** |
| ext4 | 1 KiB | 31.3 MiB/s | 47.2 MiB/s | 47.4 MiB/s | **+51%** |
| XFS (v5, reflink=1) | 4 KiB | 42.6 MiB/s | 47.2 MiB/s | 47.0 MiB/s | **+11%** |
| XFS (v5, reflink=1) | 1 KiB | 39.8 MiB/s | 47.2 MiB/s | 47.3 MiB/s | **+19%** |

Observations:
- O_DIRECT levels all four configurations at **~47 MiB/s** and removes
  the filesystem/block-size sensitivity seen on the buffered path.
- XFS direct is not faster than ext4 direct here (they are equal within
  noise); XFS buffered is faster than ext4 buffered, especially against
  ext4 1 KiB blocks.
- `--direct-align 512` vs `4096` made no measurable difference because
  the 1 MiB `pwrite()` chunks are already 4 KiB-aligned; the flag only
  changes the buffer/tail alignment.
- `--direct-prealoc` was negligible: XFS 4K 5.498s -> 5.464s and ext4 4K
  5.494s -> 5.475s.
- 4 KiB blocks are best for ext4 buffered; with O_DIRECT the filesystem
  block size largely stops mattering.

### O_DIRECT perf profiles

Profiles used `perf record -e cpu-clock -a -F 99 ... -- sleep 8` during a
260 MiB backup, so the fixed 8 s window includes ~2.5 s of idle after the
~5.5 s direct backup (hence higher `swapper` share on direct runs).

- **Buffered ext4 4K:** `swapper` 23.1%, `iou-wrk-*` splice workers ~59%,
  Rust process 4.3%; top kernel symbols `memcpy` 17.7%,
  `ata_scsi_queuecmd` 3.0%, `feroceon_l2_inv_range` 2.9%,
  `__folio_mark_dirty` 1.3%, `get_page_from_freelist` 1.6%,
  `iter_file_splice_write` / `__skb_splice_bits` / `ext4_da_write_begin`
  and kswapd/writeback workers present.
- **O_DIRECT ext4 4K:** `iou-wrk-*` workers disappear; `rust-restic-res`
  (kernel time in `read`/`pwrite` syscalls) 53.7%, `swapper` 41.2%,
  userspace DSO only 0.8%; top kernel symbols `memcpy` 14.5%,
  `feroceon_l2_inv_range` 3.0%, `feroceon_flush_user_cache_range` 2.4%,
  `ata_scsi_queuecmd` 2.3%, `__skb_datagram_iter` 1.3%,
  `feroceon_range_flush_kern_dcache_area` 1.3%,
  `__copy_to_user_memcpy` 0.9%, `__get_user_pages` 0.6%.
  Page-cache copy/dirty/filemap/reclaim (`copy_folio_from_iter_atomic`,
  `__folio_mark_dirty`, `__filemap_add_folio`, kswapd/dirty throttling)
  are gone from the hot list.
- **O_DIRECT XFS 4K:** same pattern: `rust-restic-res` 54.7%,
  `swapper` 41.4%, `[xfs]` module 2.3% of samples, `memcpy` 12.2%,
  `feroceon_l2_inv_range` 3.3%, `dev_gro_receive` 3.2%,
  `feroceon_flush_user_cache_range` 2.8%. XFS's extra direct-allocation
  metadata time is visible as `[xfs]` but throughput matches ext4.
- **1 KiB block profiles:** same direct pattern; buffered 1 KiB runs show
  extra filesystem metadata (`ext4_da_get_block_prep`,
  `ext4_es_lookup_extent`, XFS metadata) and writeback/reclaim work that
  O_DIRECT removes.
- Remaining O_DIRECT cost is now the unavoidable network RX copy
  (`memcpy`, `__copy_to_user_memcpy`, `__skb_datagram_iter`), VIVT cache
  maintenance (`feroceon_*`), and `pwrite` GUP/page-table work; the page
  cache is no longer involved.

## perf profiles (on target)

No hardware PMU is available on this CPU; profiling used:

```sh
perf record -e cpu-clock -a -F 99 -o /tmp/perf.data -- sleep N
perf report -i /tmp/perf.data --stdio --no-children --sort comm
perf report -i /tmp/perf.data --stdio --no-children --sort dso,symbol
```

Profiles were taken with the `profiling` binary (unstripped debug info)
and `perf report` on the board.

### Restore (io_uring splice GET, 1.019 GiB)

- 99.78% of samples in kernel, 0.22% in the Rust process.
- ~59% of samples in `iou-wrk-*` workers doing the two splice ops, ~22.7%
  idle (`cpuidle_enter_state`), ~8.6% `kswapd0` memory reclaim.
- Top kernel symbols: `cpuidle_enter_state` 21.3%, `ata_scsi_queuecmd`
  4.2%, `feroceon_l2_clean_range` 4.1%, `txq_reclaim` 3.9%,
  `mv643xx_eth_xmit` 3.1%, `memcpy` 2.7%, `__remove_mapping` 2.5%.
- The data path itself is effectively free in userspace; remaining cost
  is SATA/network/DMA/cache maintenance and restic client/HTTP overhead.

### Backup, `--no-verify-upload` (io_uring splice POST, 260 MiB quick run)

- 99.6% kernel, 0.38% Rust process; ~58% in `iou-wrk-*` splice workers.
- Top kernel symbols: `cpuidle_enter_state` 22.7%, `memcpy` 17.2%,
  `get_page_from_freelist` 2.7%, `feroceon_l2_inv_range` 2.2%,
  `mv643xx_eth_poll` 1.9%, `copy_page` 1.8%.
- The splice upload path replaced the old userspace
  `arm_copy_from_user`/`copy_to_user` copy hot spots; on the 260 MiB
  dataset no-verify backup rose from 31.9 to 38.7 MiB/s.
- The remaining `memcpy` is in the network/splice pipe path (RX skb and
  pipe-to-page-cache copy) plus growing the page cache; disk writeback and
  fsync account for much of the idle time.

### Backup, verified upload (SHA-256, 260 MiB quick run)

- 56.2% of samples in the Rust process (OpenSSL static libcrypto),
  43.8% kernel.
- Essentially all userspace time is OpenSSL
  `sha256_block_data_order` (perf could not resolve the static binary's
  ELF symbols and reported raw offsets; adding the 0x10000 load offset
  puts them in `sha256_block_data_order`). Kernel top symbols:
  `cpuidle_enter_state` 13.1%, `memcpy` 4.9%, `feroceon_l2_inv_range`
  1.0%, `finish_task_switch` 1.0%.
- SHA-256 on this single ARMv5TE core is the hard ceiling for verified
  uploads. `--no-verify-upload` skips it and gives ~3× backup throughput.
  For verified uploads the temp file is hashed over `mmap()` after the
  splice receive to avoid an extra user-space copy.
- An `IORING_OP_SEND_ZC` mmap-based zero-copy GET path was also tried on
  the patched kernel; it worked but was slower under restic restore
  (~57 MiB/s) than `IORING_OP_SPLICE` (~87 MiB/s) because of GUP/page
  pinning and zerocopy completion/notification overhead on this CPU.
  The implementation therefore uses `IORING_OP_SPLICE` for both
  directions.

## Linux 7.4-rc7 results on ix2-200

Built `v7.4-rc7` from the `ix2-200` kernel worktree
(`/home/arti/code/ix2-200/linux`, commit `8b66bf85503a`, including the
io_uring VIVT uncached-rings fix) with the ix2-200 ARMv5 config and
booted it over TFTP using the existing 6.18.33 initramfs. Default ext4
4 KiB `ix2bench` filesystem, CPU governor `performance`.

Kernel comparison on the same 260 MiB no-verify dataset:

| Operation | 6.18.33 | 7.4-rc7 |
|---|---:|---:|
| Buffered splice upload | 37.9 MiB/s | 37.2 MiB/s |
| O_DIRECT upload | 47.4 MiB/s | 47.4 MiB/s |
| O_DIRECT align-512 upload | 47.6 MiB/s | 47.5 MiB/s |
| Buffered upload, ext4 `buffered_iomap` | n/a | **42.0 MiB/s** |

1.019 GiB dataset:

| Operation | 7.4-rc7 |
|---|---:|
| No-verify buffered upload | 39.1 MiB/s |
| No-verify O_DIRECT upload | **53.6 MiB/s** |
| No-verify buffered upload, `buffered_iomap` | **45.5 MiB/s** |
| Restore (splice GET) | 88.5–90.7 MiB/s |
| Verified upload (260 MiB) | 12.8 MiB/s |

The 7.4-specific win is the new opt-in ext4 buffered I/O iomap path
(`mount -o remount,buffered_iomap /mnt/ssd` before creating the repo
files): buffered upload improves ~12–16% while O_DIRECT is unchanged.
Default-kernel restore and verified-upload performance are essentially
unchanged from 6.18.33; the io_uring VIVT ring fix is still required in
7.4-rc7.

perf profiles on 7.4-rc7 match 6.18.33:
- Restore: 99.6% kernel, 0.36% Rust; `iou-wrk` splice workers, SATA,
  network and cache maintenance dominate (`cpuidle` 26.8%,
  `ata_scsi_queuecmd` 4.6%, `feroceon_l2_clean_range` 3.7%).
- O_DIRECT upload: page-cache/reclaim workers gone; `memcpy` 13.8%,
  `feroceon_flush_user_cache_range` 3.7%, `feroceon_l2_inv_range` 3.0%,
  direct-pwrite GUP/page-table work visible.
- Verified upload: 61.7% Rust process samples, dominated by OpenSSL
  `sha256_block_data_order`; kernel `memcpy` 6.0%.
- `buffered_iomap` upload retains the splice `iou-wrk` path but removes
  some ext4 buffer-head/writeback overhead (`memcpy` 14.3% vs 15.5%).

### XFS on 7.4-rc7

XFS v5 4 KiB and 1 KiB on 7.4-rc7 (module built from the same branch)
match 6.18.33 within noise:

| Operation | 6.18.33 | 7.4-rc7 |
|---|---:|---:|
| XFS 4K buffered splice upload | 42.6 MiB/s | 42.8 MiB/s |
| XFS 4K O_DIRECT upload | 47.2 MiB/s | 47.8 MiB/s |
| XFS 1K buffered splice upload | 39.8 MiB/s | 40.4 MiB/s |
| XFS 1K O_DIRECT upload | 47.2 MiB/s | 47.8 MiB/s |

XFS gets no `buffered_iomap` equivalent; the clear 7.4 buffered win
remains the opt-in ext4 `buffered_iomap` path.

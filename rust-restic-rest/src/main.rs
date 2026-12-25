mod auth;
mod repo;
mod server;
mod sha256;
mod uring;

use auth::Auth;
use repo::{Config, SyncGroup, SyncMode, WriteGate};
use server::Conn;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process;
use std::sync::Arc;
use std::thread;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage() -> ! {
    eprintln!(
        "rust-restic-rest {}\n\
Minimal restic REST backend with io_uring zero-copy GET\n\n\
USAGE:\n  rust-restic-rest [OPTIONS]\n\n\
OPTIONS:\n\
      --path DIR                   repository data directory (default: /tmp/restic)\n\
      --listen ADDR                listen address (default: [::]:8000)\n\
      --auth-file FILE             HTTP Basic Auth file (user:pass or user:sha256:<hex>)\n\
      --no-auth                    disable HTTP Basic Auth\n\
      --no-verify-upload           skip SHA-256 verification of uploaded blobs\n\
      --append-only                allow deleting locks only\n\
      --no-zero-copy               use sendfile() instead of io_uring splice\n\
      --direct-io                  O_DIRECT temp files for no-verify uploads\n\
      --direct-xor                 splice into /dev/xor_dio (XOR DMA O_DIRECT)\n\
      --direct-align N             O_DIRECT write alignment (default 4096)\n\
      --direct-prealoc             fallocate() temp file before O_DIRECT upload (default: on)\n\
      --no-direct-prealoc          disable fallocate() before O_DIRECT upload\n\
      --direct-syncfs              one syncfs() after rename for O_DIRECT (default: on)\n\
      --no-direct-syncfs           use fsync(file)+fsync(dir) for O_DIRECT uploads\n\
      --direct-buffered-tail       write unaligned tail buffered + FALLOC_FL_KEEP_SIZE (default: on)\n\
      --no-direct-buffered-tail    use padded O_DIRECT tail + ftruncate()\n\
      --tmp-dir                    stage Data temp files in repo/.tmp/ (single AG; default: on)\n\
      --no-tmp-dir                 stage temp files in target data/xx/ subdir\n\
      --buffered-prealloc          fallocate(FALLOC_FL_KEEP_SIZE) before buffered splice\n\
      --buffered-dontneed          POSIX_FADV_DONTNEED after buffered upload sync\n\
      --sync-mode MODE             default|fsync|syncfs|group|barrier (default: default)\n\
      --group-sync-ms N            group-commit tick window in ms (default: 25)\n\
      --group-sync-batch N         group-commit target batch size (default: 5)\n\
      --max-concurrent-writes N    serialize large Data uploads to N writers (0=unlimited)\n\
      --xor-batch-kb N             xor_dio splice batch size in KiB (default: 512)\n\
  -h, --help                       show this help\n\
  -V, --version                    show version",
        VERSION
    );
    process::exit(2);
}

fn parse_args() -> (Config, String) {
    let mut root = PathBuf::from("/tmp/restic");
    let mut listen = "[::]:8000".to_string();
    let mut auth_file: Option<PathBuf> = None;
    let mut no_auth = false;
    let mut no_verify_upload = false;
    let mut append_only = false;
    let mut zero_copy = true;
    let mut direct_io = false;
    let mut direct_xor = false;
    let mut direct_align = 4096usize;
    let mut direct_prealloc = true;
    let mut direct_syncfs = true;
    let mut direct_buffered_tail = true;
    let mut single_tmp_dir = true;
    let mut buffered_prealloc = false;
    let mut buffered_dontneed = false;
    let mut sync_mode = SyncMode::Default;
    let mut max_concurrent_writes = 0usize;
    let mut xor_batch_kb = 512usize;
    let mut group_sync_ms = 25u64;
    let mut group_sync_batch = 5usize;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                root = PathBuf::from(&args[i]);
            }
            "--listen" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                listen = args[i].clone();
            }
            "--auth-file" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                auth_file = Some(PathBuf::from(&args[i]));
            }
            "--no-auth" => no_auth = true,
            "--no-verify-upload" => no_verify_upload = true,
            "--append-only" => append_only = true,
            "--no-zero-copy" => zero_copy = false,
            "--direct-io" => direct_io = true,
            "--direct-xor" => direct_xor = true,
            "--direct-prealoc" => direct_prealloc = true,
            "--no-direct-prealoc" => direct_prealloc = false,
            "--direct-syncfs" => direct_syncfs = true,
            "--no-direct-syncfs" => direct_syncfs = false,
            "--direct-buffered-tail" => direct_buffered_tail = true,
            "--no-direct-buffered-tail" => direct_buffered_tail = false,
            "--tmp-dir" => single_tmp_dir = true,
            "--no-tmp-dir" => single_tmp_dir = false,
            "--buffered-prealloc" => buffered_prealloc = true,
            "--buffered-dontneed" => buffered_dontneed = true,
            "--sync-mode" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                sync_mode = match args[i].as_str() {
                    "default" => SyncMode::Default,
                    "fsync" => SyncMode::Fsync,
                    "syncfs" => SyncMode::Syncfs,
                    "group" => SyncMode::Group,
                    "barrier" => SyncMode::Barrier,
                    other => {
                        eprintln!("invalid --sync-mode: {}", other);
                        usage();
                    }
                };
            }
            "--group-sync-ms" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                group_sync_ms = args[i].parse().unwrap_or_else(|_| usage());
            }
            "--group-sync-batch" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                group_sync_batch = args[i].parse().unwrap_or_else(|_| usage());
            }
            "--max-concurrent-writes" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                max_concurrent_writes = args[i].parse().unwrap_or_else(|_| usage());
            }
            "--xor-batch-kb" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                xor_batch_kb = args[i].parse().unwrap_or_else(|_| usage());
                if xor_batch_kb == 0 {
                    usage();
                }
            }
            "--direct-align" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                direct_align = match args[i].parse::<usize>() {
                    Ok(v) if v >= 512 && v.is_power_of_two() && v % 512 == 0 => v,
                    _ => {
                        eprintln!("invalid --direct-align (need power of two >= 512)");
                        usage();
                    }
                };
            }
            "-h" | "--help" => usage(),
            "-V" | "--version" => {
                println!("rust-restic-rest {}", VERSION);
                process::exit(0);
            }
            other => {
                eprintln!("unknown argument: {}", other);
                usage();
            }
        }
        i += 1;
    }

    if let Some(rest) = listen.strip_prefix(':') {
        listen = format!("[::]:{}", rest);
    }

    let auth = match (auth_file, no_auth) {
        (Some(path), _) => match Auth::from_file(&path) {
            Ok(a) => Some(a),
            Err(e) => {
                eprintln!("failed to load --auth-file: {}", e);
                process::exit(1);
            }
        },
        (None, true) => None,
        (None, false) => {
            eprintln!("error: specify --auth-file FILE or --no-auth");
            process::exit(2);
        }
    };

    (
        Config {
            root,
            auth,
            no_verify_upload,
            append_only,
            zero_copy,
            direct_io,
            direct_xor,
            direct_align,
            direct_prealloc,
            direct_syncfs,
            direct_buffered_tail,
            single_tmp_dir,
            buffered_prealloc,
            buffered_dontneed,
            sync_mode,
            max_concurrent_writes,
            xor_batch_kb,
            group_sync_ms,
            group_sync_batch,
            write_gate: WriteGate::new(max_concurrent_writes),
            sync_group: SyncGroup::new(group_sync_ms, group_sync_batch),
        },
        listen,
    )
}

fn main() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    let (cfg, listen) = parse_args();
    let cfg = Arc::new(cfg);
    let listener = match TcpListener::bind(&listen) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("listen {} failed: {}", listen, e);
            process::exit(1);
        }
    };
    eprintln!(
        "rust-restic-rest {} listening on {} path={} auth={} append-only={} zero-copy={} verify-upload={} direct-io={} direct-xor={} align={} prealloc={} direct-syncfs={} buf-tail={} tmp-dir={} sync-mode={}({}ms/{}) max-writers={} xor-batch-kb={} buf-prealloc={} buf-dontneed={}",
        VERSION,
        listen,
        cfg.root.display(),
        cfg.auth.is_some(),
        cfg.append_only,
        cfg.zero_copy,
        !cfg.no_verify_upload,
        cfg.direct_io,
        cfg.direct_xor,
        cfg.direct_align,
        cfg.direct_prealloc,
        cfg.direct_syncfs,
        cfg.direct_buffered_tail,
        cfg.single_tmp_dir,
        cfg.sync_mode.as_str(),
        cfg.group_sync_ms,
        cfg.group_sync_batch,
        cfg.max_concurrent_writes,
        cfg.xor_batch_kb,
        cfg.buffered_prealloc,
        cfg.buffered_dontneed
    );

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let cfg = Arc::clone(&cfg);
                let _ = thread::Builder::new()
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        Conn::new(stream).serve(&cfg);
                    });
            }
            Err(e) => {
                eprintln!("accept: {}", e);
            }
        }
    }
}

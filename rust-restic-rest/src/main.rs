mod repo;
mod server;
mod sha256;
mod uring;

use repo::Config;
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
      --path DIR              repository data directory (default: /tmp/restic)\n\
      --listen ADDR           listen address (default: 0.0.0.0:8000)\n\
      --no-auth               accepted for rest-server compatibility (no auth)\n\
      --no-verify-upload      skip SHA-256 verification of uploaded blobs\n\
      --append-only           allow deleting locks only\n\
      --no-zero-copy          use sendfile() instead of io_uring splice\n\
      --direct-io             O_DIRECT temp files for no-verify uploads\n\
      --direct-xor            splice into /dev/xor_dio (XOR DMA O_DIRECT)\n\
      --direct-align N        O_DIRECT write alignment (default 4096)\n\
      --direct-prealoc        fallocate() temp file before O_DIRECT upload (default: on)\n\
      --no-direct-prealoc     disable fallocate() before O_DIRECT upload\n\
      --direct-syncfs         one syncfs() after rename instead of fsync(file)+fsync(dir) for O_DIRECT (default: on)\n\
      --no-direct-syncfs      use fsync(file)+fsync(dir) for O_DIRECT uploads\n\
  -h, --help                  show this help\n\
  -V, --version               show version",
        VERSION
    );
    process::exit(2);
}

fn parse_args() -> (Config, String) {
    let mut root = PathBuf::from("/tmp/restic");
    let mut listen = "0.0.0.0:8000".to_string();
    let mut no_verify_upload = false;
    let mut append_only = false;
    let mut zero_copy = true;
    let mut direct_io = false;
    let mut direct_xor = false;
    let mut direct_align = 4096usize;
    let mut direct_prealloc = true;
    let mut direct_syncfs = true;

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
            "--no-auth" => {}
            "--no-verify-upload" => no_verify_upload = true,
            "--append-only" => append_only = true,
            "--no-zero-copy" => zero_copy = false,
            "--direct-io" => direct_io = true,
            "--direct-xor" => direct_xor = true,
            "--direct-prealoc" => direct_prealloc = true,
            "--no-direct-prealoc" => direct_prealloc = false,
            "--direct-syncfs" => direct_syncfs = true,
            "--no-direct-syncfs" => direct_syncfs = false,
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
        listen = format!("0.0.0.0:{}", rest);
    }

    (
        Config {
            root,
            no_verify_upload,
            append_only,
            zero_copy,
            direct_io,
            direct_xor,
            direct_align,
            direct_prealloc,
            direct_syncfs,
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
        "rust-restic-rest {} listening on {} path={} zero-copy={} verify-upload={} direct-io={} direct-xor={} align={} prealloc={} direct-syncfs={}",
        VERSION,
        listen,
        cfg.root.display(),
        cfg.zero_copy,
        !cfg.no_verify_upload,
        cfg.direct_io,
        cfg.direct_xor,
        cfg.direct_align,
        cfg.direct_prealloc,
        cfg.direct_syncfs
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

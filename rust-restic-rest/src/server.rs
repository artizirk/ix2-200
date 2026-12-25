use crate::repo::{self, Config, Kind, SyncMode};
use libc::c_int;
use crate::sha256::{hex_lower, Sha256};
use crate::uring::Ring;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_HEADER: usize = 32 * 1024;
const SMALL_FILE_LIMIT: u64 = 64 * 1024;
const IO_BUF_SIZE: usize = 128 * 1024;
const MAX_UPLOAD: u64 = if (usize::MAX as u64) < (i64::MAX as u64) {
    usize::MAX as u64 - 4096
} else {
    i64::MAX as u64 - 4096
};

static TEMP_COUNTER: AtomicU32 = AtomicU32::new(0);

const IOC_WRITE: u32 = 1;
const fn ioc(dir: u32, ty: u8, nr: u8, size: u32) -> libc::c_int {
    ((dir << 30) | (size << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_int
}
const XOR_DIO_SET_TARGET: libc::c_int = ioc(IOC_WRITE, b'X', 1, 4);
const XOR_DIO_FINISH: libc::c_int = ioc(0, b'X', 2, 0);
const XOR_DIO_RESET: libc::c_int = ioc(0, b'X', 3, 0);

fn open_xor_dio() -> Option<RawFd> {
    let fd = unsafe {
        libc::open(
            b"/dev/xor_dio\0".as_ptr() as *const libc::c_char,
            libc::O_RDWR | libc::O_CLOEXEC,
        )
    };
    if fd < 0 { None } else { Some(fd) }
}

fn splice_fd(fd_in: RawFd, fd_out: RawFd, len: usize) -> io::Result<usize> {
    loop {
        let n = unsafe {
            libc::splice(
                fd_in,
                ptr::null_mut(),
                fd_out,
                ptr::null_mut(),
                len,
                0,
            )
        };
        if n >= 0 {
            return Ok(n as usize);
        }
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(e);
    }
}

fn write_fd_all(fd: RawFd, buf: &[u8]) -> io::Result<()> {
    let mut off = 0usize;
    while off < buf.len() {
        let n = unsafe {
            libc::write(
                fd,
                buf.as_ptr().add(off) as *const libc::c_void,
                buf.len() - off,
            )
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "xor_dio write zero"));
        }
        off += n as usize;
    }
    Ok(())
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub keep_alive: bool,
    pub content_length: Option<u64>,
    pub chunked: bool,
    pub expect_continue: bool,
    pub accept_v2: bool,
    pub range: Option<(u64, Option<u64>)>,
    pub authorization: Option<String>,
}

impl Request {
    fn has_body(&self) -> bool {
        self.chunked || self.content_length.map(|n| n > 0).unwrap_or(false)
    }
}

struct Mmap {
    ptr: *mut libc::c_void,
    len: usize,
}

impl Mmap {
    fn new(fd: RawFd, len: usize) -> io::Result<Self> {
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr, len })
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr, self.len);
        }
    }
}

struct AlignedBuf {
    ptr: *mut u8,
    len: usize,
    align: usize,
}

impl AlignedBuf {
    fn new(len: usize, align: usize) -> io::Result<Self> {
        let mut ptr: *mut libc::c_void = ptr::null_mut();
        let rc = unsafe { libc::posix_memalign(&mut ptr, align, len) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(Self { ptr: ptr as *mut u8, len, align })
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        unsafe {
            libc::free(self.ptr as *mut libc::c_void);
        }
    }
}

struct SplicePipe {
    r: RawFd,
    w: RawFd,
    size: usize,
}

impl SplicePipe {
    fn new(want_size: usize) -> io::Result<Self> {
        let mut fds = [0i32; 2];
        let ret = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
        if ret != 0 {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            // Default is 64 KiB; enlarge the pipe to fit the requested batch size
            // (falling back to 1 MiB if the larger request is rejected by pipe-max-size).
            let target = want_size.max(1024 * 1024) as libc::c_int;
            let mut r = libc::fcntl(fds[1], libc::F_SETPIPE_SZ, target);
            if r <= 0 && target > 1024 * 1024 {
                r = libc::fcntl(fds[1], libc::F_SETPIPE_SZ, 1024 * 1024);
            }
            let size = if r > 0 { r as usize } else { 64 * 1024 };
            let _ = libc::fcntl(fds[0], libc::F_SETFL, 0);
            Ok(Self { r: fds[0], w: fds[1], size })
        }
    }
}

impl Drop for SplicePipe {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.r);
            libc::close(self.w);
        }
    }
}

pub struct Conn {
    stream: TcpStream,
    fd: RawFd,
    rbuf: Vec<u8>,
    io_buf: Vec<u8>,
    direct_buf: Option<AlignedBuf>,
    ring: Option<Ring>,
    ring_broken: bool,
    splice_pipe: Option<SplicePipe>,
    xor_fd: Option<RawFd>,
    close: bool,
    body_consumed: bool,
}

impl Conn {
    pub fn new(stream: TcpStream) -> Self {
        let fd = stream.as_raw_fd();
        let _ = stream.set_nodelay(true);
        Self {
            stream,
            fd,
            rbuf: Vec::with_capacity(4096),
            io_buf: Vec::new(),
            direct_buf: None,
            ring: None,
            ring_broken: false,
            splice_pipe: None,
            xor_fd: None,
            close: false,
            body_consumed: false,
        }
    }

    pub fn serve(mut self, cfg: &Config) {
        loop {
            let req = match self.read_request() {
                Ok(Some(req)) => req,
                Ok(None) => break,
                Err(_) => break,
            };
            if let Some(ref auth) = cfg.auth {
                if !auth.check_header(req.authorization.as_deref()) {
                    self.close = true;
                    let _ = self.send_response(
                        401,
                        Some("text/plain"),
                        b"Unauthorized\n",
                        "WWW-Authenticate: Basic realm=\"restic\"\r\n",
                    );
                    break;
                }
            }
            if req.expect_continue && req.has_body() {
                if self.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
                    break;
                }
            }
            let keep = req.keep_alive && !self.close;
            self.body_consumed = false;
            if self.dispatch(cfg, &req).is_err() {
                break;
            }
            if !keep || self.close {
                break;
            }
            if req.has_body() && !self.body_consumed {
                if self.read_body(&req, |_| Ok(())).is_err() {
                    break;
                }
            }
        }
    }

    fn read_more(&mut self) -> io::Result<usize> {
        let mut tmp = [0u8; 4096];
        let n = self.stream.read(&mut tmp)?;
        if n > 0 {
            self.rbuf.extend_from_slice(&tmp[..n]);
        }
        Ok(n)
    }

    fn read_request(&mut self) -> io::Result<Option<Request>> {
        loop {
            if let Some(pos) = find_crlfcrlf(&self.rbuf) {
                let head: Vec<u8> = self.rbuf[..pos].to_vec();
                self.rbuf.drain(..pos + 4);
                return match parse_request(&head) {
                    Ok(req) => Ok(Some(req)),
                    Err(_) => {
                        self.close = true;
                        let _ = self.send_response(400, None, b"Bad Request\n", "");
                        Err(io::Error::new(io::ErrorKind::InvalidData, "bad request"))
                    }
                };
            }
            if self.rbuf.len() > MAX_HEADER {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "header too large"));
            }
            let n = self.read_more()?;
            if n == 0 {
                return Ok(None);
            }
        }
    }

    fn ensure_buf(&mut self) -> io::Result<()> {
        if self.rbuf.is_empty() {
            if self.read_more()? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected eof"));
            }
        }
        Ok(())
    }

    fn read_byte(&mut self) -> io::Result<u8> {
        self.ensure_buf()?;
        let b = self.rbuf[0];
        self.rbuf.drain(..1);
        Ok(b)
    }

    fn read_line(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
        out.clear();
        loop {
            if let Some(pos) = self.rbuf.iter().position(|&b| b == b'\n') {
                out.extend_from_slice(&self.rbuf[..pos]);
                self.rbuf.drain(..pos + 1);
                if out.last() == Some(&b'\r') {
                    out.pop();
                }
                return Ok(());
            }
            if self.rbuf.len() > 8192 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
            }
            if self.read_more()? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected eof"));
            }
        }
    }

    fn read_fixed_body<F>(&mut self, mut remaining: u64, sink: &mut F) -> io::Result<u64>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        let total = remaining;
        if !self.rbuf.is_empty() {
            let take = (self.rbuf.len() as u64).min(remaining) as usize;
            {
                let slice = &self.rbuf[..take];
                sink(slice)?;
            }
            self.rbuf.drain(..take);
            remaining -= take as u64;
        }
        if remaining > 0 {
            if self.io_buf.is_empty() {
                self.io_buf.resize(IO_BUF_SIZE, 0);
            }
            while remaining > 0 {
                let max = (remaining as usize).min(self.io_buf.len());
                let n = self.stream.read(&mut self.io_buf[..max])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected eof in body",
                    ));
                }
                sink(&self.io_buf[..n])?;
                remaining -= n as u64;
            }
        }
        Ok(total)
    }

    fn read_body<F>(&mut self, req: &Request, sink: F) -> io::Result<u64>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        let res = self.read_body_inner(req, sink);
        if res.is_ok() {
            self.body_consumed = true;
        }
        res
    }

    fn read_body_inner<F>(&mut self, req: &Request, mut sink: F) -> io::Result<u64>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        if req.chunked {
            let mut total = 0u64;
            let mut line = Vec::with_capacity(32);
            loop {
                self.read_line(&mut line)?;
                let s = std::str::from_utf8(&line)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk"))?;
                let size_part = s.split(';').next().unwrap_or("").trim();
                let size = u64::from_str_radix(size_part, 16)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
                if size == 0 {
                    loop {
                        self.read_line(&mut line)?;
                        if line.is_empty() {
                            break;
                        }
                    }
                    return Ok(total);
                }
                self.read_fixed_body(size, &mut sink)?;
                total = total.checked_add(size).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "chunked body overflow")
                })?;
                if total > MAX_UPLOAD {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "chunked body too large",
                    ));
                }
                let a = self.read_byte()?;
                let b = self.read_byte()?;
                if a != b'\r' || b != b'\n' {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "bad chunk end"));
                }
            }
        } else if let Some(len) = req.content_length {
            self.read_fixed_body(len, &mut sink)
        } else {
            Ok(0)
        }
    }

    fn header_bytes(
        &self,
        status: u16,
        content_type: Option<&str>,
        content_length: usize,
        extra: &str,
    ) -> Vec<u8> {
        let mut s = String::with_capacity(128);
        use std::fmt::Write as _;
        let _ = write!(
            s,
            "HTTP/1.1 {} {}\r\nContent-Length: {}\r\n",
            status,
            reason(status),
            content_length
        );
        if let Some(ct) = content_type {
            let _ = write!(s, "Content-Type: {}\r\n", ct);
        }
        if !extra.is_empty() {
            s.push_str(extra);
        }
        if self.close {
            s.push_str("Connection: close\r\n");
        }
        s.push_str("\r\n");
        s.into_bytes()
    }

    fn send_headers_more(
        &mut self,
        status: u16,
        content_type: Option<&str>,
        content_length: usize,
        extra: &str,
    ) -> io::Result<()> {
        let h = self.header_bytes(status, content_type, content_length, extra);
        let mut off = 0usize;
        while off < h.len() {
            let n = unsafe {
                libc::send(
                    self.fd,
                    h.as_ptr().add(off) as *const libc::c_void,
                    h.len() - off,
                    libc::MSG_MORE | libc::MSG_NOSIGNAL,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "send header zero"));
            }
            off += n as usize;
        }
        Ok(())
    }

    fn send_headers(
        &mut self,
        status: u16,
        content_type: Option<&str>,
        content_length: usize,
        extra: &str,
    ) -> io::Result<()> {
        let h = self.header_bytes(status, content_type, content_length, extra);
        self.stream.write_all(&h)
    }

    fn send_response(
        &mut self,
        status: u16,
        content_type: Option<&str>,
        body: &[u8],
        extra: &str,
    ) -> io::Result<()> {
        let head = self.header_bytes(status, content_type, body.len(), extra);
        if body.len() <= 16 * 1024 {
            let mut out = Vec::with_capacity(head.len() + body.len());
            out.extend_from_slice(&head);
            out.extend_from_slice(body);
            self.stream.write_all(&out)
        } else {
            self.stream.write_all(&head)?;
            self.stream.write_all(body)
        }
    }

    fn send_empty(&mut self, status: u16, extra: &str) -> io::Result<()> {
        self.send_response(status, None, b"", extra)
    }

    fn dispatch(&mut self, cfg: &Config, req: &Request) -> io::Result<()> {
        let (base, rem) = match repo::split_repo_path(&cfg.root, &req.path) {
            Some(v) => v,
            None => return self.send_empty(404, ""),
        };

        if rem == "/" {
            if req.method == "POST" {
                if query_has_flag(&req.query, "create", "true") {
                    return match repo::create_repo(&base) {
                        Ok(()) => self.send_empty(200, ""),
                        Err(_) => self.send_empty(500, ""),
                    };
                }
                return self.send_empty(400, "");
            }
            return self.send_empty(405, "Allow: POST\r\n");
        }

        if rem == "/config" {
            return self.handle_config(cfg, req, &base);
        }

        let (kind, rest) = match parse_kind_path(&rem) {
            Some(v) => v,
            None => return self.send_empty(404, ""),
        };

        if rest.is_empty() {
            if req.method == "GET" {
                return self.handle_list(req, &base, kind);
            }
            return self.send_empty(405, "Allow: GET\r\n");
        }

        let id = rest.trim_start_matches('/');
        if !repo::valid_id(id) {
            return self.send_empty(404, "");
        }

        match req.method.as_str() {
            "HEAD" => self.handle_head_file(&base, kind, id),
            "GET" => {
                let path = repo::blob_path(&base, kind, id);
                self.get_file_path(req, &path, cfg)
            }
            "POST" => self.handle_save_blob(req, cfg, &base, kind, id),
            "DELETE" => self.handle_delete_blob(req, cfg, &base, kind, id),
            _ => self.send_empty(405, "Allow: HEAD, GET, POST, DELETE\r\n"),
        }
    }

    fn handle_config(&mut self, cfg: &Config, req: &Request, base: &Path) -> io::Result<()> {
        let path = base.join("config");
        match req.method.as_str() {
            "HEAD" => match fs::metadata(&path) {
                Ok(md) => self.send_headers(200, Some("application/octet-stream"), md.len() as usize, ""),
                Err(e) if e.kind() == io::ErrorKind::NotFound => self.send_empty(404, ""),
                Err(_) => self.send_empty(500, ""),
            },
            "GET" => self.get_file_path(req, &path, cfg),
            "POST" => self.handle_save_config(cfg, req, &path),
            "DELETE" => {
                if cfg.append_only {
                    return self.send_empty(403, "");
                }
                match repo::remove_file_idempotent(&path) {
                    Ok(()) => self.send_empty(200, ""),
                    Err(_) => self.send_empty(500, ""),
                }
            }
            _ => self.send_empty(405, "Allow: HEAD, GET, POST, DELETE\r\n"),
        }
    }

    fn handle_head_file(&mut self, base: &Path, kind: Kind, id: &str) -> io::Result<()> {
        let path = repo::blob_path(base, kind, id);
        match fs::metadata(&path) {
            Ok(md) if md.is_file() => {
                self.send_headers(200, Some("application/octet-stream"), md.len() as usize, "")
            }
            Ok(_) => self.send_empty(404, ""),
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.send_empty(404, ""),
            Err(_) => self.send_empty(500, ""),
        }
    }

    fn handle_list(&mut self, req: &Request, base: &Path, kind: Kind) -> io::Result<()> {
        let v2 = req.accept_v2;
        match repo::list_blobs(base, kind, v2) {
            Ok(body) => {
                let ct = if v2 {
                    "application/vnd.x.restic.rest.v2"
                } else {
                    "application/vnd.x.restic.rest.v1"
                };
                self.send_response(200, Some(ct), &body, "")
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.send_empty(404, ""),
            Err(_) => self.send_empty(500, ""),
        }
    }

    fn handle_save_config(&mut self, cfg: &Config, req: &Request, path: &Path) -> io::Result<()> {
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if req.has_body() {
                    self.close = true;
                }
                return self.send_empty(403, "");
            }
            Err(_) => return self.send_empty(500, ""),
        };
        let res = self.read_body(req, |data| file.write_all(data));
        if let Err(e) = res {
            drop(file);
            let _ = fs::remove_file(path);
            return self.body_error_response(&e);
        }
        let _ = file.sync_all();
        drop(file);
        if cfg.sync_mode == SyncMode::Barrier {
            if let Ok(dir) = File::open(&cfg.root) {
                let _ = unsafe { libc::syncfs(dir.as_raw_fd()) };
            }
        }
        self.send_empty(200, "")
    }

    fn handle_save_blob(
        &mut self,
        req: &Request,
        cfg: &Config,
        base: &Path,
        kind: Kind,
        id: &str,
    ) -> io::Result<()> {
        if req
            .content_length
            .map(|n| n > MAX_UPLOAD)
            .unwrap_or(false)
        {
            if req.has_body() {
                self.close = true;
            }
            return self.send_empty(413, "");
        }
        let target = repo::blob_path(base, kind, id);
        match fs::metadata(&target) {
            Ok(_) => {
                if req.has_body() {
                    self.close = true;
                }
                return self.send_empty(403, "");
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return self.send_empty(500, ""),
        }

        let parent = target.parent().unwrap();
        let mut db = fs::DirBuilder::new();
        db.mode(0o700).recursive(true);
        if db.create(parent).is_err() {
            return self.send_empty(500, "");
        }

        let verify = !cfg.no_verify_upload;
        let large_body = !req.chunked
            && req.content_length.map(|n| n >= 64 * 1024).unwrap_or(false);
        let direct_upload = (cfg.direct_io || cfg.direct_xor) && !verify && large_body;

        let write_permit = if large_body && matches!(kind, Kind::Data) {
            cfg.write_gate.acquire()
        } else {
            None
        };

        let tmp_dir = if cfg.single_tmp_dir && matches!(kind, Kind::Data) {
            let td = base.join(".tmp");
            if db.create(&td).is_err() {
                return self.send_empty(500, "");
            }
            td
        } else {
            parent.to_path_buf()
        };

        let pid = std::process::id();
        let mut tmp_path = None;
        let mut file = None;
        for _ in 0..10 {
            let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanosec = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let candidate = tmp_dir.join(format!("{}.rust-restic-rest-tmp-{}-{}-{}", id, pid, n, nanosec));
            let mut opts = OpenOptions::new();
            opts.read(true).write(true).create_new(true).mode(0o600);
            if direct_upload {
                opts.custom_flags(libc::O_DIRECT);
            }
            match opts.open(&candidate)
            {
                Ok(f) => {
                    tmp_path = Some(candidate);
                    file = Some(f);
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return self.send_empty(500, ""),
            }
        }
        let (tmp_path, mut file) = match (tmp_path, file) {
            (Some(p), Some(f)) => (p, f),
            _ => return self.send_empty(500, ""),
        };

        let fast_splice = large_body;
        let mut hash_mismatch = false;
        let mut hasher = if verify && !fast_splice {
            Some(Sha256::new())
        } else {
            None
        };
        if direct_upload {
            let len = req.content_length.unwrap();
            let res = if cfg.direct_xor {
                match self.xor_upload_to_file(
                    len,
                    &file,
                    cfg.direct_prealloc,
                    cfg.direct_buffered_tail,
                    cfg.xor_batch_kb,
                ) {
                    Ok(Some(n)) => Ok(n),
                    Ok(None) => self.direct_upload_to_file(
                        len,
                        &file,
                        cfg.direct_align,
                        cfg.direct_prealloc,
                        cfg.direct_buffered_tail,
                    ),
                    Err(e) => Err(e),
                }
            } else {
                self.direct_upload_to_file(
                    len,
                    &file,
                    cfg.direct_align,
                    cfg.direct_prealloc,
                    cfg.direct_buffered_tail,
                )
            };
            if let Err(e) = res {
                drop(file);
                let _ = fs::remove_file(&tmp_path);
                return self.body_error_response(&e);
            }
            self.body_consumed = true;
        } else if fast_splice {
            let len = req.content_length.unwrap();
            if let Err(e) = self.splice_upload_to_file(len, &mut file, cfg.buffered_prealloc) {
                drop(file);
                let _ = fs::remove_file(&tmp_path);
                return self.body_error_response(&e);
            }
            self.body_consumed = true;
            if verify {
                match self.hash_file(&file, len) {
                    Ok(md) => {
                        let hex = hex_lower(&md);
                        if hex.as_slice() != id.as_bytes() {
                            hash_mismatch = true;
                        }
                    }
                    Err(e) => {
                        drop(file);
                        let _ = fs::remove_file(&tmp_path);
                        return self.body_error_response(&e);
                    }
                }
            }
        } else {
            let res = self.read_body(req, |data| {
                if let Some(h) = hasher.as_mut() {
                    h.update(data);
                }
                file.write_all(data)
            });
            if let Err(e) = res {
                drop(file);
                let _ = fs::remove_file(&tmp_path);
                return self.body_error_response(&e);
            }
        }

        if let Some(h) = hasher {
            let md = hex_lower(&h.finalize());
            if md.as_slice() != id.as_bytes() {
                hash_mismatch = true;
            }
        }
        if hash_mismatch {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return self.send_response(400, None, b"Bad Request\n", "");
        }

        #[derive(Clone, Copy)]
        enum EffectiveSync {
            Fsync,
            Syncfs,
            Group,
            Skip,
        }

        let eff_sync = match cfg.sync_mode {
            SyncMode::Default => {
                if direct_upload && cfg.direct_syncfs {
                    EffectiveSync::Syncfs
                } else {
                    EffectiveSync::Fsync
                }
            }
            SyncMode::Fsync => EffectiveSync::Fsync,
            SyncMode::Syncfs => EffectiveSync::Syncfs,
            SyncMode::Group => EffectiveSync::Group,
            SyncMode::Barrier => {
                if matches!(kind, Kind::Data) {
                    EffectiveSync::Skip
                } else {
                    EffectiveSync::Syncfs
                }
            }
        };

        let do_buf_dontneed = !direct_upload && large_body && cfg.buffered_dontneed;

        match eff_sync {
            EffectiveSync::Fsync => {
                if let Err(e) = file.sync_all() {
                    let code = e.raw_os_error();
                    if code != Some(libc::EINVAL) && code != Some(libc::ENOTSUP) {
                        drop(file);
                        let _ = fs::remove_file(&tmp_path);
                        return self.body_error_response(&e);
                    }
                }
                if do_buf_dontneed {
                    unsafe {
                        libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
                    }
                }
                drop(file);

                if fs::rename(&tmp_path, &target).is_err() {
                    let _ = fs::remove_file(&tmp_path);
                    return self.send_empty(500, "");
                }

                if let Ok(dir) = File::open(parent) {
                    if let Err(e) = dir.sync_all() {
                        let code = e.raw_os_error();
                        if code != Some(libc::EINVAL)
                            && code != Some(libc::ENOTSUP)
                            && code != Some(libc::ENOENT)
                        {
                            return self.send_empty(500, "");
                        }
                    }
                }
                drop(write_permit);
            }
            EffectiveSync::Syncfs => {
                if fs::rename(&tmp_path, &target).is_err() {
                    drop(file);
                    let _ = fs::remove_file(&tmp_path);
                    return self.send_empty(500, "");
                }
                if let Ok(dir) = File::open(&cfg.root) {
                    if unsafe { libc::syncfs(dir.as_raw_fd()) } != 0 {
                        drop(file);
                        return self.send_empty(500, "");
                    }
                } else {
                    drop(file);
                    return self.send_empty(500, "");
                }
                if do_buf_dontneed {
                    unsafe {
                        libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
                    }
                }
                drop(file);
                drop(write_permit);
            }
            EffectiveSync::Group => {
                if fs::rename(&tmp_path, &target).is_err() {
                    drop(file);
                    let _ = fs::remove_file(&tmp_path);
                    return self.send_empty(500, "");
                }
                // Release write serialization before waiting on group-commit tick so the
                // next connection can start writing immediately and join the next batch.
                drop(write_permit);
                if cfg.sync_group.wait_synced(&cfg.root).is_err() {
                    drop(file);
                    return self.send_empty(500, "");
                }
                if do_buf_dontneed {
                    unsafe {
                        libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
                    }
                }
                drop(file);
            }
            EffectiveSync::Skip => {
                if do_buf_dontneed {
                    unsafe {
                        libc::sync_file_range(
                            file.as_raw_fd(),
                            0,
                            0,
                            libc::SYNC_FILE_RANGE_WRITE,
                        );
                    }
                }
                drop(file);
                if fs::rename(&tmp_path, &target).is_err() {
                    let _ = fs::remove_file(&tmp_path);
                    return self.send_empty(500, "");
                }
                drop(write_permit);
            }
        }

        self.send_empty(200, "")
    }

    fn hash_file(&mut self, file: &File, len: u64) -> io::Result<[u8; 32]> {
        let mut hasher = Sha256::new();
        let map_len = len as usize;
        match Mmap::new(file.as_raw_fd(), map_len) {
            Ok(map) => {
                let data = unsafe {
                    std::slice::from_raw_parts(map.ptr as *const u8, map_len)
                };
                hasher.update(data);
                drop(map);
            }
            Err(_) => {
                let mut buf = vec![0u8; 128 * 1024];
                let mut off = 0u64;
                while off < len {
                    let want = ((len - off) as usize).min(buf.len());
                    file.read_exact_at(&mut buf[..want], off)?;
                    hasher.update(&buf[..want]);
                    off += want as u64;
                }
            }
        }
        Ok(hasher.finalize())
    }

    fn read_exact_tail(&mut self, buf: &mut [u8]) -> io::Result<()> {
        let mut off = 0usize;
        if !self.rbuf.is_empty() {
            let take = self.rbuf.len().min(buf.len());
            buf[..take].copy_from_slice(&self.rbuf[..take]);
            self.rbuf.drain(..take);
            off += take;
        }
        while off < buf.len() {
            match self.stream.read(&mut buf[off..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected eof in tail",
                    ));
                }
                Ok(n) => off += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn xor_upload_to_file(
        &mut self,
        total: u64,
        file: &File,
        prealloc: bool,
        buffered_tail: bool,
        xor_batch_kb: usize,
    ) -> io::Result<Option<u64>> {
        let xfd = match self.xor_fd {
            Some(fd) => fd,
            None => match open_xor_dio() {
                Some(fd) => {
                    self.xor_fd = Some(fd);
                    fd
                }
                None => return Ok(None),
            },
        };

        let want_pipe = xor_batch_kb * 1024;
        if !self.ensure_ring_pipe_size(want_pipe) {
            return Ok(None);
        }

        let file_fd = file.as_raw_fd();
        if unsafe {
            libc::ioctl(xfd, XOR_DIO_SET_TARGET, &file_fd as *const c_int)
        } < 0
        {
            /* Device may be a poisoned/old context: drop it so the next
             * request opens a fresh /dev/xor_dio context.
             */
            if let Some(fd) = self.xor_fd.take() {
                unsafe {
                    libc::close(fd);
                }
            }
            return Ok(None);
        }

        if prealloc {
            let padded = round_up(total, 4096);
            let mode = if buffered_tail {
                libc::FALLOC_FL_KEEP_SIZE
            } else {
                0
            };
            let rc = unsafe { libc::fallocate(file_fd, mode, 0, padded as libc::off_t) };
            if rc != 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EOPNOTSUPP) {
                    /* fall through */
                } else {
                    let _ = unsafe { libc::ioctl(xfd, XOR_DIO_RESET, 0 as c_int) };
                    return Err(e);
                }
            }
        }

        let dio_total = if buffered_tail {
            total & !4095u64
        } else {
            total
        };
        let tail_len = (total - dio_total) as usize;

        let result: io::Result<u64> = (|| {
            let mut written = 0u64;

            if !self.rbuf.is_empty() && dio_total > 0 {
                let take = (self.rbuf.len() as u64).min(dio_total) as usize;
                if take > 0 {
                    write_fd_all(xfd, &self.rbuf[..take])?;
                    self.rbuf.drain(..take);
                    written += take as u64;
                }
            }

            let sock_fd = self.fd;
            let (pipe_r, pipe_w, pipe_size) = {
                let p = self.splice_pipe.as_ref().unwrap();
                (p.r, p.w, p.size)
            };
            let batch_target = pipe_size.min(xor_batch_kb * 1024);
            let mut remaining = dio_total - written;

            while remaining > 0 {
                let cur_rem = batch_target - ((written % (batch_target as u64)) as usize);
                let target = remaining.min(cur_rem as u64) as usize;
                let mut buffered = 0usize;
                while buffered < target {
                    let want = target - buffered;
                    let flags = if buffered == 0 {
                        0
                    } else {
                        libc::SPLICE_F_NONBLOCK
                    };
                    let got = loop {
                        let n = unsafe {
                            libc::splice(
                                sock_fd,
                                ptr::null_mut(),
                                pipe_w,
                                ptr::null_mut(),
                                want,
                                flags,
                            )
                        };
                        if n >= 0 {
                            break Ok(n as usize);
                        }
                        let e = io::Error::last_os_error();
                        if e.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break Err(e);
                    };
                    match got {
                        Ok(0) => {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "unexpected eof in body",
                            ));
                        }
                        Ok(n) => {
                            buffered += n;
                            remaining -= n as u64;
                        }
                        Err(e)
                            if buffered > 0
                                && e.kind() == io::ErrorKind::WouldBlock =>
                        {
                            break;
                        }
                        Err(e) => return Err(e),
                    }
                }
                let mut off = 0usize;
                while off < buffered {
                    let n = splice_fd(pipe_r, xfd, buffered - off)?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "xor_dio splice zero",
                        ));
                    }
                    off += n;
                }
                written += buffered as u64;
            }

            if unsafe { libc::ioctl(xfd, XOR_DIO_FINISH, 0 as c_int) } < 0 {
                return Err(io::Error::last_os_error());
            }
            let _ = unsafe { libc::ioctl(xfd, XOR_DIO_RESET, 0 as c_int) };

            if buffered_tail {
                if tail_len > 0 {
                    let mut tail = [0u8; 4096];
                    self.read_exact_tail(&mut tail[..tail_len])?;
                    clear_o_direct(file_fd)?;
                    pwrite_all(file_fd, tail.as_ptr(), tail_len, dio_total)?;
                    written += tail_len as u64;
                }
            } else {
                file.set_len(total)?;
            }
            Ok(written)
        })();

        if result.is_err() {
            // Drop the pipe so any unread spliced bytes cannot contaminate a
            // subsequent request on the same connection.
            self.splice_pipe = None;
            if unsafe { libc::ioctl(xfd, XOR_DIO_RESET, 0 as c_int) } < 0 {
                if let Some(fd) = self.xor_fd.take() {
                    unsafe {
                        libc::close(fd);
                    }
                }
            }
        }
        result.map(Some)
    }

    fn direct_upload_to_file(
        &mut self,
        total: u64,
        file: &File,
        align: usize,
        prealloc: bool,
        buffered_tail: bool,
    ) -> io::Result<u64> {
        if align == 0 || align < 512 || !align.is_power_of_two() || align > 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad direct align"));
        }
        let file_fd = file.as_raw_fd();
        let tail_align = if buffered_tail { align.max(4096) } else { align };

        if prealloc {
            let padded = round_up(total, tail_align as u64);
            let mode = if buffered_tail {
                libc::FALLOC_FL_KEEP_SIZE
            } else {
                0
            };
            let rc = unsafe { libc::fallocate(file_fd, mode, 0, padded as libc::off_t) };
            if rc != 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::EOPNOTSUPP) {
                    return Err(e);
                }
            }
        }

        let chunk = (1024 * 1024 / align).max(1) * align;
        let need_new = match self.direct_buf.as_ref() {
            Some(b) => b.len != chunk || b.align != align,
            None => true,
        };
        if need_new {
            self.direct_buf = Some(AlignedBuf::new(chunk, align)?);
        }
        let buf_ptr = self.direct_buf.as_ref().unwrap().ptr;
        let mut received: u64 = 0;
        let mut filled: usize = 0;
        let mut offset: u64 = 0;

        // Consume body bytes that were read together with the HTTP headers.
        if !self.rbuf.is_empty() {
            let take = (self.rbuf.len() as u64).min(total) as usize;
            if take > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(self.rbuf.as_ptr(), buf_ptr, take);
                }
                self.rbuf.drain(..take);
                received += take as u64;
                filled += take;
            }
        }

        loop {
            if filled == chunk {
                pwrite_all(file_fd, buf_ptr, chunk, offset)?;
                offset += chunk as u64;
                filled = 0;
            }
            if received == total {
                break;
            }
            let space = chunk - filled;
            let want = ((total - received) as usize).min(space);
            let n = loop {
                let slice = unsafe {
                    std::slice::from_raw_parts_mut(buf_ptr.add(filled), want)
                };
                match self.stream.read(slice) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected eof in body",
                ));
            }
            received += n as u64;
            filled += n;
        }

        if filled > 0 {
            if buffered_tail {
                let aligned_part = filled & !(tail_align - 1);
                let tail_part = filled - aligned_part;
                if aligned_part > 0 {
                    pwrite_all(file_fd, buf_ptr, aligned_part, offset)?;
                    offset += aligned_part as u64;
                }
                if tail_part > 0 {
                    clear_o_direct(file_fd)?;
                    pwrite_all(
                        file_fd,
                        unsafe { buf_ptr.add(aligned_part) },
                        tail_part,
                        offset,
                    )?;
                    offset += tail_part as u64;
                }
            } else {
                let write_len = round_up(filled as u64, align as u64) as usize;
                if write_len > chunk {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad tail"));
                }
                unsafe {
                    ptr::write_bytes(buf_ptr.add(filled), 0, write_len - filled);
                }
                pwrite_all(file_fd, buf_ptr, write_len, offset)?;
                offset += write_len as u64;
                file.set_len(total)?;
            }
        } else if !buffered_tail {
            file.set_len(total)?;
        }

        let _ = offset;
        Ok(total)
    }

    fn splice_upload_to_file(
        &mut self,
        total: u64,
        file: &mut File,
        prealloc: bool,
    ) -> io::Result<u64> {
        if prealloc {
            let rc = unsafe {
                libc::fallocate(
                    file.as_raw_fd(),
                    libc::FALLOC_FL_KEEP_SIZE,
                    0,
                    total as libc::off_t,
                )
            };
            if rc != 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::EOPNOTSUPP) {
                    return Err(e);
                }
            }
        }
        let mut written: u64 = 0;

        // First consume any body bytes that were already buffered together
        // with the HTTP request headers.
        if !self.rbuf.is_empty() {
            let take = (self.rbuf.len() as u64).min(total) as usize;
            {
                let slice = &self.rbuf[..take];
                file.write_all(slice)?;
            }
            self.rbuf.drain(..take);
            written += take as u64;
        }
        if written == total {
            return Ok(written);
        }
        if !self.ensure_ring_pipe() {
            // Fall back to the regular buffered path.
            let file_ref = file;
            let start = written;
            let remaining = total - start;
            let res = self.read_fixed_body(remaining, &mut |data| file_ref.write_all(data));
            return res.map(|n| start + n);
        }

        let mut ring = self.ring.take().unwrap();
        let pipe = self.splice_pipe.take().unwrap();
        let file_fd = file.as_raw_fd();
        let sock_fd = self.fd;
        let mut offset = written;

        let result: io::Result<u64> = (|| {
            let batch_target = pipe.size.min(256 * 1024);
            let mut remaining = total - written;
            while remaining > 0 {
                let mut buffered = 0usize;
                while remaining > 0 && buffered < batch_target {
                    let want = (remaining as usize).min(pipe.size - buffered);
                    let got = match ring.splice_socket_to_pipe(sock_fd, pipe.w, want) {
                        Ok(0) => {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "unexpected eof in body",
                            ))
                        }
                        Ok(n) => n,
                        Err(e) => return Err(e),
                    };
                    buffered += got;
                    remaining -= got as u64;
                }
                let mut left = buffered;
                let mut pipe_off = 0usize;
                while left > 0 {
                    match ring.splice_pipe_to_file(pipe.r, file_fd, offset + pipe_off as u64, left) {
                        Ok(0) => {
                            return Err(io::Error::new(io::ErrorKind::WriteZero, "splice file zero"))
                        }
                        Ok(n) => {
                            left -= n;
                            pipe_off += n;
                        }
                        Err(e) => return Err(e),
                    }
                }
                offset += buffered as u64;
            }
            Ok(offset)
        })();

        self.ring = Some(ring);
        self.splice_pipe = Some(pipe);
        result
    }

    fn ensure_ring_pipe(&mut self) -> bool {
        self.ensure_ring_pipe_size(1024 * 1024)
    }

    fn ensure_ring_pipe_size(&mut self, want_size: usize) -> bool {
        if self.ring.is_none() && !self.ring_broken {
            match Ring::new(32) {
                Ok(r) => self.ring = Some(r),
                Err(_) => {
                    self.ring_broken = true;
                    return false;
                }
            }
        }
        if self.ring.is_none() {
            return false;
        }
        if self.splice_pipe.as_ref().map(|p| p.size < want_size).unwrap_or(true) {
            if self.splice_pipe.is_none() || want_size > 1024 * 1024 {
                match SplicePipe::new(want_size) {
                    Ok(p) => self.splice_pipe = Some(p),
                    Err(_) => return self.splice_pipe.is_some(),
                }
            }
        }
        true
    }

    fn handle_delete_blob(
        &mut self,
        req: &Request,
        cfg: &Config,
        base: &Path,
        kind: Kind,
        id: &str,
    ) -> io::Result<()> {
        let _ = req;
        if cfg.append_only && !matches!(kind, Kind::Locks) {
            return self.send_empty(403, "");
        }
        let path = repo::blob_path(base, kind, id);
        match repo::remove_file_idempotent(&path) {
            Ok(()) => self.send_empty(200, ""),
            Err(_) => self.send_empty(500, ""),
        }
    }

    fn body_error_response(&mut self, e: &io::Error) -> io::Result<()> {
        self.close = true;
        match e.kind() {
            io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData => {
                self.send_response(400, None, b"Bad Request\n", "")
            }
            _ => match e.raw_os_error() {
                Some(libc::ENOSPC) | Some(libc::EDQUOT) => self.send_empty(507, ""),
                _ => self.send_empty(500, ""),
            },
        }
    }

    // ---- file serving (small buffered / large zero-copy io_uring) ----

    fn get_file_path(&mut self, req: &Request, path: &Path, cfg: &Config) -> io::Result<()> {
        let file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return self.send_empty(404, ""),
            Err(_) => return self.send_empty(500, ""),
        };
        let md = match file.metadata() {
            Ok(m) => m,
            Err(_) => return self.send_empty(500, ""),
        };
        if !md.is_file() {
            return self.send_empty(404, "");
        }
        let size = md.len();

        let mut status = 200u16;
        let mut start = 0u64;
        let mut length = size;
        let mut extra = String::from("Accept-Ranges: bytes\r\n");

        if let Some((rstart, rend)) = req.range {
            if rstart < size {
                let end = match rend {
                    Some(e) => e.min(size - 1),
                    None => size - 1,
                };
                if end >= rstart {
                    status = 206;
                    start = rstart;
                    length = end - rstart + 1;
                    extra.push_str(&format!("Content-Range: bytes {}-{}/{}\r\n", rstart, end, size));
                }
            }
        }

        let ct = "application/octet-stream";

        if req.method == "HEAD" || length == 0 {
            return self.send_headers(status, Some(ct), length as usize, &extra);
        }

        if length <= SMALL_FILE_LIMIT {
            let mut body = vec![0u8; length as usize];
            if file.read_exact_at(&mut body, start).is_err() {
                return self.send_empty(500, "");
            }
            let head = self.header_bytes(status, Some(ct), body.len(), &extra);
            let mut out = Vec::with_capacity(head.len() + body.len());
            out.extend_from_slice(&head);
            out.extend_from_slice(&body);
            return self.stream.write_all(&out);
        }

        unsafe {
            libc::posix_fadvise(
                file.as_raw_fd(),
                start as libc::off_t,
                length as libc::off_t,
                libc::POSIX_FADV_SEQUENTIAL,
            );
        }
        self.send_headers_more(status, Some(ct), length as usize, &extra)?;
        let res = self.send_file_body(&file, start, length, cfg.zero_copy);
        if length >= 1024 * 1024 {
            unsafe {
                libc::posix_fadvise(
                    file.as_raw_fd(),
                    start as libc::off_t,
                    length as libc::off_t,
                    libc::POSIX_FADV_DONTNEED,
                );
            }
        }
        res
    }

    fn sendfile_body(&mut self, file: &File, start: u64, length: u64) -> io::Result<()> {
        let mut off = start as libc::off_t;
        let mut remaining = length;
        let in_fd = file.as_raw_fd();
        while remaining > 0 {
            let chunk = remaining.min(1 << 30) as usize;
            let n = unsafe {
                libc::sendfile(
                    self.fd,
                    in_fd,
                    &mut off,
                    chunk as libc::size_t,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "sendfile eof"));
            }
            remaining -= n as u64;
        }
        Ok(())
    }

    fn send_file_body(
        &mut self,
        file: &File,
        start: u64,
        length: u64,
        zero_copy: bool,
    ) -> io::Result<()> {
        if !zero_copy {
            return self.sendfile_body(file, start, length);
        }
        self.splice_body(file, start, length)
    }

    fn splice_body(&mut self, file: &File, start: u64, length: u64) -> io::Result<()> {
        if !self.ensure_ring_pipe() {
            return self.sendfile_body(file, start, length);
        }

        let mut ring = self.ring.take().unwrap();
        let pipe = self.splice_pipe.take().unwrap();
        let file_fd = file.as_raw_fd();
        let fd = self.fd;
        let mut sent: u64 = 0;
        let mut fell_back = false;

        while sent < length {
            let want = ((length - sent) as usize).min(pipe.size);
            let got = match ring.splice_file_to_pipe(file_fd, pipe.w, start + sent, want) {
                Ok(n) if n > 0 => n,
                Ok(_) => {
                    self.ring = Some(ring);
                    self.splice_pipe = Some(pipe);
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "splice file eof"));
                }
                Err(e) => {
                    if sent == 0
                        && matches!(
                            e.raw_os_error(),
                            Some(libc::EOPNOTSUPP) | Some(libc::EINVAL) | Some(libc::ENOSYS)
                        )
                    {
                        fell_back = true;
                        0
                    } else {
                        self.ring = Some(ring);
                        self.splice_pipe = Some(pipe);
                        return Err(e);
                    }
                }
            };
            if fell_back {
                break;
            }
            let mut left = got;
            let more_chunks = sent + (got as u64) < length;
            while left > 0 {
                match ring.splice_pipe_to_socket(fd, pipe.r, left, more_chunks) {
                    Ok(n) if n > 0 => left -= n,
                    Ok(_) => {
                        self.ring = Some(ring);
                        self.splice_pipe = Some(pipe);
                        return Err(io::Error::new(io::ErrorKind::WriteZero, "splice socket zero"));
                    }
                    Err(e) => {
                        self.ring = Some(ring);
                        self.splice_pipe = Some(pipe);
                        return Err(e);
                    }
                }
            }
            sent += got as u64;
        }

        self.ring = Some(ring);
        self.splice_pipe = Some(pipe);
        if fell_back {
            self.ring_broken = true;
            return self.sendfile_body(file, start, length);
        }
        Ok(())
    }

}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(fd) = self.xor_fd.take() {
            unsafe {
                libc::close(fd);
            }
        }
    }
}

fn clear_o_direct(fd: c_int) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if (flags & libc::O_DIRECT) != 0 {
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_DIRECT) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn round_up(v: u64, align: u64) -> u64 {
    v.saturating_add(align - 1) & !(align - 1)
}

fn pwrite_all(fd: c_int, ptr: *const u8, len: usize, offset: u64) -> io::Result<()> {
    let mut done = 0usize;
    while done < len {
        let n = unsafe {
            libc::pwrite(
                fd,
                ptr.add(done) as *const libc::c_void,
                len - done,
                (offset + done as u64) as libc::off_t,
            )
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "pwrite zero"));
        }
        done += n as usize;
    }
    Ok(())
}

fn find_crlfcrlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_request(head: &[u8]) -> Result<Request, ()> {
    let text = std::str::from_utf8(head).map_err(|_| ())?;
    let mut lines = text.split('\n');
    let first = lines.next().ok_or(())?.trim_end_matches('\r');
    let mut it = first.split_whitespace();
    let method = it.next().ok_or(())?.to_string();
    let target = it.next().ok_or(())?;
    let version = it.next().unwrap_or("HTTP/1.1");

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };

    let mut content_length = None;
    let mut chunked = false;
    let mut expect_continue = false;
    let mut accept_v2 = false;
    let mut conn_close = false;
    let mut conn_keep = false;
    let mut range = None;
    let mut authorization = None;

    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        let (name, value) = match line.split_once(':') {
            Some(v) => v,
            None => continue,
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if let Ok(n) = value.parse::<u64>() {
                content_length = Some(n);
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        } else if name.eq_ignore_ascii_case("expect") {
            if value.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            }
        } else if name.eq_ignore_ascii_case("accept") {
            if value.contains("application/vnd.x.restic.rest.v2") {
                accept_v2 = true;
            }
        } else if name.eq_ignore_ascii_case("connection") {
            let lower = value.to_ascii_lowercase();
            if lower.split(',').any(|s| s.trim() == "close") {
                conn_close = true;
            }
            if lower.split(',').any(|s| s.trim() == "keep-alive") {
                conn_keep = true;
            }
        } else if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("range") && value.starts_with("bytes=") {
            let spec = &value[6..];
            let spec = spec.split(',').next().unwrap_or(spec).trim();
            if let Some((a, b)) = spec.split_once('-') {
                let astart = a.trim().parse::<u64>().ok();
                let bend = if b.trim().is_empty() {
                    None
                } else {
                    b.trim().parse::<u64>().ok()
                };
                if let Some(s) = astart {
                    range = Some((s, bend));
                } else if let Some(suffix) = bend {
                    // Suffix range: bytes=-N. Mark as invalid/ignored here;
                    // restic does not use it for blobs.
                    let _ = suffix;
                }
            }
        }
    }

    let http11 = !version.eq_ignore_ascii_case("HTTP/1.0");
    let keep_alive = if http11 { !conn_close } else { conn_keep };

    Ok(Request {
        method,
        path,
        query,
        keep_alive,
        content_length,
        chunked,
        expect_continue,
        accept_v2,
        range,
        authorization,
    })
}

fn query_has_flag(query: &str, key: &str, value: &str) -> bool {
    query.split('&').any(|part| {
        let (k, v) = match part.split_once('=') {
            Some(v) => v,
            None => return false,
        };
        k == key && v == value
    })
}

fn parse_kind_path(rem: &str) -> Option<(Kind, &str)> {
    let rest = rem.strip_prefix('/')?;
    let (kind_s, tail) = match rest.split_once('/') {
        Some((k, t)) => (k, Some(t)),
        None => (rest, None),
    };
    let kind = Kind::from_str(kind_s)?;
    let tail = tail.unwrap_or("");
    Some((kind, tail))
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        416 => "Range Not Satisfiable",
        500 => "Internal Server Error",
        507 => "Insufficient Storage",
        _ => "Error",
    }
}

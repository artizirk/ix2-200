use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SyncMode {
    /// Legacy default: syncfs after rename for O_DIRECT when direct_syncfs=true,
    /// fsync(file)+fsync(dir) for buffered uploads.
    Default,
    /// Separate fsync(file) + rename + fsync(dir) for all uploads.
    Fsync,
    /// Single syncfs(root) after rename for all uploads.
    Syncfs,
    /// Fixed-tick / group-commit syncfs(root) after rename for all uploads.
    Group,
    /// Skip per-data-pack sync; run syncfs(root) on index/snapshots/keys/locks/config.
    Barrier,
}

impl SyncMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SyncMode::Default => "default",
            SyncMode::Fsync => "fsync",
            SyncMode::Syncfs => "syncfs",
            SyncMode::Group => "group",
            SyncMode::Barrier => "barrier",
        }
    }
}

pub struct WriteGate {
    max: usize,
    active: Mutex<usize>,
    cv: Condvar,
}

pub struct WritePermit<'a> {
    gate: &'a WriteGate,
}

impl WriteGate {
    pub fn new(max: usize) -> Self {
        Self {
            max,
            active: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    pub fn acquire(&self) -> Option<WritePermit<'_>> {
        if self.max == 0 {
            return None;
        }
        let mut guard = self.active.lock().unwrap();
        while *guard >= self.max {
            guard = self.cv.wait(guard).unwrap();
        }
        *guard += 1;
        Some(WritePermit { gate: self })
    }
}

impl Drop for WritePermit<'_> {
    fn drop(&mut self) {
        let mut guard = self.gate.active.lock().unwrap();
        *guard -= 1;
        self.gate.cv.notify_one();
    }
}

struct SyncGroupState {
    completed_gen: u64,
    in_flight_gen: u64,
    syncing: bool,
    waiters_cur: usize,
    waiters_next: usize,
    last_err: Option<i32>,
}

pub struct SyncGroup {
    tick_ms: u64,
    batch: usize,
    mu: Mutex<SyncGroupState>,
    cv: Condvar,
}

impl SyncGroup {
    pub fn new(tick_ms: u64, batch: usize) -> Self {
        Self {
            tick_ms,
            batch: batch.max(1),
            mu: Mutex::new(SyncGroupState {
                completed_gen: 0,
                in_flight_gen: 0,
                syncing: false,
                waiters_cur: 0,
                waiters_next: 0,
                last_err: None,
            }),
            cv: Condvar::new(),
        }
    }

    pub fn wait_synced(&self, root: &Path) -> io::Result<()> {
        let mut st = self.mu.lock().unwrap();
        let target_gen = if st.syncing {
            st.waiters_next += 1;
            st.in_flight_gen + 1
        } else {
            st.waiters_cur += 1;
            if st.waiters_cur >= self.batch {
                self.cv.notify_all();
            }
            st.completed_gen + 1
        };

        let deadline = Instant::now() + Duration::from_millis(self.tick_ms);
        loop {
            if st.completed_gen >= target_gen {
                if let Some(code) = st.last_err {
                    return Err(io::Error::from_raw_os_error(code));
                }
                return Ok(());
            }
            if !st.syncing {
                let now = Instant::now();
                let ready = st.waiters_cur >= self.batch || now >= deadline;
                if ready {
                    st.syncing = true;
                    let gen = st.completed_gen + 1;
                    st.in_flight_gen = gen;
                    drop(st);

                    let sync_res = (|| -> io::Result<()> {
                        let dir = File::open(root)?;
                        if unsafe { libc::syncfs(dir.as_raw_fd()) } != 0 {
                            return Err(io::Error::last_os_error());
                        }
                        Ok(())
                    })();

                    let err_code = sync_res.as_ref().err().and_then(|e| e.raw_os_error());
                    st = self.mu.lock().unwrap();
                    st.completed_gen = gen;
                    st.syncing = false;
                    st.waiters_cur = st.waiters_next;
                    st.waiters_next = 0;
                    st.last_err = err_code;
                    self.cv.notify_all();
                    return sync_res;
                } else {
                    let rem = deadline.saturating_duration_since(now);
                    let (new_st, _) = self.cv.wait_timeout(st, rem).unwrap();
                    st = new_st;
                }
            } else {
                st = self.cv.wait(st).unwrap();
            }
        }
    }
}

pub struct Config {
    pub root: PathBuf,
    pub auth: Option<crate::auth::Auth>,
    pub no_verify_upload: bool,
    pub append_only: bool,
    pub zero_copy: bool,
    pub direct_io: bool,
    pub direct_xor: bool,
    pub direct_align: usize,
    pub direct_prealloc: bool,
    pub direct_syncfs: bool,
    pub direct_buffered_tail: bool,
    pub single_tmp_dir: bool,
    pub buffered_prealloc: bool,
    pub buffered_dontneed: bool,
    pub sync_mode: SyncMode,
    pub max_concurrent_writes: usize,
    pub xor_batch_kb: usize,
    pub group_sync_ms: u64,
    pub group_sync_batch: usize,
    pub write_gate: WriteGate,
    pub sync_group: SyncGroup,
}

#[derive(Clone, Copy)]
pub enum Kind {
    Data,
    Index,
    Keys,
    Locks,
    Snapshots,
}

impl Kind {
    pub fn from_str(s: &str) -> Option<Kind> {
        match s {
            "data" => Some(Kind::Data),
            "index" => Some(Kind::Index),
            "keys" => Some(Kind::Keys),
            "locks" => Some(Kind::Locks),
            "snapshots" => Some(Kind::Snapshots),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Data => "data",
            Kind::Index => "index",
            Kind::Keys => "keys",
            Kind::Locks => "locks",
            Kind::Snapshots => "snapshots",
        }
    }

    pub fn hashed(self) -> bool {
        matches!(self, Kind::Data)
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_reserved(s: &str) -> bool {
    matches!(s, "data" | "index" | "keys" | "locks" | "snapshots" | "config")
}

/// Split a request URL path into (repository base directory, path remainder).
/// Mirrors rest-server's up-to-two-subfolder layout.
pub fn split_repo_path(root: &Path, url_path: &str) -> Option<(PathBuf, String)> {
    let raw = url_path.strip_prefix('/')?;
    let parts: Vec<&str> = raw.split('/').filter(|s| !s.is_empty()).collect();

    let mut folder: Vec<&str> = Vec::new();
    let mut idx = 0;
    while idx < parts.len() && folder.len() < 2 && !is_reserved(parts[idx]) {
        let seg = parts[idx];
        if seg == "." || seg == ".." || seg.contains('\0') {
            return None;
        }
        folder.push(seg);
        idx += 1;
    }

    let remainder = if idx < parts.len() {
        format!("/{}", parts[idx..].join("/"))
    } else {
        "/".to_string()
    };

    let mut base = root.to_path_buf();
    for seg in &folder {
        base.push(seg);
    }
    Some((base, remainder))
}

pub fn blob_path(base: &Path, kind: Kind, id: &str) -> PathBuf {
    if kind.hashed() {
        base.join(kind.as_str()).join(&id[..2]).join(id)
    } else {
        base.join(kind.as_str()).join(id)
    }
}

pub fn create_repo(path: &Path) -> io::Result<()> {
    let mkdir = |p: &Path| -> io::Result<()> {
        let mut b = fs::DirBuilder::new();
        b.mode(0o700);
        match b.create(p) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e),
        }
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    for kind in ["data", "index", "keys", "locks", "snapshots"] {
        mkdir(&path.join(kind))?;
    }
    for i in 0..256u32 {
        mkdir(&path.join("data").join(format!("{:02x}", i)))?;
    }
    Ok(())
}

pub fn remove_file_idempotent(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn push_json_escaped(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    for b in s.bytes() {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x00..=0x1f => {
                out.extend_from_slice(format!("\\u{:04x}", b).as_bytes());
            }
            _ => out.push(b),
        }
    }
    out.push(b'"');
}

pub fn list_blobs(base: &Path, kind: Kind, v2: bool) -> io::Result<Vec<u8>> {
    let mut items: Vec<(String, u64)> = Vec::new();

    if kind.hashed() {
        let data_dir = base.join(kind.as_str());
        for entry in fs::read_dir(&data_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let sub = entry.path();
            for subentry in fs::read_dir(&sub)? {
                let subentry = subentry?;
                let name = subentry.file_name().to_string_lossy().into_owned();
                let size = subentry.metadata()?.len();
                items.push((name, size));
            }
        }
    } else {
        let dir = base.join(kind.as_str());
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let size = entry.metadata()?.len();
            items.push((name, size));
        }
    }

    items.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::with_capacity(items.len() * 32 + 2);
    out.push(b'[');
    for (i, (name, size)) in items.iter().enumerate() {
        if i != 0 {
            out.push(b',');
        }
        if v2 {
            out.extend_from_slice(b"{\"name\":");
            push_json_escaped(&mut out, name);
            out.extend_from_slice(b",\"size\":");
            out.extend_from_slice(size.to_string().as_bytes());
            out.push(b'}');
        } else {
            push_json_escaped(&mut out, name);
        }
    }
    out.push(b']');
    Ok(out)
}

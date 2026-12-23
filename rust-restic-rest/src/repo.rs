use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

pub struct Config {
    pub root: PathBuf,
    pub no_verify_upload: bool,
    pub append_only: bool,
    pub zero_copy: bool,
    pub direct_io: bool,
    pub direct_xor: bool,
    pub direct_align: usize,
    pub direct_prealloc: bool,
    pub direct_syncfs: bool,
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

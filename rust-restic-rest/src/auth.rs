use crate::sha256::Sha256;
use std::fs;
use std::io;
use std::path::Path;

enum Secret {
    Plain(Vec<u8>),
    Sha256([u8; 32]),
}

struct Entry {
    user: Vec<u8>,
    secret: Secret,
}

pub struct Auth {
    entries: Vec<Entry>,
}

impl Auth {
    pub fn from_file(path: &Path) -> io::Result<Self> {
        let content = fs::read_to_string(path)?;
        let mut entries = Vec::new();
        for (idx, raw_line) in content.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (user, rest) = line.split_once(':').ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}:{}: expected user:password or user:sha256:<hex>", path.display(), idx + 1),
                )
            })?;
            if user.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}:{}: empty username", path.display(), idx + 1),
                ));
            }
            let secret = if let Some(hex) = rest.strip_prefix("sha256:") {
                let digest = parse_hex32(hex).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{}:{}: invalid sha256 hex digest", path.display(), idx + 1),
                    )
                })?;
                Secret::Sha256(digest)
            } else {
                Secret::Plain(rest.as_bytes().to_vec())
            };
            entries.push(Entry {
                user: user.as_bytes().to_vec(),
                secret,
            });
        }
        if entries.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: no credentials found", path.display()),
            ));
        }
        Ok(Self { entries })
    }

    pub fn check_header(&self, header: Option<&str>) -> bool {
        let header = match header {
            Some(h) => h.trim(),
            None => return false,
        };
        let mut parts = header.splitn(2, char::is_whitespace);
        let scheme = match parts.next() {
            Some(s) if s.eq_ignore_ascii_case("basic") => s,
            _ => return false,
        };
        let _ = scheme;
        let b64 = match parts.next() {
            Some(v) => v.trim(),
            None => return false,
        };
        let decoded = match decode_base64(b64.as_bytes()) {
            Some(d) => d,
            None => return false,
        };
        let sep = match decoded.iter().position(|&b| b == b':') {
            Some(i) => i,
            None => return false,
        };
        let user = &decoded[..sep];
        let pass = &decoded[sep + 1..];
        let mut h = Sha256::new();
        h.update(pass);
        let pass_sha = h.finalize();

        let mut ok = 0u8;
        for entry in &self.entries {
            let user_ok = ct_eq(&entry.user, user);
            let pass_ok = match &entry.secret {
                Secret::Plain(p) => ct_eq(p, pass),
                Secret::Sha256(d) => ct_eq(d, &pass_sha),
            };
            ok |= user_ok & pass_ok;
        }
        ok == 1
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> u8 {
    if a.len() != b.len() {
        return 0;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    if diff == 0 { 1 } else { 0 }
}

fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[2 * i])?;
        let lo = hex_nibble(bytes[2 * i + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() || input.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    for chunk in input.chunks_exact(4) {
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            if chunk[3] != b'=' {
                return None;
            }
            break;
        }
        let c = b64_val(chunk[2])?;
        out.push((b << 4) | (c >> 2));
        if chunk[3] == b'=' {
            break;
        }
        let d = b64_val(chunk[3])?;
        out.push((c << 6) | d);
    }
    Some(out)
}

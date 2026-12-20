use std::ffi::c_void;
use std::os::raw::{c_int, c_uchar};

#[repr(C)]
struct Sha256Ctx {
    h: [u32; 8],
    nl: u32,
    nh: u32,
    data: [u32; 16],
    num: u32,
    md_len: u32,
}

extern "C" {
    fn SHA256_Init(c: *mut Sha256Ctx) -> c_int;
    fn SHA256_Update(c: *mut Sha256Ctx, data: *const c_void, len: usize) -> c_int;
    fn SHA256_Final(md: *mut c_uchar, c: *mut Sha256Ctx) -> c_int;
}

pub struct Sha256 {
    ctx: Sha256Ctx,
}

impl Sha256 {
    pub fn new() -> Self {
        let mut ctx: Sha256Ctx = unsafe { std::mem::zeroed() };
        let ok = unsafe { SHA256_Init(&mut ctx) };
        assert!(ok == 1, "SHA256_Init failed");
        Self { ctx }
    }

    #[inline]
    pub fn update(&mut self, data: &[u8]) {
        if !data.is_empty() {
            unsafe {
                SHA256_Update(&mut self.ctx, data.as_ptr() as *const c_void, data.len());
            }
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let mut md = [0u8; 32];
        let ok = unsafe { SHA256_Final(md.as_mut_ptr(), &mut self.ctx) };
        assert!(ok == 1, "SHA256_Final failed");
        md
    }
}

pub fn hex_lower(md: &[u8; 32]) -> [u8; 64] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 64];
    for (i, b) in md.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0xf) as usize];
    }
    out
}

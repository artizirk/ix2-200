//! Minimal raw io_uring wrapper: just enough for zero-copy TCP sends.
//!
//! Kernel ring memory is mapped uncached on VIVT ARMv5 by the accompanying
//! kernel patch, making the shared ring coherent without cache maintenance.

use libc::{c_int, c_void};
use std::io;
use std::ptr;
use std::sync::atomic::{fence, Ordering};

const SYS_IO_URING_SETUP: libc::c_long = 425;
const SYS_IO_URING_ENTER: libc::c_long = 426;

const IORING_OFF_SQ_RING: libc::off_t = 0;
const IORING_OFF_CQ_RING: libc::off_t = 0x800_0000;
const IORING_OFF_SQES: libc::off_t = 0x1000_0000;

const IORING_ENTER_GETEVENTS: libc::c_uint = 1;
const IORING_OP_SPLICE: u8 = 30;


#[repr(C)]
#[derive(Default, Clone, Copy)]
struct SqringOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    flags: u32,
    dropped: u32,
    array: u32,
    resv1: u32,
    user_addr: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CqringOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    overflow: u32,
    cqes: u32,
    flags: u32,
    resv1: u32,
    user_addr: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct UringParams {
    sq_entries: u32,
    cq_entries: u32,
    flags: u32,
    sq_thread_cpu: u32,
    sq_thread_idle: u32,
    features: u32,
    wq_fd: u32,
    resv: [u32; 3],
    sq_off: SqringOffsets,
    cq_off: CqringOffsets,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Sqe {
    opcode: u8,
    flags: u8,
    ioprio: u16,
    fd: i32,
    off: u64,
    addr: u64,
    len: u32,
    op_flags: u32,
    user_data: u64,
    buf_index: u16,
    personality: u16,
    splice_fd_in: i32,
    addr3: u64,
    pad2: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Cqe {
    user_data: u64,
    res: i32,
    flags: u32,
}

struct Mapping {
    ptr: *mut c_void,
    len: usize,
}

impl Mapping {
    fn new(fd: c_int, len: usize, off: libc::off_t) -> io::Result<Self> {
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_POPULATE,
                fd,
                off,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr, len })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr, self.len);
        }
    }
}

pub struct Ring {
    fd: c_int,
    _sq_map: Mapping,
    _cq_map: Mapping,
    _sqes_map: Mapping,
    sq_tail: *mut u32,
    sq_mask: u32,
    sq_array: *mut u32,
    sqes: *mut Sqe,
    cq_head: *mut u32,
    cq_tail: *mut u32,
    cq_mask: u32,
    cqes: *mut Cqe,
}

impl Ring {
    pub fn new(entries: u32) -> io::Result<Self> {
        let mut p = UringParams::default();
        let ret = unsafe { libc::syscall(SYS_IO_URING_SETUP, entries, &mut p as *mut UringParams) };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = ret as c_int;

        let sq_sz = p.sq_off.array as usize + p.sq_entries as usize * 4;
        let cq_sz = p.cq_off.cqes as usize + p.cq_entries as usize * std::mem::size_of::<Cqe>();
        let sqes_sz = p.sq_entries as usize * std::mem::size_of::<Sqe>();

        let sq_map = Mapping::new(fd, sq_sz, IORING_OFF_SQ_RING)?;
        let cq_map = Mapping::new(fd, cq_sz, IORING_OFF_CQ_RING)?;
        let sqes_map = Mapping::new(fd, sqes_sz, IORING_OFF_SQES)?;

        unsafe {
            let sq = sq_map.ptr as *mut u8;
            let cq = cq_map.ptr as *mut u8;
            Ok(Self {
                fd,
                sq_tail: sq.add(p.sq_off.tail as usize) as *mut u32,
                sq_mask: *(sq.add(p.sq_off.ring_mask as usize) as *const u32),
                sq_array: sq.add(p.sq_off.array as usize) as *mut u32,
                sqes: sqes_map.ptr as *mut Sqe,
                cq_head: cq.add(p.cq_off.head as usize) as *mut u32,
                cq_tail: cq.add(p.cq_off.tail as usize) as *mut u32,
                cq_mask: *(cq.add(p.cq_off.ring_mask as usize) as *const u32),
                cqes: cq.add(p.cq_off.cqes as usize) as *mut Cqe,
                _sq_map: sq_map,
                _cq_map: cq_map,
                _sqes_map: sqes_map,
            })
        }
    }

    fn enter(&self, to_submit: u32, min_complete: u32, flags: u32) -> io::Result<u32> {
        loop {
            let ret = unsafe {
                libc::syscall(
                    SYS_IO_URING_ENTER,
                    self.fd,
                    to_submit,
                    min_complete,
                    flags,
                    0usize,
                    0usize,
                )
            };
            if ret < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            return Ok(ret as u32);
        }
    }

    fn pop_cqe(&mut self) -> Option<Cqe> {
        let head = unsafe { ptr::read_volatile(self.cq_head) };
        let tail = unsafe { ptr::read_volatile(self.cq_tail) };
        if head == tail {
            return None;
        }
        fence(Ordering::SeqCst);
        let cqe = unsafe { ptr::read_volatile(self.cqes.add((head & self.cq_mask) as usize)) };
        fence(Ordering::SeqCst);
        unsafe { ptr::write_volatile(self.cq_head, head.wrapping_add(1)) };
        Some(cqe)
    }


    fn submit_and_wait(&mut self, sqe: Sqe) -> io::Result<usize> {
        let tail = unsafe { ptr::read_volatile(self.sq_tail) };
        let idx = tail & self.sq_mask;
        unsafe {
            ptr::write_volatile(self.sqes.add(idx as usize), sqe);
            ptr::write_volatile(self.sq_array.add(idx as usize), idx);
            fence(Ordering::SeqCst);
            ptr::write_volatile(self.sq_tail, tail.wrapping_add(1));
        }

        let mut submitted = 0u32;
        while submitted == 0 {
            submitted = self.enter(1, 1, IORING_ENTER_GETEVENTS)?;
        }

        loop {
            if let Some(cqe) = self.pop_cqe() {
                if cqe.res < 0 {
                    return Err(io::Error::from_raw_os_error(-cqe.res));
                }
                return Ok(cqe.res as usize);
            }
            self.enter(0, 1, IORING_ENTER_GETEVENTS)?;
        }
    }

    /// Splice from a regular file into a pipe (zero-copy page-cache -> pipe).
    pub fn splice_file_to_pipe(
        &mut self,
        file_fd: c_int,
        pipe_w_fd: c_int,
        offset: u64,
        len: usize,
    ) -> io::Result<usize> {
        let sqe = Sqe {
            opcode: IORING_OP_SPLICE,
            fd: pipe_w_fd,
            off: u64::MAX,
            addr: offset,
            len: len as u32,
            user_data: 0x5350,
            splice_fd_in: file_fd,
            ..Sqe::default()
        };
        self.submit_and_wait(sqe)
    }

    /// Splice from a TCP socket into a pipe (zero-copy skb pages -> pipe).
    pub fn splice_socket_to_pipe(
        &mut self,
        socket_fd: c_int,
        pipe_w_fd: c_int,
        len: usize,
    ) -> io::Result<usize> {
        let sqe = Sqe {
            opcode: IORING_OP_SPLICE,
            fd: pipe_w_fd,
            off: u64::MAX,
            addr: u64::MAX,
            len: len as u32,
            user_data: 0x5352,
            splice_fd_in: socket_fd,
            ..Sqe::default()
        };
        self.submit_and_wait(sqe)
    }

    /// Splice from a pipe into a regular file at an explicit offset.
    pub fn splice_pipe_to_file(
        &mut self,
        pipe_r_fd: c_int,
        file_fd: c_int,
        offset: u64,
        len: usize,
    ) -> io::Result<usize> {
        let sqe = Sqe {
            opcode: IORING_OP_SPLICE,
            fd: file_fd,
            off: offset,
            addr: u64::MAX,
            len: len as u32,
            user_data: 0x5353,
            splice_fd_in: pipe_r_fd,
            ..Sqe::default()
        };
        self.submit_and_wait(sqe)
    }

    /// Splice from a pipe to a TCP socket (zero-copy pipe pages -> skb).
    pub fn splice_pipe_to_socket(
        &mut self,
        socket_fd: c_int,
        pipe_r_fd: c_int,
        len: usize,
        more: bool,
    ) -> io::Result<usize> {
        let sqe = Sqe {
            opcode: IORING_OP_SPLICE,
            fd: socket_fd,
            off: u64::MAX,
            addr: u64::MAX,
            len: len as u32,
            op_flags: if more { libc::SPLICE_F_MORE as u32 } else { 0 },
            user_data: 0x5351,
            splice_fd_in: pipe_r_fd,
            ..Sqe::default()
        };
        self.submit_and_wait(sqe)
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

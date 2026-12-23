// SPDX-License-Identifier: MIT
//! Runs a compiled network through the DRM accel driver (`npu/qcom_npu_accel.h`).
//!
//! The only unsafe code of the crate is in the small module `sys`.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Arc;

use crate::network::{Compiled, network_buffer_size};
use crate::{Error, Result, fail, tensor};

mod sys {
    //! ioctl and mmap, with safe wrappers.
    use std::ffi::{c_int, c_long, c_ulong, c_void};
    use std::fs::File;
    use std::io::{Error, Result};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::ptr::NonNull;

    unsafe extern "C" {
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn mmap(p: *mut c_void, n: usize, prot: c_int, flags: c_int, fd: c_int, off: c_long)
        -> *mut c_void;
        fn munmap(p: *mut c_void, n: usize) -> c_int;
    }

    /// An argument of an ioctl: a struct of integers without gaps.
    ///
    /// # Safety
    /// `NUMBER` must belong to exactly this struct, and every pointer that the
    /// kernel follows must be valid; this is checked at the places that build them.
    pub unsafe trait Call: Sized {
        const TYPE: u8;
        const NR: u8;
        /// _IOC_WRITE = 1, _IOC_READ = 2
        const DIR: u32;
    }

    pub fn call<T: Call>(fd: &impl AsRawFd, arg: &mut T) -> Result<()> {
        let size = size_of::<T>() as u32;
        let number = T::DIR << 30 | size << 16 | u32::from(T::TYPE) << 8 | u32::from(T::NR);
        loop {
            // SAFETY: the kernel reads and writes size_of::<T>() bytes of `arg`, see `Call`.
            // On musl the request is an int; the cast through u32 keeps all its bits.
            let r = unsafe { ioctl(fd.as_raw_fd(), number as c_ulong, arg as *mut T) };
            if r >= 0 {
                return Ok(());
            }
            let e = Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }

    macro_rules! calls {
        ($($(#[$m:meta])* $name:ident($ty:expr, $nr:expr, $dir:expr) { $($f:ident: $t:ty),* })*) => {
            $($(#[$m])* #[repr(C)] #[derive(Debug, Default, Clone, Copy)]
            pub struct $name { $(pub $f: $t),* }
            // SAFETY: number and layout are copied from the kernel headers.
            unsafe impl Call for $name {
                const TYPE: u8 = $ty; const NR: u8 = $nr; const DIR: u32 = $dir;
            })*
        };
    }

    calls! {
        BoCreate(b'd', 0x41, 3) { size: u64, flags: u32, handle: u32 }
        BoInfo(b'd', 0x42, 3) { handle: u32, pad: u32, size: u64, mmap_offset: u64, iova: u64 }
        Load(b'd', 0x43, 3) {
            handle: u32, flags: u32, offset: u64, first_block_size: u32, num_layers: u32,
            patches: u64, num_patches: u32, pad: u32, network: u32, fw_status: u32
        }
        Unload(b'd', 0x44, 1) { network: u32, pad: u32 }
        Submit(b'd', 0x45, 1) {
            network: u32, flags: u32, patches: u64, num_patches: u32, in_syncobj: u32,
            out_syncobj: u32, pad: u32
        }
        GemClose(b'd', 0x09, 1) { handle: u32, pad: u32 }
        SyncobjCreate(b'd', 0xbf, 3) { handle: u32, flags: u32 }
        SyncobjDestroy(b'd', 0xc0, 3) { handle: u32, pad: u32 }
        SyncobjToFd(b'd', 0xc1, 3) { handle: u32, flags: u32, fd: i32, pad: u32 }
        SyncobjWait(b'd', 0xc3, 3) {
            handles: u64, timeout_nsec: i64, count_handles: u32, flags: u32,
            first_signaled: u32, pad: u32
        }
        SyncFileInfo(b'>', 4, 3) {
            name: [u8; 32], status: i32, flags: u32, num_fences: u32, pad: u32, info: u64
        }
    }

    #[repr(C)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct LoadPatch {
        pub value: u32,
        pub chunk_id: u32,
        pub instruction_size_in_bytes: u32,
        pub variable_size_in_bits: u32,
        pub shift_value_in_bits: u32,
        pub loc_offset: u32,
    }

    #[repr(C)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SubmitPatch {
        pub handle: u32,
        pub id: u32,
        pub offset: u64,
    }

    /// The sync_file of a syncobj. The caller becomes its only owner.
    pub fn sync_file(fd: &File, handle: u32) -> Result<OwnedFd> {
        let mut a = SyncobjToFd { handle, flags: 1, fd: -1, pad: 0 };
        call(fd, &mut a)?;
        // SAFETY: the kernel has just opened this descriptor for us.
        Ok(unsafe { OwnedFd::from_raw_fd(a.fd) })
    }

    /// Memory of a buffer that the CPU and the NPU share.
    pub struct Map {
        at: NonNull<u8>,
        len: usize,
    }

    impl Map {
        pub fn new(fd: &File, offset: u64, len: usize) -> Result<Map> {
            const READ_WRITE: c_int = 3;
            const SHARED: c_int = 1;
            let null = std::ptr::null_mut();
            let offset = c_long::try_from(offset).map_err(|_| Error::other("offset"))?;
            // SAFETY: a new mapping at an address the kernel chooses.
            let p = unsafe { mmap(null, len, READ_WRITE, SHARED, fd.as_raw_fd(), offset) };
            match NonNull::new(p.cast()) {
                Some(at) if p as isize != -1 => Ok(Map { at, len }),
                _ => Err(Error::last_os_error()),
            }
        }

        pub fn write(&mut self, offset: usize, data: &[u8]) {
            assert!(offset <= self.len && data.len() <= self.len - offset);
            // SAFETY: inside the mapping, which overlaps no Rust object.
            unsafe {
                self.at.add(offset).copy_from_nonoverlapping(
                    NonNull::from(data).cast(),
                    data.len(),
                );
            }
        }

        pub fn read(&self, len: usize) -> Vec<u8> {
            assert!(len <= self.len);
            let mut v = vec![0; len];
            // SAFETY: inside the mapping, which overlaps no Rust object.
            unsafe { self.at.copy_to_nonoverlapping(NonNull::from(&mut v[..]).cast(), len) };
            v
        }
    }

    impl Drop for Map {
        fn drop(&mut self) {
            // SAFETY: made by mmap with this length, and no reference to it is left.
            unsafe { munmap(self.at.as_ptr().cast(), self.len) };
        }
    }
}

fn err(what: &str) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error(format!("{what}: {e}"))
}

/// The open accel node. The driver allows one at a time.
pub struct Device(Arc<File>);

struct Buffer {
    fd: Arc<File>,
    handle: u32,
    address: u32,
    map: sys::Map,
}

impl Buffer {
    fn new(fd: &Arc<File>, size: usize) -> Result<Buffer> {
        let mut c = sys::BoCreate { size: size as u64, ..Default::default() };
        sys::call(&**fd, &mut c).map_err(err("BO_CREATE"))?;
        let handle = c.handle;
        let made = || -> Result<(u32, sys::Map)> {
            let mut i = sys::BoInfo { handle, ..Default::default() };
            sys::call(&**fd, &mut i).map_err(err("BO_INFO"))?;
            let Ok(address) = u32::try_from(i.iova) else {
                fail!("the buffer is above 4 GiB");
            };
            if u64::from(address) + i.size > 1 << 32 {
                fail!("the buffer ends above 4 GiB");
            }
            let map = sys::Map::new(fd, i.mmap_offset, size).map_err(err("mmap"))?;
            Ok((address, map))
        };
        match made() {
            Ok((address, map)) => Ok(Buffer { fd: fd.clone(), handle, address, map }),
            Err(e) => {
                let _ = sys::call(&**fd, &mut sys::GemClose { handle, pad: 0 });
                Err(e)
            }
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let _ = sys::call(&*self.fd, &mut sys::GemClose { handle: self.handle, pad: 0 });
    }
}

/// A network that the firmware has loaded, with its buffers.
pub struct Loaded {
    fd: Arc<File>,
    network: u32,
    syncobj: u32,
    input: Buffer,
    output: Buffer,
    // The NPU uses these until the network is unloaded.
    _keep: Vec<Buffer>,
    shapes: [(u32, u32, u32); 2],
    ids: [u32; 2],
    output_size: usize,
}

impl Device {
    pub fn open(path: &Path) -> Result<Device> {
        let f = OpenOptions::new().read(true).write(true).open(path);
        Ok(Device(Arc::new(f.map_err(|e| Error(format!("{}: {e}", path.display())))?)))
    }

    pub fn load(&self, c: &Compiled) -> Result<Loaded> {
        let fd = &self.0;
        let (h, w, d) = c.input;
        let input = Buffer::new(fd, tensor::size(h, w, d))?;
        let output = Buffer::new(fd, c.output_size)?;
        let mut keep = Vec::new();
        let mut address = |size: usize, data: &[u8]| -> Result<u32> {
            if size == 0 {
                return Ok(0);
            }
            let mut b = Buffer::new(fd, size)?;
            b.map.write(0, data);
            let a = b.address;
            keep.push(b);
            Ok(a)
        };
        let constants = address(c.constants.len(), &c.constants)?;
        let intermediate = address(c.intermediate_size, &[])?;

        let mut network = Buffer::new(fd, network_buffer_size(c))?;
        let file = c.place(constants, intermediate);
        let load_size = network_buffer_size(c) / 2;
        network.map.write(0, &file);
        network.map.write(load_size, &file);

        let patch = |p: crate::network::Patch| sys::LoadPatch {
            value: p.tensor,
            chunk_id: 1,
            instruction_size_in_bytes: 4,
            variable_size_in_bits: 32,
            shift_value_in_bits: 0,
            loc_offset: p.place,
        };
        let patches = [
            patch(c.input_patch),
            patch(c.output_patch),
            sys::LoadPatch {
                value: network.address + load_size as u32,
                chunk_id: load_size as u32,
                ..Default::default()
            },
        ];
        let mut syncobj = sys::SyncobjCreate::default();
        sys::call(&**fd, &mut syncobj).map_err(err("SYNCOBJ_CREATE"))?;
        let mut l = sys::Load {
            handle: network.handle,
            first_block_size: c.first_block_size(),
            num_layers: c.layers,
            patches: patches.as_ptr() as u64,
            num_patches: patches.len() as u32,
            ..Default::default()
        };
        if let Err(e) = sys::call(&**fd, &mut l) {
            let _ = sys::call(&**fd, &mut sys::SyncobjDestroy { handle: syncobj.handle, pad: 0 });
            fail!("LOAD: {e}, firmware status {:#x}", l.fw_status);
        }
        keep.push(network);
        Ok(Loaded {
            fd: fd.clone(),
            network: l.network,
            syncobj: syncobj.handle,
            input,
            output,
            _keep: keep,
            shapes: [c.input, c.output],
            ids: [c.input_patch.tensor, c.output_patch.tensor],
            output_size: c.output_size,
        })
    }
}

impl Loaded {
    /// Run once. Input and output are NHWC bytes.
    pub fn run(&mut self, nhwc: &[u8]) -> Result<Vec<u8>> {
        let [(h, w, d), (oh, ow, o)] = self.shapes;
        if nhwc.len() != h as usize * w as usize * d as usize {
            fail!("the input has {} bytes, expected {h}x{w}x{d}", nhwc.len());
        }
        self.input.map.write(0, &tensor::from_nhwc(nhwc, h, w, d));
        self.start()?;
        Ok(tensor::to_nhwc(&self.output.map.read(self.output_size), oh, ow, o))
    }

    /// Fill the output buffer, to see that a run really writes it.
    pub fn fill_output(&mut self, value: u8) {
        let data = vec![value; self.output_size];
        self.output.map.write(0, &data);
    }

    /// Submit and wait, without touching the data. The driver ends a job that
    /// takes too long, so the wait has no limit of its own.
    pub fn start(&mut self) -> Result<()> {
        let fd = &*self.fd;
        let patches = [
            sys::SubmitPatch { handle: self.input.handle, id: self.ids[0], offset: 0 },
            sys::SubmitPatch { handle: self.output.handle, id: self.ids[1], offset: 0 },
        ];
        let mut s = sys::Submit {
            network: self.network,
            patches: patches.as_ptr() as u64,
            num_patches: patches.len() as u32,
            out_syncobj: self.syncobj,
            ..Default::default()
        };
        sys::call(fd, &mut s).map_err(err("SUBMIT"))?;
        let handles = [self.syncobj];
        let mut w = sys::SyncobjWait {
            handles: handles.as_ptr() as u64,
            timeout_nsec: i64::MAX,
            count_handles: 1,
            ..Default::default()
        };
        sys::call(fd, &mut w).map_err(err("SYNCOBJ_WAIT"))?;
        let file = sys::sync_file(fd, self.syncobj).map_err(err("SYNCOBJ_HANDLE_TO_FD"))?;
        let mut i = sys::SyncFileInfo::default();
        sys::call(&file, &mut i).map_err(err("SYNC_IOC_FILE_INFO"))?;
        match i.status {
            1 => Ok(()),
            s if s < 0 => fail!("the job failed: {}", std::io::Error::from_raw_os_error(-s)),
            s => fail!("the job has the unexpected status {s}"),
        }
    }
}

impl Drop for Loaded {
    fn drop(&mut self) {
        let _ = sys::call(&*self.fd, &mut sys::Unload { network: self.network, pad: 0 });
        let _ = sys::call(&*self.fd, &mut sys::SyncobjDestroy { handle: self.syncobj, pad: 0 });
    }
}

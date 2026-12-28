// SPDX-License-Identifier: AGPL-3.0-only
//! Runs a compiled network through the DRM accel driver (`npu/qcom_npu_accel.h`).
//!
//! The only unsafe code of the crate is in the small module `sys` and in `uapi.rs`.

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Arc;

use crate::network::{Compiled, network_buffer_size};
use crate::{Error, Result, fail, tensor};

mod sys {
    //! ioctl and mmap, with safe wrappers.
    pub use crate::uapi::*;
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
    inputs: Vec<Buffer>,
    output: Buffer,
    intermediate: Option<Buffer>,
    // The NPU uses these until the network is unloaded.
    _keep: Vec<Buffer>,
    shapes: Vec<(u32, u32, u32)>,
    forms: Vec<tensor::Form>,
    output_shape: (u32, u32, u32),
    submit_patches: Vec<sys::SubmitPatch>,
    output_size: usize,
}

// Buffer handles stay bound for the lifetime of Loaded. The submit ABI
// uses one patch per input, even when several layers read that input.
fn submit_patches(
    handles: impl ExactSizeIterator<Item = u32>,
    output: u32,
    output_id: u32,
) -> Vec<sys::SubmitPatch> {
    let mut patches = Vec::with_capacity(handles.len() + 1);
    for (id, handle) in (1..).zip(handles) {
        patches.push(sys::SubmitPatch { handle, id, offset: 0 });
    }
    patches.push(sys::SubmitPatch { handle: output, id: output_id, offset: 0 });
    patches
}

// Group and column order coincide if one dimension is 1 and no channel
// padding separates pixels. This applies to both 8- and 16-bit groups.
fn same_layout(w: u32, d: u32) -> bool {
    d == 32 || (w == 1 && d.is_multiple_of(32))
}

fn input_bytes(nhwc: &[u8], form: tensor::Form, h: u32, w: u32, d: u32) -> Cow<'_, [u8]> {
    if matches!(form, tensor::Form::Groups | tensor::Form::Groups16) && same_layout(w, d) {
        Cow::Borrowed(nhwc)
    } else {
        Cow::Owned(form.from_nhwc(nhwc, h, w, d))
    }
}

fn read_output(map: &sys::Map, h: u32, w: u32, d: u32, bytes: usize) -> Vec<u8> {
    // A compiled plan can reserve extra rows for DMA. They are not part
    // of the tensor and need not be read back from write-combined memory.
    let raw = map.read(tensor::size(h, w, d) * bytes);
    if same_layout(w, d) { raw } else { tensor::unpack(&raw, h, w, d, bytes) }
}

impl Device {
    pub fn open(path: &Path) -> Result<Device> {
        let f = OpenOptions::new().read(true).write(true).open(path);
        Ok(Device(Arc::new(f.map_err(|e| Error(format!("{}: {e}", path.display())))?)))
    }

    pub fn load(&self, c: &Compiled) -> Result<Loaded> {
        if c.short_stream {
            fail!("refusing forced depthwise plan with insufficient input rows");
        }
        let fd = &self.0;
        let sizes = c.inputs.iter().zip(&c.input_forms);
        let inputs = sizes
            .map(|(&(h, w, d), form)| Buffer::new(fd, form.size(h, w, d)))
            .collect::<Result<Vec<_>>>()?;
        let output = Buffer::new(fd, c.output_size)?;
        let submit_patches = submit_patches(
            inputs.iter().map(|b| b.handle), output.handle, c.output_patch.tensor,
        );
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
        let intermediate = match c.intermediate_size {
            0 => None,
            n => Some(Buffer::new(fd, n)?),
        };

        let mut network = Buffer::new(fd, network_buffer_size(c))?;
        let file = c.place(constants, intermediate.as_ref().map_or(0, |b| b.address));
        let load_size = network_buffer_size(c) / 2;
        network.map.write(0, &file);
        network.map.write(load_size, &file);

        let patch = |p: crate::network::Patch| sys::LoadPatch {
            value: p.tensor,
            chunk_id: p.chunk,
            instruction_size_in_bytes: 4,
            variable_size_in_bits: 32,
            shift_value_in_bits: 0,
            loc_offset: p.place,
        };
        let mut patches: Vec<sys::LoadPatch> = c.input_patches.iter().map(|p| patch(*p)).collect();
        patches.push(patch(c.output_patch));
        patches.push(sys::LoadPatch {
            value: network.address + load_size as u32,
            chunk_id: load_size as u32,
            ..Default::default()
        });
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
            inputs,
            output,
            intermediate,
            _keep: keep,
            shapes: c.inputs.clone(),
            forms: c.input_forms.clone(),
            output_shape: c.output,
            submit_patches,
            output_size: c.output_size,
        })
    }
}

impl Loaded {
    /// Run once. Inputs and output are NHWC bytes.
    pub fn run(&mut self, inputs: &[Vec<u8>]) -> Result<Vec<u8>> {
        if inputs.len() != self.shapes.len() {
            fail!("{} inputs, expected {}", inputs.len(), self.shapes.len());
        }
        for (i, (nhwc, &(h, w, d))) in inputs.iter().zip(&self.shapes).enumerate() {
            if nhwc.len() != h as usize * w as usize * d as usize * self.forms[i].bytes() {
                fail!("the input has {} bytes, expected {h}x{w}x{d}", nhwc.len());
            }
            self.inputs[i].map.write(0, &input_bytes(nhwc, self.forms[i], h, w, d));
        }
        self.start()?;
        let (h, w, d) = self.output_shape;
        Ok(read_output(&self.output.map, h, w, d, self.forms[0].bytes()))
    }

    /// The tensors between layers after a run.
    pub fn intermediate(&self, size: usize) -> Vec<u8> {
        self.intermediate.as_ref().map_or(vec![], |b| b.map.read(size))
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
        let mut s = sys::Submit {
            network: self.network,
            patches: self.submit_patches.as_ptr() as u64,
            num_patches: self.submit_patches.len() as u32,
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

#[cfg(test)]
mod tests {
    use super::*;
    use tensor::Form;

    #[test]
    fn submit_uses_stable_buffer_order() {
        let patches = submit_patches([7, 42, 5].into_iter(), 11, 23);
        let entries: Vec<_> = patches.iter().map(|p| (p.handle, p.id, p.offset)).collect();
        assert_eq!(entries, [(7, 1, 0), (42, 2, 0), (5, 3, 0), (11, 23, 0)]);
    }

    #[test]
    fn buffer_io_matches_layout_conversion() {
        let fd = OpenOptions::new().read(true).write(true).open("/dev/zero").unwrap();
        for form in [Form::Groups, Form::Groups16] {
            for (w, d, direct) in [(17, 32, true), (1, 96, true), (3, 64, false), (1, 33, false)] {
                let n = (2 * w * d) as usize * form.bytes();
                let input: Vec<_> = (0..n).map(|i| (i % 251) as u8).collect();
                let packed = input_bytes(&input, form, 2, w, d);
                assert_eq!(matches!(packed, Cow::Borrowed(_)), direct);
                assert_eq!(packed, form.from_nhwc(&input, 2, w, d));
                let mut map = sys::Map::new(&fd, 0, packed.len() + 128).unwrap();
                map.write(0, &packed);
                map.write(packed.len(), &[0xa5; 128]);
                assert_eq!(read_output(&map, 2, w, d, form.bytes()), input);
            }
        }
        let planes = Form::Planes { rows: 2, slots: 1, top: 0, left: 0, fill: 127 };
        let input = [3; 64];
        assert_eq!(input_bytes(&input, planes, 2, 1, 32), planes.from_nhwc(&input, 2, 1, 32));
    }
}

// SPDX-License-Identifier: MIT
//! The ioctls of `npu/qcom_npu_accel.h` (MIT) in Rust, and the few of the DRM core
//! and of sync_file that go with them.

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

#[cfg(test)]
mod tests {
    use super::*;

    fn number<T: Call>() -> u32 {
        T::DIR << 30 | (size_of::<T>() as u32) << 16 | u32::from(T::TYPE) << 8 | u32::from(T::NR)
    }

    /// The values that a C program gets from the headers.
    #[test]
    fn numbers() {
        assert_eq!(number::<BoCreate>(), 0xc010_6441);
        assert_eq!(number::<BoInfo>(), 0xc020_6442);
        assert_eq!(number::<Load>(), 0xc030_6443);
        assert_eq!(number::<Unload>(), 0x4008_6444);
        assert_eq!(number::<Submit>(), 0x4020_6445);
        assert_eq!(number::<GemClose>(), 0x4008_6409);
        assert_eq!(number::<SyncobjCreate>(), 0xc008_64bf);
        assert_eq!(number::<SyncobjDestroy>(), 0xc008_64c0);
        assert_eq!(number::<SyncobjToFd>(), 0xc010_64c1);
        // Newer headers have a deadline at the end; the kernel takes both sizes.
        assert_eq!(number::<SyncobjWait>(), 0xc020_64c3);
        assert_eq!(number::<SyncFileInfo>(), 0xc038_3e04);
        assert_eq!((size_of::<LoadPatch>(), size_of::<SubmitPatch>()), (24, 16));
        assert_eq!(std::mem::offset_of!(Load, patches), 24);
        assert_eq!(std::mem::offset_of!(Load, fw_status), 44);
        assert_eq!(std::mem::offset_of!(Submit, out_syncobj), 24);
    }
}

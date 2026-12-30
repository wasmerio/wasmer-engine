use std::mem::MaybeUninit;

use crate::{
    MemoryAccessError,
    macros::backend::{gen_rt_ty, match_rt},
};

// Underlying buffer for a memory.
gen_rt_ty! {
    #[derive(Debug, Copy, Clone, derive_more::From)]
    pub BackendMemoryBuffer<'a>(entities::memory::MemoryBuffer<'a>);
}

impl BackendMemoryBuffer<'_> {
    #[allow(unused)]
    #[inline]
    pub(crate) fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), MemoryAccessError> {
        match_rt!(on self => s {
            s.read(offset, buf)
        })
    }

    #[allow(unused)]
    #[inline]
    pub(crate) fn read_uninit<'b>(
        &self,
        offset: u64,
        buf: &'b mut [MaybeUninit<u8>],
    ) -> Result<&'b mut [u8], MemoryAccessError> {
        match_rt!(on self => s {
            s.read_uninit(offset, buf)
        })
    }

    #[allow(unused)]
    #[inline]
    pub(crate) fn write(&self, offset: u64, data: &[u8]) -> Result<(), MemoryAccessError> {
        match_rt!(on self => s {
            s.write(offset, data)
        })
    }

    #[inline]
    pub(crate) fn is_owned(&self) -> bool {
        match self {
            #[cfg(feature = "js")]
            Self::Js(_) => true,
            _ => false,
        }
    }
}

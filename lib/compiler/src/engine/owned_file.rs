//! The bytes of a native artifact image, owned for the life of everything
//! that reads them.

#[cfg(unix)]
use std::ffi::c_void;
use std::{fs::File, sync::Arc};

use bytes::Bytes;

/// The archived metadata is accessed in place, so the image must start at an
/// address at least as aligned as the metadata section inside it.
const IMAGE_ALIGNMENT: usize = 16;

/// A native artifact image, either in memory or mapped from a file.
///
/// An artifact shares it through an `Arc`: its compilation metadata payloads
/// ([`Self::bytes`]), its trap tables and its DWARF debug info are all read
/// from the image in place, and may outlive the artifact.
pub enum OwnedFile {
    /// An image held in memory, such as a fresh compilation.
    InMemory(Bytes),
    /// An image mapped from `file`.
    Mapped {
        /// The read-only mapping of the whole file.
        mmap: memmap2::Mmap,
        /// The open file, mapped again segment by segment for the code.
        #[cfg_attr(not(unix), allow(dead_code))]
        file: File,
    },
}

impl OwnedFile {
    /// Map `file` into memory.
    ///
    /// # Safety
    /// The file must not be modified while the image is alive.
    pub unsafe fn from_file(file: File) -> std::io::Result<Self> {
        // SAFETY: the caller guarantees the file is not modified while in use.
        let mmap = unsafe { memmap2::Mmap::map(&file)? };
        Ok(Self::Mapped { mmap, file })
    }

    /// The bytes of the image.
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::InMemory(data) => data,
            Self::Mapped { mmap, .. } => mmap,
        }
    }

    /// The bytes of the image, shared without copying: they keep the image
    /// alive.
    pub fn bytes(self: &Arc<Self>) -> Bytes {
        match &**self {
            Self::InMemory(data) => data.clone(),
            Self::Mapped { .. } => Bytes::from_owner(SharedFile(self.clone())),
        }
    }

    /// Map `size` bytes of the image, from `file_offset`, at `dest` with
    /// `protection`, replacing what is mapped there: straight from the file,
    /// or by copying them into a fresh anonymous mapping. Bytes past the end
    /// of an in-memory image read as zero.
    ///
    /// # Safety
    /// `dest` must be page-aligned, and `dest..dest + size` must lie in a
    /// mapping that the caller owns and that nothing else uses.
    #[cfg(unix)]
    pub(crate) unsafe fn mmap_into_memory_mapping(
        &self,
        dest: *mut c_void,
        size: usize,
        protection: i32,
        file_offset: usize,
    ) -> std::io::Result<()> {
        let map_fixed = |protection, flags, fd, offset| {
            // SAFETY: the caller owns the destination range.
            let result = unsafe {
                libc::mmap(
                    dest,
                    size,
                    protection,
                    libc::MAP_PRIVATE | libc::MAP_FIXED | flags,
                    fd,
                    offset,
                )
            };
            if result == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        };
        match self {
            Self::Mapped { file, .. } => {
                use std::os::fd::AsRawFd;
                let offset = libc::off_t::try_from(file_offset)
                    .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
                map_fixed(protection, 0, file.as_raw_fd(), offset)
            }
            Self::InMemory(data) => {
                let rw = libc::PROT_READ | libc::PROT_WRITE;
                map_fixed(rw, libc::MAP_ANONYMOUS, -1, 0)?;
                let source = data.get(file_offset..).unwrap_or_default();
                let available = source.len().min(size);
                // SAFETY: the fresh mapping is writable and `size` bytes long.
                unsafe {
                    std::ptr::copy_nonoverlapping(source.as_ptr(), dest.cast::<u8>(), available)
                };
                // SAFETY: the caller owns the destination range.
                if protection != rw && unsafe { libc::mprotect(dest, size, protection) } != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            }
        }
    }
}

impl From<Bytes> for OwnedFile {
    /// Shares `data` if it is aligned enough to read the metadata in place,
    /// and copies it otherwise.
    fn from(data: Bytes) -> Self {
        if (data.as_ptr() as usize).is_multiple_of(IMAGE_ALIGNMENT) {
            return Self::InMemory(data);
        }
        let mut aligned = rkyv::util::AlignedVec::<IMAGE_ALIGNMENT>::with_capacity(data.len());
        aligned.extend_from_slice(&data);
        Self::InMemory(Bytes::from_owner(aligned))
    }
}

impl From<Vec<u8>> for OwnedFile {
    fn from(data: Vec<u8>) -> Self {
        Bytes::from(data).into()
    }
}

impl AsRef<[u8]> for OwnedFile {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

/// Lets [`Bytes`] keep a shared image alive.
struct SharedFile(Arc<OwnedFile>);

impl AsRef<[u8]> for SharedFile {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn misaligned_bytes_are_copied_to_an_aligned_buffer() {
        let data = Arc::new(OwnedFile::from(vec![0u8; 64]));
        let misaligned = data.bytes().slice(1..33);
        let file = OwnedFile::from(misaligned.clone());
        assert_eq!(file.as_slice(), &misaligned[..]);
        assert!((file.as_slice().as_ptr() as usize).is_multiple_of(IMAGE_ALIGNMENT));
    }

    #[test]
    fn aligned_bytes_are_shared() {
        let file = Arc::new(OwnedFile::from(vec![1u8; 64]));
        let bytes = file.bytes();
        assert_eq!(bytes.as_ptr(), file.as_slice().as_ptr());
        let shared = OwnedFile::from(bytes.clone());
        assert_eq!(shared.as_slice().as_ptr(), bytes.as_ptr());
    }

    #[test]
    fn mapped_bytes_keep_the_file_alive() {
        use std::io::Write as _;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"image").unwrap();
        let image = Arc::new(unsafe { OwnedFile::from_file(file) }.unwrap());
        let bytes = image.bytes().slice(1..3);
        drop(image);
        assert_eq!(&bytes[..], b"ma");
    }
}

// This file contains code from external sources.
// Attributions: https://github.com/wasmerio/wasmer/blob/main/docs/ATTRIBUTIONS.md

//! Module for System V ABI unwind registry.

use core::sync::atomic::{AtomicBool, Ordering};
use gimli::{
    BaseAddresses, CieOrFde, EhFrame, EhFrameOffset, EndianSlice, NativeEndian, Reader, Section,
    UnwindSection,
};
use std::sync::Once;

/// How the `.eh_frame` section of a registry is registered with the unwinder.
enum RegisteredUnwindSection {
    /// libgcc takes the whole zero-terminated `.eh_frame` section.
    LibGcc(*const u8),
    /// libunwind takes each FDE on its own.
    LibunwindPerFde(Vec<*const u8>),
    /// libunwind takes the whole `.eh_frame` section as one registration.
    Libunwind(*const u8),
}

/// Represents a registry of function unwind information for System V ABI.
pub struct UnwindRegistry {
    published: bool,
    eh_frames_published: bool,
    registration: Option<RegisteredUnwindSection>,
    #[cfg(target_os = "macos")]
    compact_unwind_mgr: compact_unwind::CompactUnwindManager,
}

unsafe extern "C" {
    // libunwind import
    fn __register_frame(fde: *const u8);
    fn __deregister_frame(fde: *const u8);
    fn wasmer_using_libunwind() -> bool;
    fn wasmer_libunwind_has_eh_frame_op() -> bool;
    fn wasmer_libunwind_add_eh_frame_section(eh_frame: *const u8);
    fn wasmer_libunwind_remove_eh_frame_section(eh_frame: *const u8);
}

// Apple-specific unwind functions - the following is taken from LLVM's libunwind itself.
#[cfg(target_os = "macos")]
mod compact_unwind;

/// There are two primary unwinders on Unix platforms: libunwind and libgcc.
///
/// Unfortunately their interface to `__register_frame` is different. The
/// libunwind library takes a pointer to an individual FDE while libgcc takes a
/// null-terminated `.eh_frame` section. This means we need to know what
/// unwinder is being used at runtime.
///
/// This detection is done currently by looking for a libunwind-specific symbol.
/// This specific symbol was somewhat recommended by LLVM's
/// "RTDyldMemoryManager.cpp" file which says:
///
/// > We use the presence of __unw_add_dynamic_fde to detect libunwind.
///
/// I'll note that there's also a different libunwind project at
/// https://www.nongnu.org/libunwind/ but that doesn't appear to have
/// `__register_frame` so I don't think that interacts with this.
#[allow(dead_code)]
fn using_libunwind() -> bool {
    // dlsym (e.g. on musl target) cannot distinguish reliably LLVM libunwind and the libgcc
    // if the target binary is statically linked. Probe a
    // weak symbol in C so the final link determines the registration ABI.
    //
    // On macOS the libgcc interface is never used so libunwind is always used.

    cfg!(target_os = "macos") || unsafe { wasmer_using_libunwind() }
}

/// Validates the entries of an `.eh_frame` section, which must end with a
/// four-byte zero terminator, and decides how to register it with the
/// unwinder that is linked in.
///
/// We validate the section even for libgcc, which takes it as a whole.
fn classify_unwind_section(eh_frame: &[u8]) -> Result<RegisteredUnwindSection, String> {
    if !eh_frame.ends_with(&[0u8; 4]) {
        return Err(
            "The `.eh_frame` section must end with a four-byte zero terminator".to_string(),
        );
    }

    let start = eh_frame.as_ptr();
    let section = EhFrame::new(eh_frame, NativeEndian);
    let bases = BaseAddresses::default().set_eh_frame(start as u64);
    let invalid_entry = |err| format!("invalid `.eh_frame` entry: {err}");
    let libunwind = using_libunwind();
    if (!libunwind || unsafe { wasmer_libunwind_has_eh_frame_op() })
        && can_register_whole(&section, &bases, libunwind).map_err(invalid_entry)?
    {
        return Ok(if libunwind {
            RegisteredUnwindSection::Libunwind(start)
        } else {
            RegisteredUnwindSection::LibGcc(start)
        });
    }

    // Older libunwind and interleaved CIEs need individual registrations.
    // Collect the addresses only here, before publishing any of them.
    let mut entries = section.entries(&bases);
    let mut fdes = Vec::new();
    while let Some(entry) = entries.next().map_err(invalid_entry)? {
        if let CieOrFde::Fde(fde) = entry {
            fdes.push(start.wrapping_add(fde.offset()));
        }
    }
    Ok(RegisteredUnwindSection::LibunwindPerFde(fdes))
}

/// Validate the same prefixes as `EhFrame::entries` without constructing a
/// partial FDE for every function. Let gimli parse the CIEs.
fn can_register_whole(
    section: &EhFrame<EndianSlice<'_, NativeEndian>>,
    bases: &BaseAddresses,
    libunwind: bool,
) -> gimli::Result<bool> {
    let start = *section.reader();
    let mut input = start;
    let mut last_cie = None;
    let mut validated_cie = None;
    let mut has_fde = false;
    while !input.is_empty() {
        let offset = input.offset_from(start);
        let (length, _) = input.read_initial_length()?;
        if length == 0 {
            break;
        }
        let mut entry = input.split(length)?;
        // In .eh_frame even DWARF64 uses a four-byte CIE pointer, relative
        // to the pointer field itself, immediately after the length.
        let base = entry.offset_from(start);
        let distance = entry.read_u32()? as usize;
        if distance == 0 {
            // Cranelift can repeat the same CIE before every function. Only
            // reuse validation for identical bytes within this section, and
            // always reparse a potentially PC-relative personality pointer.
            let record = &start.slice()[offset..input.offset_from(start)];
            if validated_cie != Some(record) {
                let cie = section.cie_from_offset(bases, EhFrameOffset(offset))?;
                validated_cie = cie.personality().is_none().then_some(record);
            }
            last_cie = Some(offset);
        } else {
            let cie = base
                .checked_sub(distance)
                .ok_or(gimli::Error::OffsetOutOfBounds(distance as u64))?;
            // libunwind stops walking the section at the first FDE that
            // refers to a CIE other than the most recent one.
            if libunwind && last_cie != Some(cie) {
                return Ok(false);
            }
            has_fde = true;
        }
    }
    Ok(!libunwind || has_fde)
}

impl UnwindRegistry {
    /// Creates a new unwind registry with the given base address.
    pub fn new() -> Self {
        // Register atexit handler that will tell us if exit has been called.
        static INIT: Once = Once::new();
        INIT.call_once(|| unsafe {
            let result = libc::atexit(atexit_handler);
            assert_eq!(result, 0, "libc::atexit must succeed");
        });
        assert!(
            !EXIT_CALLED.load(Ordering::SeqCst),
            "Cannot register unwind information during the process exit"
        );

        Self {
            published: false,
            eh_frames_published: false,
            registration: None,
            #[cfg(target_os = "macos")]
            compact_unwind_mgr: Default::default(),
        }
    }

    /// Publishes all registered functions (coming from .eh_frame sections).
    pub fn publish_eh_frame(&mut self, eh_frame: Option<&[u8]>) -> Result<(), String> {
        if self.eh_frames_published {
            return Err("unwind registry has already been published".to_string());
        }

        if let Some(eh_frame) = eh_frame {
            let section = classify_unwind_section(eh_frame)?;
            unsafe {
                match &section {
                    RegisteredUnwindSection::LibGcc(start) => __register_frame(*start),
                    RegisteredUnwindSection::LibunwindPerFde(fdes) => {
                        for fde in fdes {
                            __register_frame(*fde);
                        }
                    }
                    RegisteredUnwindSection::Libunwind(start) => {
                        wasmer_libunwind_add_eh_frame_section(*start)
                    }
                }
            }
            self.registration = Some(section);
        }

        self.eh_frames_published = true;

        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn publish_unwind_info(
        &mut self,
        image_range: core::ops::Range<usize>,
        section: &[u8],
    ) -> Result<(), String> {
        if self.published {
            return Err("unwind registry has already been published".to_string());
        }
        self.compact_unwind_mgr
            .publish_unwind_info(image_range, section);
        self.published = true;
        Ok(())
    }
}

/// Global flag indicating whether the program exit has been initiated.
/// Set to true by an atexit handler to prevent crashes during shutdown
/// when deregistering unwind frames. Accesses use `Ordering::SeqCst`
/// to ensure correct memory ordering across threads.
pub static EXIT_CALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn atexit_handler() {
    EXIT_CALLED.store(true, Ordering::SeqCst);
}

impl Drop for UnwindRegistry {
    fn drop(&mut self) {
        if self.published || self.eh_frames_published {
            // We don't want to deregister frames in UnwindRegistry::Drop as that could be called during
            // program shutdown and can collide with release_registered_frames and lead to
            // crashes.
            if EXIT_CALLED.load(Ordering::SeqCst) {
                return;
            }

            match &self.registration {
                Some(RegisteredUnwindSection::LibGcc(start)) => unsafe {
                    __deregister_frame(*start);
                },
                Some(RegisteredUnwindSection::LibunwindPerFde(fdes)) => {
                    for fde in fdes {
                        if EXIT_CALLED.load(Ordering::SeqCst) {
                            return;
                        }
                        unsafe { __deregister_frame(*fde) };
                    }
                }
                Some(RegisteredUnwindSection::Libunwind(start)) => unsafe {
                    wasmer_libunwind_remove_eh_frame_section(*start);
                },
                None => {}
            }

            #[cfg(target_os = "macos")]
            {
                if EXIT_CALLED.load(Ordering::SeqCst) {
                    return;
                }
                self.compact_unwind_mgr.deregister();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gimli::write::{
        Address, CommonInformationEntry, EhFrame, EndianVec, FrameDescriptionEntry, FrameTable,
    };
    use gimli::{Encoding, Format, Register};
    #[cfg(target_os = "linux")]
    use std::ffi::c_void;

    const FUNCTION_SIZE: usize = 16;

    #[cfg(target_os = "linux")]
    unsafe extern "C" {
        // Both libgcc and libunwind have it. `bases` is a `struct dwarf_eh_bases`.
        fn _Unwind_Find_FDE(pc: *const c_void, bases: *mut [usize; 3]) -> *const c_void;
    }

    /// An `.eh_frame` section for functions of `FUNCTION_SIZE` bytes that
    /// start at `code`, one for each item of `cies`, which says which of two
    /// CIEs the FDE of the function uses.
    fn eh_frame(code: usize, cies: &[usize]) -> Vec<u8> {
        let encoding = Encoding {
            format: Format::Dwarf32,
            version: 1,
            address_size: size_of::<usize>() as u8,
        };
        let mut table = FrameTable::default();
        let cie_ids = [1, 2].map(|code_alignment_factor| {
            table.add_cie(CommonInformationEntry::new(
                encoding,
                code_alignment_factor,
                -8,
                Register(0),
            ))
        });
        for (function, cie) in cies.iter().enumerate() {
            let start = Address::Constant((code + function * FUNCTION_SIZE) as u64);
            table.add_fde(
                cie_ids[*cie],
                FrameDescriptionEntry::new(start, FUNCTION_SIZE as u32),
            );
        }
        let mut section = EhFrame(EndianVec::new(NativeEndian));
        table.write_eh_frame(&mut section).unwrap();
        let mut section = section.0.into_vec();
        section.extend([0u8; 4]);
        section
    }

    fn whole(bytes: &[u8], libunwind: bool) -> gimli::Result<bool> {
        let section = super::EhFrame::new(bytes, NativeEndian);
        let bases = BaseAddresses::default().set_eh_frame(bytes.as_ptr() as u64);
        can_register_whole(&section, &bases, libunwind)
    }

    #[test]
    fn whole_section_requires_grouped_fdes_only_for_libunwind() {
        let grouped = eh_frame(0, &[0, 0, 1]);
        let mixed = eh_frame(0, &[0, 1, 0]);
        assert!(whole(&grouped, true).unwrap());
        assert!(!whole(&mixed, true).unwrap());
        assert!(whole(&mixed, false).unwrap());
        assert!(!whole(&[0; 4], true).unwrap());
        assert!(whole(&[0; 4], false).unwrap());
    }

    #[test]
    fn repeated_cies_use_the_offset_of_each_copy() {
        let mut bytes = eh_frame(0, &[0]);
        bytes.truncate(bytes.len() - 4);
        let second = bytes.len();
        bytes.extend(eh_frame(FUNCTION_SIZE, &[0]));
        assert!(whole(&bytes, true).unwrap());

        // A different version in a same-sized CIE must still be parsed.
        bytes[second + 8] = 0;
        assert!(classify_unwind_section(&bytes).is_err());
    }

    #[test]
    fn invalid_unwind_records_are_rejected_before_publication() {
        let mut missing_end = eh_frame(0, &[0]);
        *missing_end.last_mut().unwrap() = 1;
        assert!(classify_unwind_section(&missing_end).is_err());

        for words in [
            [3u32, 0, 0],        // too short for the CIE pointer
            [64, 0, 0],          // truncated payload
            [0xffff_fff0, 0, 0], // reserved length
            [4, 5, 0],           // CIE pointer before the section
        ] {
            let bytes = words.map(u32::to_ne_bytes).concat();
            assert!(whole(&bytes, true).is_err());
            assert!(whole(&bytes, false).is_err());
            assert!(classify_unwind_section(&bytes).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    /// Whether the unwinder finds, in `eh_frame`, the FDE of each function.
    fn found_fdes(eh_frame: &[u8], code: usize, functions: usize) -> Vec<bool> {
        (0..functions)
            .map(|function| {
                let pc = code + function * FUNCTION_SIZE + 1;
                let fde = unsafe { _Unwind_Find_FDE(pc as *const c_void, &mut [0; 3]) };
                eh_frame.as_ptr_range().contains(&fde.cast())
            })
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unwinder_finds_the_registered_fdes_until_drop() {
        // In the second section the last FDE does not follow its own CIE, so
        // libunwind cannot take that section as a whole.
        let sections = [[0, 0, 0], [0, 1, 0]].map(|cies| {
            // Never run: the unwinder only needs addresses that nothing else covers.
            let code = vec![0u8; cies.len() * FUNCTION_SIZE];
            let eh_frame = eh_frame(code.as_ptr() as usize, &cies);
            (code, eh_frame)
        });
        let register = |section: usize| {
            let mut registry = UnwindRegistry::new();
            registry
                .publish_eh_frame(Some(&sections[section].1))
                .unwrap();
            registry
        };
        let found = |section: usize| {
            let (code, eh_frame) = &sections[section];
            found_fdes(eh_frame, code.as_ptr() as usize, 3)
        };

        // Both sections are registered and the first of them is dropped first,
        // in both orders: the second round also registers again after every
        // record was removed.
        for (first, second) in [(0, 1), (1, 0)] {
            let first_registry = register(first);
            let second_registry = register(second);
            assert_eq!(found(first), [true; 3], "section {first}, registered");
            assert_eq!(found(second), [true; 3], "section {second}, registered");

            drop(first_registry);
            assert_eq!(found(first), [false; 3], "section {first}, dropped");
            assert_eq!(
                found(second),
                [true; 3],
                "section {second}, after section {first} was dropped"
            );

            drop(second_registry);
            assert_eq!(found(second), [false; 3], "section {second}, dropped");
        }
    }
}

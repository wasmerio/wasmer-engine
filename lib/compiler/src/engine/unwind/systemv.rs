// This file contains code from external sources.
// Attributions: https://github.com/wasmerio/wasmer/blob/main/docs/ATTRIBUTIONS.md

//! Module for System V ABI unwind registry.

use core::sync::atomic::{AtomicBool, Ordering};
use gimli::{BaseAddresses, CieOrFde, EhFrame, NativeEndian, UnwindSection};
use std::sync::Once;

/// Represents a registry of function unwind information for System V ABI.
pub struct UnwindRegistry {
    published: bool,
    eh_frames_published: bool,
    registrations: Vec<*const u8>,
    /// The `.eh_frame` section that libunwind holds as one registration, in
    /// place of one of the `registrations` per FDE.
    libunwind_section: Option<*const u8>,
    #[cfg(target_os = "macos")]
    compact_unwind_mgr: compact_unwind::CompactUnwindManager,
}

unsafe extern "C" {
    // libunwind import
    fn __register_frame(fde: *const u8);
    fn __deregister_frame(fde: *const u8);
    fn wasmer_using_libunwind() -> bool;
    fn wasmer_libunwind_add_eh_frame_section(eh_frame: *const u8) -> bool;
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
            registrations: Vec::new(),
            libunwind_section: None,
            #[cfg(target_os = "macos")]
            compact_unwind_mgr: Default::default(),
        }
    }

    /// Publishes all registered functions (coming from .eh_frame sections).
    pub fn publish_eh_frame(&mut self, eh_frame: Option<&[u8]>) -> Result<(), String> {
        if self.eh_frames_published {
            return Err("unwind registry has already been published".to_string());
        }

        unsafe {
            if let Some(eh_frame) = eh_frame {
                self.register_eh_frames(eh_frame)?;
            }
        }

        self.eh_frames_published = true;

        Ok(())
    }

    unsafe fn register_eh_frames(&mut self, eh_frame: &[u8]) -> Result<(), String> {
        let start = eh_frame.as_ptr() as usize;

        // We're going to make a validation even for libgcc where we generally pass the entire
        // input slice.
        let section = EhFrame::new(eh_frame, NativeEndian);
        let bases = BaseAddresses::default().set_eh_frame(start as u64);
        let mut entries = section.entries(&bases);
        let mut records = Vec::new();
        let terminated = eh_frame.ends_with(&[0u8; 4]);

        if using_libunwind() {
            // libunwind walks a whole section up to its terminator, and stops
            // without an error at the first FDE whose CIE is not the last one
            // before it.
            let mut last_cie = None;
            let mut fdes_follow_their_cie = true;
            while let Some(entry) = entries
                .next()
                .map_err(|err| format!("invalid `.eh_frame` entry: {err}"))?
            {
                match entry {
                    CieOrFde::Cie(cie) => last_cie = Some(cie.offset()),
                    CieOrFde::Fde(fde) => {
                        fdes_follow_their_cie &= last_cie == Some(fde.cie_offset().0);
                        records.push((start + fde.offset()) as *const u8);
                    }
                }
            }

            // Deregistering goes through all the records that libunwind
            // holds: once for a section, but once per FDE for FDEs that were
            // registered one by one, which takes seconds for a large module.
            // A section without FDEs has nothing to register: on macOS, where
            // the unwind info is published another way, that is every section.
            if !records.is_empty()
                && terminated
                && fdes_follow_their_cie
                && unsafe { wasmer_libunwind_add_eh_frame_section(start as *const u8) }
            {
                self.libunwind_section = Some(start as *const u8);
                return Ok(());
            }

            for record in records {
                unsafe { __register_frame(record) };
                self.registrations.push(record);
            }
        } else {
            while entries
                .next()
                .map_err(|err| format!("invalid `.eh_frame` entry: {err}"))?
                .is_some()
            {}

            if !terminated {
                return Err(
                    "The `.eh_frame` section must end with a four-byte zero terminator".to_string(),
                );
            }

            let start = start as *const u8;
            unsafe { __register_frame(start) };
            self.registrations.push(start);
        }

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
            if let Some(section) = self.libunwind_section {
                // As below: leave the records alone during program shutdown.
                if EXIT_CALLED.load(Ordering::SeqCst) {
                    return;
                }

                unsafe { wasmer_libunwind_remove_eh_frame_section(section) };
            }

            // libgcc stores the frame entries as a linked list in decreasing sort order
            // based on the PC value of the registered entry.
            //
            // As we store the registrations in increasing order, it would be O(N^2) to
            // deregister in that order.
            //
            // To ensure that we just pop off the first element in the list upon every
            // deregistration, walk our list of registrations backwards.
            for registration in self.registrations.iter().rev() {
                // We don't want to deregister frames in UnwindRegistry::Drop as that could be called during
                // program shutdown and can collide with release_registered_frames and lead to
                // crashes.
                if EXIT_CALLED.load(Ordering::SeqCst) {
                    return;
                }

                unsafe {
                    __deregister_frame(*registration as *const _);
                }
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gimli::write::{
        Address, CommonInformationEntry, EhFrame, EndianVec, FrameDescriptionEntry, FrameTable,
    };
    use gimli::{Encoding, Format, Register};
    use std::ffi::c_void;

    const FUNCTION_SIZE: usize = 16;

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

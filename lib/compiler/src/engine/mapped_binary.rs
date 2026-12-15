use std::{
    ffi::c_void,
    fs::File,
    sync::{Arc, Mutex},
};
#[cfg(unix)]
use std::{os::fd::RawFd, ptr, slice};

#[cfg(unix)]
use itertools::Itertools;
use object::{Object, ObjectSection, ReadRef};
#[cfg(unix)]
use object::{ObjectSegment, ObjectSymbol, ObjectSymbolTable, SegmentFlags, elf, macho};
use wasmer_vm::LibCall;
#[cfg(unix)]
use wasmer_vm::libcalls::function_pointer;

use crate::GlobalFrameInfoRegistration;
#[cfg(unix)]
use crate::engine::unwind::{EXIT_CALLED, UnwindRegistry};
#[cfg(unix)]
use std::sync::atomic::Ordering;

/// Keep the thread-local permission change inside a synchronous scope.
/// On Macs without per-thread JIT protection the pthread calls are no-ops.
#[cfg(target_os = "macos")]
fn with_jit_write_access<T>(write: impl FnOnce() -> T) -> T {
    struct RestoreProtection;
    impl Drop for RestoreProtection {
        fn drop(&mut self) {
            unsafe { libc::pthread_jit_write_protect_np(1) };
        }
    }

    unsafe { libc::pthread_jit_write_protect_np(0) };
    let _restore = RestoreProtection;
    write()
}

/// These segments are read through the object reader, not through JIT memory.
#[cfg(target_os = "macos")]
fn macho_file_only_segment<'data>(segment: &impl ObjectSegment<'data>) -> bool {
    matches!(
        segment.name_bytes().ok().flatten(),
        Some(crate::MACHO_WASMER_SEGMENT_NAME | b"__LINKEDIT")
    )
}

/// The `gimli` reader type used for DWARF sections loaded from an ELF image.
///
/// Each section's bytes are copied out of the source image into their own
/// `Arc<[u8]>`, so the reader is independent of the lifetime of the
/// `object::File` (or the buffer it was parsed from) used to load it.
pub type DwarfReader = gimli::EndianArcSlice<gimli::RunTimeEndian>;

/// Lazily-loaded DWARF debug info for an ELF-backed artifact.
///
/// Building an `addr2line::Context` parses the DWARF sections eagerly, which
/// is wasted work for modules that are never symbolicated (e.g. no trap or
/// backtrace ever occurs). This defers that work until the first lookup.
#[derive(Clone)]
pub(crate) enum DebugInfoSource {
    Bytes(Arc<[u8]>),
    // CAVEAT: The debug info parsing and trap resolution can happen simultaneously and the opened
    // files will share e.g. seek position. Thus Mutex is used.
    File(Arc<Mutex<File>>),
}

pub(crate) struct DebugInfo {
    /// The ELF image, kept around (or reopened) so the DWARF sections can be
    /// loaded on first use. `None` for non-ELF artifacts.
    elf_data: Option<DebugInfoSource>,
    /// `None` until first accessed; `Some(None)` once loading was attempted
    /// and failed (or there was no ELF image to load from).
    ///
    /// `addr2line::Context` caches parsed DWARF units behind plain
    /// `OnceCell`s internally, so it is `Send` but not `Sync` — a `Mutex`
    /// serializes lookups from concurrent backtraces/traps instead of
    /// exposing a `&Context` that could be read from multiple threads at
    /// once.
    context: Mutex<Option<Option<addr2line::Context<DwarfReader>>>>,
}

impl DebugInfo {
    pub(crate) fn new(elf_data: Option<DebugInfoSource>) -> Self {
        Self {
            elf_data,
            context: Mutex::new(None),
        }
    }

    /// Runs `f` with the DWARF context, building it from the ELF image on
    /// first access. `f` receives `None` if there is no ELF image, or the
    /// image has no (or malformed) DWARF debug info.
    pub(crate) fn with_context<T>(
        &self,
        f: impl FnOnce(Option<&addr2line::Context<DwarfReader>>) -> T,
    ) -> T {
        let mut context = self.context.lock().unwrap();
        let context = context.get_or_insert_with(|| {
            let elf_data = match self.elf_data.as_ref()? {
                DebugInfoSource::Bytes(data) => data.clone(),
                DebugInfoSource::File(file) => {
                    let guard = file.lock().unwrap();
                    let mut file = guard.try_clone().ok()?;
                    use std::io::{Read as _, Seek as _};
                    file.rewind().ok()?;
                    let mut data = Vec::new();
                    file.read_to_end(&mut data).ok()?;
                    Arc::from(data)
                }
            };
            let object_file = object::File::parse(&elf_data[..]).ok()?;
            load_dwarf_context(&object_file).ok()
        });
        f(context.as_ref())
    }
}

fn load_dwarf_context(
    object_file: &object::File<'_>,
) -> Result<addr2line::Context<DwarfReader>, gimli::Error> {
    let endian = if object_file.is_little_endian() {
        gimli::RunTimeEndian::Little
    } else {
        gimli::RunTimeEndian::Big
    };

    let load_section = |id: gimli::SectionId| -> Result<DwarfReader, gimli::Error> {
        let data: Vec<u8> = object_file
            .section_by_name(id.name())
            .and_then(|section| section.uncompressed_data().ok())
            .map(|data| data.into_owned())
            .unwrap_or_default();
        Ok(gimli::EndianReader::new(Arc::from(data), endian))
    };

    let dwarf = gimli::Dwarf::load(load_section)?;
    addr2line::Context::from_dwarf(dwarf)
}

/// Maps an ELF dynamic-relocation symbol name to the `LibCall` it refers to.
///
/// Shared with `wasmer_compiler_llvm::object_file`, which resolves the same
/// symbol names when linking an experimental artifact compilation into an object
/// file in the first place.
pub static LIBCALLS_ELF: phf::Map<&'static str, LibCall> = phf::phf_map! {
    "ceilf" => LibCall::CeilF32,
    "ceil" => LibCall::CeilF64,
    "floorf" => LibCall::FloorF32,
    "floor" => LibCall::FloorF64,
    "nearbyintf" => LibCall::NearestF32,
    "nearbyint" => LibCall::NearestF64,
    "sqrtf" => LibCall::SqrtF32,
    "sqrt" => LibCall::SqrtF64,
    "truncf" => LibCall::TruncF32,
    "trunc" => LibCall::TruncF64,
    "__chkstk" => LibCall::Probestack,
    "wasmer_vm_f32_ceil" => LibCall::CeilF32,
    "wasmer_vm_f64_ceil" => LibCall::CeilF64,
    "wasmer_vm_f32_floor" => LibCall::FloorF32,
    "wasmer_vm_f64_floor" => LibCall::FloorF64,
    "wasmer_vm_f32_nearest" => LibCall::NearestF32,
    "wasmer_vm_f64_nearest" => LibCall::NearestF64,
    "wasmer_vm_f32_sqrt" => LibCall::SqrtF32,
    "wasmer_vm_f64_sqrt" => LibCall::SqrtF64,
    "wasmer_vm_f32_trunc" => LibCall::TruncF32,
    "wasmer_vm_f64_trunc" => LibCall::TruncF64,
    "wasmer_vm_memory32_size" => LibCall::Memory32Size,
    "wasmer_vm_imported_memory32_size" => LibCall::ImportedMemory32Size,
    "wasmer_vm_table_copy" => LibCall::TableCopy,
    "wasmer_vm_table_init" => LibCall::TableInit,
    "wasmer_vm_table_fill" => LibCall::TableFill,
    "wasmer_vm_table_size" => LibCall::TableSize,
    "wasmer_vm_imported_table_size" => LibCall::ImportedTableSize,
    "wasmer_vm_table_get" => LibCall::TableGet,
    "wasmer_vm_imported_table_get" => LibCall::ImportedTableGet,
    "wasmer_vm_table_set" => LibCall::TableSet,
    "wasmer_vm_imported_table_set" => LibCall::ImportedTableSet,
    "wasmer_vm_table_grow" => LibCall::TableGrow,
    "wasmer_vm_imported_table_grow" => LibCall::ImportedTableGrow,
    "wasmer_vm_func_ref" => LibCall::FuncRef,
    "wasmer_vm_elem_drop" => LibCall::ElemDrop,
    "wasmer_vm_memory32_copy" => LibCall::Memory32Copy,
    "wasmer_vm_memory32_fill" => LibCall::Memory32Fill,
    "wasmer_vm_imported_memory32_fill" => LibCall::ImportedMemory32Fill,
    "wasmer_vm_memory32_init" => LibCall::Memory32Init,
    "wasmer_vm_data_drop" => LibCall::DataDrop,
    "wasmer_vm_raise_trap" => LibCall::RaiseTrap,
    "wasmer_vm_memory32_atomic_wait32" => LibCall::Memory32AtomicWait32,
    "wasmer_vm_imported_memory32_atomic_wait32" => LibCall::ImportedMemory32AtomicWait32,
    "wasmer_vm_memory32_atomic_wait64" => LibCall::Memory32AtomicWait64,
    "wasmer_vm_imported_memory32_atomic_wait64" => LibCall::ImportedMemory32AtomicWait64,
    "wasmer_vm_memory32_atomic_notify" => LibCall::Memory32AtomicNotify,
    "wasmer_vm_imported_memory32_atomic_notify" => LibCall::ImportedMemory32AtomicNotify,
    "wasmer_vm_throw" => LibCall::Throw,
    "wasmer_vm_alloc_exception" => LibCall::AllocException,
    "wasmer_vm_read_exnref" => LibCall::ReadExnRef,
    "wasmer_vm_exception_into_exnref" => LibCall::LibunwindExceptionIntoExnRef,
    "__gxx_personality_v0" => LibCall::EHPersonality,
    "wasmer_eh_personality" => LibCall::EHPersonality,
    "wasmer_eh_personality2" => LibCall::EHPersonality2,
    "wasmer_vm_dbg_usize" => LibCall::DebugUsize,
    "wasmer_vm_dbg_str" => LibCall::DebugStr,
};

/// Maps a Mach-O dynamic-relocation symbol name to the `LibCall` it refers to.
pub static LIBCALLS_MACHO: phf::Map<&'static str, LibCall> = phf::phf_map! {
    "_ceilf" => LibCall::CeilF32,
    "_ceil" => LibCall::CeilF64,
    "_floorf" => LibCall::FloorF32,
    "_floor" => LibCall::FloorF64,
    "_nearbyintf" => LibCall::NearestF32,
    "_nearbyint" => LibCall::NearestF64,
    "_sqrtf" => LibCall::SqrtF32,
    "_sqrt" => LibCall::SqrtF64,
    "_truncf" => LibCall::TruncF32,
    "_trunc" => LibCall::TruncF64,
    "_wasmer_vm_f32_ceil" => LibCall::CeilF32,
    "_wasmer_vm_f64_ceil" => LibCall::CeilF64,
    "_wasmer_vm_f32_floor" => LibCall::FloorF32,
    "_wasmer_vm_f64_floor" => LibCall::FloorF64,
    "_wasmer_vm_f32_nearest" => LibCall::NearestF32,
    "_wasmer_vm_f64_nearest" => LibCall::NearestF64,
    "_wasmer_vm_f32_sqrt" => LibCall::SqrtF32,
    "_wasmer_vm_f64_sqrt" => LibCall::SqrtF64,
    "_wasmer_vm_f32_trunc" => LibCall::TruncF32,
    "_wasmer_vm_f64_trunc" => LibCall::TruncF64,
    "_wasmer_vm_memory32_size" => LibCall::Memory32Size,
    "_wasmer_vm_imported_memory32_size" => LibCall::ImportedMemory32Size,
    "_wasmer_vm_table_copy" => LibCall::TableCopy,
    "_wasmer_vm_table_init" => LibCall::TableInit,
    "_wasmer_vm_table_fill" => LibCall::TableFill,
    "_wasmer_vm_table_size" => LibCall::TableSize,
    "_wasmer_vm_imported_table_size" => LibCall::ImportedTableSize,
    "_wasmer_vm_table_get" => LibCall::TableGet,
    "_wasmer_vm_imported_table_get" => LibCall::ImportedTableGet,
    "_wasmer_vm_table_set" => LibCall::TableSet,
    "_wasmer_vm_imported_table_set" => LibCall::ImportedTableSet,
    "_wasmer_vm_table_grow" => LibCall::TableGrow,
    "_wasmer_vm_imported_table_grow" => LibCall::ImportedTableGrow,
    "_wasmer_vm_func_ref" => LibCall::FuncRef,
    "_wasmer_vm_elem_drop" => LibCall::ElemDrop,
    "_wasmer_vm_memory32_copy" => LibCall::Memory32Copy,
    "_wasmer_vm_memory32_fill" => LibCall::Memory32Fill,
    "_wasmer_vm_imported_memory32_fill" => LibCall::ImportedMemory32Fill,
    "_wasmer_vm_memory32_init" => LibCall::Memory32Init,
    "_wasmer_vm_data_drop" => LibCall::DataDrop,
    "_wasmer_vm_raise_trap" => LibCall::RaiseTrap,
    "_wasmer_vm_memory32_atomic_wait32" => LibCall::Memory32AtomicWait32,
    "_wasmer_vm_imported_memory32_atomic_wait32" => LibCall::ImportedMemory32AtomicWait32,
    "_wasmer_vm_memory32_atomic_wait64" => LibCall::Memory32AtomicWait64,
    "_wasmer_vm_imported_memory32_atomic_wait64" => LibCall::ImportedMemory32AtomicWait64,
    "_wasmer_vm_memory32_atomic_notify" => LibCall::Memory32AtomicNotify,
    "_wasmer_vm_imported_memory32_atomic_notify" => LibCall::ImportedMemory32AtomicNotify,

    "_wasmer_vm_throw" => LibCall::Throw,
    "_wasmer_vm_alloc_exception" => LibCall::AllocException,
    "_wasmer_vm_read_exnref" => LibCall::ReadExnRef,
    "_wasmer_vm_exception_into_exnref" => LibCall::LibunwindExceptionIntoExnRef,
    // Note for macOS, we must use standard C++ personality name in order to trigger emission of the compact
    // unwind format: https://github.com/llvm/llvm-project/blob/c75421484e8ff4efa83918d3c81300898e67df0f/llvm/lib/Target/AArch64/MCTargetDesc/AArch64AsmBackend.cpp#L593.
    "___gxx_personality_v0" => LibCall::EHPersonality,
    "_wasmer_eh_personality2" => LibCall::EHPersonality2,
    "_wasmer_vm_dbg_usize" => LibCall::DebugUsize,
    "_wasmer_vm_dbg_str" => LibCall::DebugStr,
};

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sys_icache_invalidate(start: *mut c_void, len: usize);
}

#[cfg(unix)]
#[derive(Debug)]
struct ImageSegment {
    pub(crate) mem_address: usize,
    pub(crate) mem_size: usize,
    pub(crate) file_address: usize,
    pub(crate) file_size: usize,
    pub(crate) page_size: usize,
    pub(crate) flags: SegmentFlags,
}

#[cfg(unix)]
impl ImageSegment {
    fn protection(&self) -> Result<i32, String> {
        let (read, write, exec) = match self.flags {
            SegmentFlags::Elf { p_flags, .. } => (
                p_flags.contains(elf::PF_R),
                p_flags.contains(elf::PF_W),
                p_flags.contains(elf::PF_X),
            ),
            SegmentFlags::MachO { initprot, .. } => (
                initprot.contains(macho::VM_PROT_READ),
                initprot.contains(macho::VM_PROT_WRITE),
                initprot.contains(macho::VM_PROT_EXECUTE),
            ),
            _ => return Err(format!("unsupported segment flags: {:?}", self.flags)),
        };

        let mut protection = 0;
        if read {
            protection |= libc::PROT_READ;
        }
        if write {
            protection |= libc::PROT_WRITE;
        }
        if exec {
            protection |= libc::PROT_EXEC;
        }
        Ok(protection)
    }

    fn mem_size_page_aligned(&self) -> usize {
        (self.mem_size + (self.mem_address - self.mem_address_page_aligned()))
            .next_multiple_of(self.page_size)
    }

    fn mem_address_page_aligned(&self) -> usize {
        self.mem_address & !(self.page_size - 1)
    }

    fn file_size_page_aligned(&self) -> usize {
        (self.file_size + (self.file_address - self.file_address_page_aligned()))
            .next_multiple_of(self.page_size)
    }

    fn file_address_page_aligned(&self) -> usize {
        self.file_address & !(self.page_size - 1)
    }
}

// A data structure holding a memory map of a binary in the memory.
pub(crate) struct MemoryMappedBinary {
    #[cfg(unix)]
    base: *mut c_void,
    size: usize,

    // Unwind registry associated with the binary.
    #[cfg(unix)]
    unwind_registry: Option<UnwindRegistry>,

    // Keeps the module's frame info alive in the global registry for exactly
    // as long as this mapping (and thus the code it points at) is alive.
    #[cfg(unix)]
    frame_info_registration: Option<GlobalFrameInfoRegistration>,
}

// SAFETY: memory mapped base pointer does not escape the type.
unsafe impl Send for MemoryMappedBinary {}
unsafe impl Sync for MemoryMappedBinary {}

impl MemoryMappedBinary {
    pub(crate) fn size(&self) -> usize {
        self.size
    }
}

#[cfg(unix)]
impl MemoryMappedBinary {
    /// Maps `object_file`'s load segments into a freshly allocated, private
    /// virtual address range, copying segment bytes out of the in-memory
    /// `data` buffer (rather than mapping a file directly).
    pub(crate) fn try_from_bytes<'a, R: ReadRef<'a>>(
        object_file: &object::File<'a, R>,
        data: &[u8],
    ) -> Result<Self, String> {
        Self::try_from_source(object_file, Some(data), None)
    }

    /// Load an image from an open file, using MAP_JIT on macOS if the
    /// file-backed mapping cannot be made executable.
    pub(crate) fn try_from_file<'a, R: ReadRef<'a>>(
        object_file: &object::File<'a, R>,
        file: RawFd,
    ) -> Result<Self, String> {
        Self::try_from_source(object_file, None, Some(file))
    }

    fn try_from_source<'a, R: ReadRef<'a>>(
        object_file: &object::File<'a, R>,
        data: Option<&[u8]>,
        file: Option<RawFd>,
    ) -> Result<Self, String> {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size == -1 {
            return Err("Cannot get page size".to_string());
        }
        let page_size = page_size as usize;

        match object_file {
            object::File::Elf64(_) => Self::map_elf(object_file, data, file, page_size),
            #[cfg(target_os = "macos")]
            object::File::MachO64(image) => Self::map_macho(image, file, page_size),
            _ => Err(format!(
                "unsupported image format {:?}",
                object_file.format()
            )),
        }
    }

    /// Maps the ELF load segments one by one with their own protection, either
    /// directly from `file` or by copying them out of `data`.
    fn map_elf<'a, R: ReadRef<'a>>(
        object_file: &object::File<'a, R>,
        data: Option<&[u8]>,
        file: Option<RawFd>,
        page_size: usize,
    ) -> Result<Self, String> {
        let segments = object_file
            .segments()
            .map(|segment| {
                let mem_address = segment.address() as usize;
                let mem_size = segment.size() as usize;
                let (file_address, file_size) = segment.file_range();
                let file_address = file_address as usize;
                let file_size = file_size as usize;
                ImageSegment {
                    mem_address,
                    mem_size,
                    file_address,
                    file_size,
                    page_size,
                    flags: segment.flags(),
                }
            })
            .collect_vec();
        let last_segment = segments
            .last()
            .ok_or("at least one segment is mandatory".to_string())?;
        let total_memory_size =
            last_segment.mem_address_page_aligned() + last_segment.mem_size_page_aligned();

        // Create a contiguous virtual address memory map that will be populated
        // per-partes with the individual protection flags.
        let map = Self::new_mmap(total_memory_size, libc::PROT_NONE, 0)
            .map_err(|error| format!("Cannot create a memory map for built Artifact: {error}"))?;

        // Mmap individual load segments
        for load_segment in &segments {
            if load_segment.file_address % page_size != load_segment.mem_address % page_size {
                return Err(format!(
                    "Load segment file offset 0x{:x} and virtual address 0x{:x} have incompatible page alignment",
                    load_segment.file_address, load_segment.mem_address
                ));
            }

            let protection = load_segment.protection()?;

            let offset = load_segment.mem_address_page_aligned();
            let size = load_segment.file_size_page_aligned();
            let file_offset = load_segment.file_address_page_aligned();
            let result = if size == 0 {
                Ok(())
            } else if let Some(file) = file {
                map.map_file(offset, size, protection, file, file_offset)
            } else {
                map.map_copy(
                    offset,
                    size,
                    protection,
                    data.expect("byte-backed mapping requires image data"),
                    file_offset,
                )
            };
            result.map_err(|error| {
                format!(
                    "Cannot map load segment at virtual address 0x{:x}: {error}",
                    load_segment.mem_address_page_aligned()
                )
            })?;

            if load_segment.mem_size_page_aligned() > load_segment.file_size_page_aligned() {
                map.map_zero(
                    load_segment.mem_address_page_aligned() + load_segment.file_size_page_aligned(),
                    load_segment.mem_size_page_aligned() - load_segment.file_size_page_aligned(),
                    protection,
                )
                .map_err(|error| format!("Cannot map zero-fill segment tail: {error}"))?;
            }
            if load_segment.mem_size_page_aligned() < load_segment.file_size_page_aligned() {
                return Err("invalid memory segment with larger file representation".to_string());
            }
        }

        map.apply_elf_dynamic_relocations(object_file)?;
        Ok(map)
    }

    /// Applies ELF dynamic relocations: relative relocations against the
    /// mapping base and symbol relocations against the libcalls.
    fn apply_elf_dynamic_relocations<'a, R: ReadRef<'a>>(
        &self,
        object_file: &object::File<'a, R>,
    ) -> Result<(), String> {
        let Some(dynamic_relocations) = object_file.dynamic_relocations() else {
            return Ok(());
        };
        let dynamic_symbols = object_file.dynamic_symbol_table().unwrap();
        let architecture = object_file.architecture();

        for (offset, relocation) in dynamic_relocations {
            let rel_flags = relocation.flags();
            if matches!(
                (architecture, rel_flags),
                (
                    object::Architecture::X86_64,
                    object::RelocationFlags::Elf {
                        r_type: elf::R_X86_64_RELATIVE,
                    },
                ) | (
                    object::Architecture::Aarch64,
                    object::RelocationFlags::Elf {
                        r_type: elf::R_AARCH64_RELATIVE,
                    },
                ) | (
                    object::Architecture::Riscv64,
                    object::RelocationFlags::Elf {
                        r_type: elf::R_RISCV_RELATIVE,
                    },
                ) | (
                    object::Architecture::LoongArch64,
                    object::RelocationFlags::Elf {
                        r_type: elf::R_LARCH_RELATIVE,
                    },
                )
            ) {
                self.write_relocation(
                    offset,
                    (self.base as usize).wrapping_add(relocation.addend() as usize),
                )?;
                continue;
            }

            let object::RelocationTarget::Symbol(symbol_index) = relocation.target() else {
                return Err("unsupported dynamic relocation target".to_string());
            };
            let symbol = dynamic_symbols.symbol_by_index(symbol_index).unwrap();
            let symbol_name = symbol.name().unwrap();
            let Some(&libcall) = LIBCALLS_ELF.get(symbol_name) else {
                return Err(format!(
                    "unsupported dynamic relocation symbol {symbol_name}"
                ));
            };

            let apply_absolute_relocation = || {
                self.write_relocation(
                    offset,
                    function_pointer(libcall).wrapping_add(relocation.addend() as usize),
                )
            };
            match (architecture, relocation.kind(), rel_flags) {
                (_, object::RelocationKind::Absolute, _) => apply_absolute_relocation()?,
                (
                    object::Architecture::X86_64,
                    object::RelocationKind::Unknown,
                    object::RelocationFlags::Elf {
                        r_type: elf::R_X86_64_GLOB_DAT | elf::R_X86_64_JUMP_SLOT,
                    },
                ) => apply_absolute_relocation()?,
                (
                    object::Architecture::Aarch64,
                    object::RelocationKind::Unknown,
                    object::RelocationFlags::Elf {
                        r_type: elf::R_AARCH64_GLOB_DAT | elf::R_AARCH64_JUMP_SLOT,
                    },
                ) => apply_absolute_relocation()?,
                (
                    object::Architecture::Riscv64,
                    object::RelocationKind::Unknown,
                    object::RelocationFlags::Elf {
                        r_type: elf::R_RISCV_64 | elf::R_RISCV_JUMP_SLOT,
                    },
                ) => apply_absolute_relocation()?,
                (
                    object::Architecture::LoongArch64,
                    object::RelocationKind::Unknown,
                    object::RelocationFlags::Elf {
                        r_type: elf::R_LARCH_64 | elf::R_LARCH_JUMP_SLOT,
                    },
                ) => apply_absolute_relocation()?,
                kind => return Err(format!("unsupported dynamic relocation kind {kind:?}")),
            }
        }
        Ok(())
    }

    /// Prefer demand-paged Mach-O code. Byte-backed images and files denied
    /// executable protection use a single anonymous `MAP_JIT` mapping.
    #[cfg(target_os = "macos")]
    fn map_macho<'a, R: ReadRef<'a>>(
        image: &object::read::macho::MachOFile64<'a, object::Endianness, R>,
        file: Option<RawFd>,
        page_size: usize,
    ) -> Result<Self, String> {
        // Validate the source and destination ranges once for both paths.
        let mut segments = Vec::new();
        let mut size = 0;
        let mut code_end = 0;
        for segment in image.segments().filter(|s| !macho_file_only_segment(s)) {
            let start = segment.address() as usize;
            let (offset, file_len) = segment.file_range();
            if !start.is_multiple_of(page_size) || !offset.is_multiple_of(page_size as u64) {
                return Err(format!(
                    "Unaligned Mach-O segment at address {start:#x}, file offset {offset:#x}"
                ));
            }
            if file_len > segment.size() {
                return Err("Mach-O segment file data exceeds memory size".into());
            }
            let end = start
                .checked_add(segment.size() as usize)
                .ok_or("Mach-O segment address overflows")?;
            size = size.max(end);
            if segment.permissions().executable() {
                code_end = code_end.max(end);
            }
            let data = segment.data().map_err(|e| e.to_string())?;
            if data.len() as u64 != file_len {
                return Err("Invalid Mach-O segment data length".into());
            }
            segments.push((
                ImageSegment {
                    mem_address: start,
                    mem_size: segment.size() as usize,
                    file_address: offset as usize,
                    file_size: data.len(),
                    page_size,
                    flags: segment.flags(),
                },
                data,
            ));
        }
        let size = size
            .checked_next_multiple_of(page_size)
            .filter(|&size| size != 0 && size <= isize::MAX as usize)
            .ok_or("Invalid Mach-O image size")?;

        let mapped = match file {
            Some(fd) => Self::map_macho_file(image, fd, &segments, size)?,
            None => None,
        };
        let (mut map, text_base) = match mapped {
            Some(mapped) => mapped,
            None => Self::map_macho_jit(image, &segments, size, code_end)?,
        };
        if let Some(section) = image.section_by_name("__unwind_info") {
            map.publish_unwind_info_section(text_base, section.address(), section.size())?;
        }
        Ok(map)
    }

    /// Return None only when macOS denies executable protection. Drop the
    /// private mapping before retrying fixups at the new JIT base address.
    #[cfg(target_os = "macos")]
    fn map_macho_file<'a, R: ReadRef<'a>>(
        image: &object::read::macho::MachOFile64<'a, object::Endianness, R>,
        file: RawFd,
        segments: &[(ImageSegment, &[u8])],
        size: usize,
    ) -> Result<Option<(Self, u64)>, String> {
        // Keep all segments writable and non-executable until fixups are done.
        // The anonymous reservation supplies zero-filled pages for BSS.
        let rw = libc::PROT_READ | libc::PROT_WRITE;
        let map = Self::new_mmap(size, rw, 0).map_err(|e| e.to_string())?;
        for (segment, _) in segments {
            if segment.file_size == 0 {
                continue;
            }
            map.map_file(
                segment.mem_address,
                segment.file_size,
                rw,
                file,
                segment.file_address,
            )?;
            // mmap rounds up to a page. Clear any BSS sharing the last file page.
            let end = segment.file_size_page_aligned().min(segment.mem_size);
            if end > segment.file_size {
                // SAFETY: this tail lies in the validated, private writable segment.
                unsafe {
                    ptr::write_bytes(
                        map.base
                            .cast::<u8>()
                            .add(segment.mem_address + segment.file_size),
                        0,
                        end - segment.file_size,
                    );
                }
            }
        }
        let text_base = map.apply_chained_fixups(image)?;
        for (segment, _) in segments {
            if segment.mem_size == 0 {
                continue;
            }
            let protection = segment.protection()?;
            // SAFETY: the segment starts on a page boundary inside this mapping.
            let start = unsafe { map.base.add(segment.mem_address) };
            if unsafe { libc::mprotect(start, segment.mem_size, protection) } != 0 {
                let error = std::io::Error::last_os_error();
                if protection & libc::PROT_EXEC != 0
                    && matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM))
                {
                    return Ok(None);
                }
                return Err(format!("Mach-O mprotect failed: {error}"));
            }
        }
        Ok(Some((map, text_base)))
    }

    #[cfg(target_os = "macos")]
    fn map_macho_jit<'a, R: ReadRef<'a>>(
        image: &object::read::macho::MachOFile64<'a, object::Endianness, R>,
        segments: &[(ImageSegment, &[u8])],
        size: usize,
        code_end: usize,
    ) -> Result<(Self, u64), String> {
        // Apple's "Porting just-in-time compilers to Apple silicon" guide
        // (https://developer.apple.com/documentation/apple-silicon/porting-just-in-time-compilers-to-apple-silicon)
        // says a process can create only a single `MAP_JIT` region. In
        // practice that is not the case: each loaded module gets its own
        // `MAP_JIT` mapping, and several of them coexist in one process.
        let map = Self::new_mmap(
            size,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            libc::MAP_JIT,
        )
        .map_err(|error| format!("MAP_JIT mmap failed ({error})"))?;
        let text_base = with_jit_write_access(|| {
            // SAFETY: the fresh mapping is exclusively owned, writable and
            // zero-filled, including any tails beyond the file data.
            let dest = unsafe { slice::from_raw_parts_mut(map.base.cast::<u8>(), size) };
            for (segment, data) in segments {
                let start = segment.mem_address;
                dest[start..start + data.len()].copy_from_slice(data);
            }
            map.apply_chained_fixups(image)
        })?;

        // The mapping stays RWX: mprotect cannot be combined with MAP_JIT
        // (unsupported), so segments keep the mapping's protection and W^X is
        // enforced per thread by `pthread_jit_write_protect_np` instead.

        // Publish the code after restoring execution, skipping trailing data.
        unsafe { sys_icache_invalidate(map.base, code_end) };
        Ok((map, text_base))
    }

    /// Apply relocations at the final mapping address and return the preferred
    /// load address of `__TEXT`, also used by compact unwind info.
    #[cfg(target_os = "macos")]
    fn apply_chained_fixups<'a, Mach, R>(
        &self,
        image: &object::read::macho::MachOFile<'a, Mach, R>,
    ) -> Result<u64, String>
    where
        Mach: object::read::macho::MachHeader,
        R: ReadRef<'a>,
    {
        use object::read::macho::Fixup;

        let endian = image.endian();
        let segments = image.segments().collect_vec();
        let preferred_load_address = segments
            .iter()
            .find(|segment| segment.name().ok().flatten() == Some("__TEXT"))
            .ok_or("Mach-O image has no __TEXT segment")?
            .address();
        let mut commands = image.macho_load_commands().map_err(|e| e.to_string())?;
        while let Some(command) = commands.next().map_err(|e| e.to_string())? {
            let Some(command) = command.dyld_chained_fixups().map_err(|e| e.to_string())? else {
                continue;
            };
            let fixups = command
                .chained_fixups(endian, image.data())
                .map_err(|e| e.to_string())?;
            let imports = fixups
                .imports(endian)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            for segment in fixups.segments(endian).map_err(|e| e.to_string())? {
                let segment = segment.map_err(|e| e.to_string())?;
                let source = segments
                    .get(segment.index() as usize)
                    .ok_or("Invalid Mach-O chained fixup segment index")?;
                let data = source.data().map_err(|e| e.to_string())?;
                if macho_file_only_segment(source) {
                    // File-only segments are read as raw bytes (e.g. `__WASMER`
                    // holds plain section-relative offsets), so a fixup there
                    // would be silently misread.
                    if let Some((offset, fixup)) = segment
                        .fixups(endian, preferred_load_address, data)
                        .next()
                        .map_err(|e| e.to_string())?
                    {
                        let name = source.name().ok().flatten().unwrap_or("<unknown>");
                        return Err(format!(
                            "unexpected Mach-O chained fixup in file-only segment {name} at offset {offset:#x}: {fixup:?}"
                        ));
                    }
                    continue;
                }
                for fixup in segment.fixups(endian, preferred_load_address, data) {
                    let (offset, fixup) = fixup.map_err(|e| e.to_string())?;
                    let value = match fixup {
                        Fixup::Rebase(rebase) if rebase.auth.is_none() => (self.base as usize)
                            .wrapping_add(preferred_load_address as usize)
                            .wrapping_add(rebase.target_offset as usize),
                        Fixup::Bind(bind) if bind.auth.is_none() => {
                            // The artifact imports from a single dylib: Wasmer.
                            let import = imports
                                .get(bind.ordinal as usize)
                                .ok_or("Invalid Mach-O chained bind ordinal")?;
                            let symbol = &String::from_utf8_lossy(import.name);
                            let libcall = LIBCALLS_MACHO.get(symbol).ok_or_else(|| {
                                format!("unsupported Mach-O chained bind symbol {symbol}")
                            })?;
                            function_pointer(*libcall)
                                .wrapping_add(import.addend as usize)
                                .wrapping_add(bind.addend as usize)
                        }
                        _ => return Err(format!("unsupported Mach-O chained fixup {fixup:?}")),
                    };
                    let offset = source
                        .address()
                        .checked_add(offset)
                        .ok_or("Mach-O chained fixup address overflow")?;
                    self.write_relocation(offset, value)?;
                }
            }
        }
        Ok(preferred_load_address)
    }

    fn write_relocation(&self, offset: u64, value: usize) -> Result<(), String> {
        let err = || "Dynamic relocation exceeds allocated range".to_string();
        let offset = usize::try_from(offset).map_err(|_| err())?;
        let end = offset.checked_add(size_of::<usize>()).ok_or_else(err)?;
        if end > self.size {
            return Err(err());
        }

        // TODO: Replace this raw pointer write with a safer write operation.
        unsafe {
            ptr::write_unaligned(self.base.cast::<u8>().add(offset).cast::<usize>(), value);
        }
        Ok(())
    }

    fn new_mmap(size: usize, protection: i32, flags: i32) -> std::io::Result<Self> {
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size,
                protection,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | flags,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }

        Ok(Self {
            base,
            size,
            unwind_registry: Some(UnwindRegistry::new()),
            frame_info_registration: None,
        })
    }

    pub(crate) fn base(&self) -> *mut c_void {
        self.base
    }

    pub(crate) fn register_frame_info(&mut self, frame_info: GlobalFrameInfoRegistration) {
        self.frame_info_registration = Some(frame_info);
    }

    /// Returns the mapped memory as a byte slice tied to the lifetime of this map.
    ///
    /// # Safety
    ///
    /// The entire mapped range must be readable for the returned slice's lifetime.
    #[allow(dead_code)]
    unsafe fn as_slice(&self) -> &[u8] {
        if self.base.is_null() || self.size == 0 {
            return &[];
        }

        unsafe { slice::from_raw_parts(self.base.cast::<u8>(), self.size) }
    }

    pub(crate) fn publish_eh_frame_section(
        &mut self,
        address: u64,
        size: u64,
    ) -> Result<(), String> {
        if address.saturating_add(size) > self.size as u64 {
            return Err("EH frame section exceeds allocated range".to_string());
        }

        let eh_frame = unsafe {
            slice::from_raw_parts(self.base.cast::<u8>().add(address as usize), size as usize)
        };
        self.unwind_registry
            .as_mut()
            .expect("unwind registry should remain alive until MemoryMap::drop")
            .publish_eh_frame(Some(eh_frame))
    }

    #[cfg(target_os = "macos")]
    fn publish_unwind_info_section(
        &mut self,
        image_base: u64,
        address: u64,
        size: u64,
    ) -> Result<(), String> {
        if address
            .checked_add(size)
            .is_none_or(|end| end > self.size as u64)
            || image_base >= self.size as u64
        {
            return Err("Compact unwind section exceeds allocated range".to_string());
        }
        let section = unsafe {
            slice::from_raw_parts(self.base.cast::<u8>().add(address as usize), size as usize)
        };
        let base = self.base as usize;
        self.unwind_registry
            .as_mut()
            .expect("unwind registry should remain alive until MemoryMap::drop")
            .publish_unwind_info(base + image_base as usize..base + self.size, section)
    }

    /// Maps an anonymous zero-filled region at `offset` with the given
    /// protection (used for a segment's BSS tail).
    fn map_zero(&self, offset: usize, size: usize, protection: i32) -> Result<(), String> {
        if offset + size > self.size {
            return Err("Segment will overwrite allocated range".to_string());
        }
        let result = unsafe {
            libc::mmap(
                self.base.add(offset),
                size,
                protection,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if result == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    /// Maps a region at `offset` directly from a file.
    fn map_file(
        &self,
        offset: usize,
        size: usize,
        protection: i32,
        file: RawFd,
        file_offset: usize,
    ) -> Result<(), String> {
        if offset + size > self.size {
            return Err("Segment will overwrite allocated range".to_string());
        }
        let result = unsafe {
            libc::mmap(
                self.base.add(offset),
                size,
                protection,
                libc::MAP_PRIVATE | libc::MAP_FIXED,
                file,
                file_offset as libc::off_t,
            )
        };
        if result == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    /// Maps an anonymous region at `offset` and copies `size` bytes from
    /// `data[file_offset..]` into it, then applies the final protection.
    fn map_copy(
        &self,
        offset: usize,
        size: usize,
        protection: i32,
        data: &[u8],
        file_offset: usize,
    ) -> Result<(), String> {
        if offset + size > self.size {
            return Err("Segment will overwrite allocated range".to_string());
        }
        let dest = unsafe { self.base.add(offset) };
        let result = unsafe {
            libc::mmap(
                dest,
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if result == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().to_string());
        }

        let available = data.len().saturating_sub(file_offset).min(size);
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr().add(file_offset), dest as *mut u8, available);
        }

        if protection != (libc::PROT_READ | libc::PROT_WRITE)
            && unsafe { libc::mprotect(dest, size, protection) } != 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}

#[cfg(not(unix))]
impl MemoryMappedBinary {
    pub(crate) fn try_from_bytes<'a, R: ReadRef<'a>>(
        _object_file: &object::File<'a, R>,
        _data: &[u8],
    ) -> Result<Self, String> {
        Err("ELF memory mapping is only supported on Unix".to_string())
    }

    pub(crate) fn base(&self) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(crate) fn publish_eh_frame_section(
        &mut self,
        _address: u64,
        _size: u64,
    ) -> Result<(), String> {
        Err("ELF memory mapping is only supported on Unix".to_string())
    }

    pub(crate) fn register_frame_info(&mut self, _frame_info: GlobalFrameInfoRegistration) {}
}

#[cfg(unix)]
impl Drop for MemoryMappedBinary {
    fn drop(&mut self) {
        // Remove frame metadata before unmapping: another thread can reuse the
        // address immediately and register its own code in the global registry.
        drop(self.frame_info_registration.take());

        // The registered `.eh_frame` records point into this mmap, so deregister
        // them while the mapping is still live.
        drop(self.unwind_registry.take());

        // At process exit the unwind records are left registered (see
        // `EXIT_CALLED`), so the code they point into must stay mapped.
        if EXIT_CALLED.load(Ordering::SeqCst) {
            return;
        }

        if !self.base.is_null() && self.size != 0 {
            unsafe {
                libc::munmap(self.base, self.size);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::engine::trap::{FunctionExtent, register_frame_info};
    use std::sync::Barrier;
    use wasmer_types::{ModuleInfo, entity::PrimaryMap};
    use wasmer_vm::FunctionBodyPtr;

    #[test]
    fn concurrent_mapping_drop_deregisters_before_address_reuse() {
        // Model the ELF artifact lifetime without compiling a module. Linux can
        // immediately reuse a released mapping on another test thread.
        let barrier = Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..2_000 {
                        let size = 4096;
                        let base = unsafe {
                            libc::mmap(
                                ptr::null_mut(),
                                size,
                                libc::PROT_READ | libc::PROT_WRITE,
                                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                                -1,
                                0,
                            )
                        };
                        assert_ne!(base, libc::MAP_FAILED);
                        let mut mapping = MemoryMappedBinary {
                            base,
                            size,
                            unwind_registry: None,
                            frame_info_registration: None,
                        };
                        let mut functions = PrimaryMap::new();
                        functions.push(FunctionExtent {
                            ptr: FunctionBodyPtr(base.cast()),
                            length: size,
                        });
                        mapping.register_frame_info(
                            register_frame_info(
                                Arc::new(ModuleInfo::new()),
                                &functions.into_boxed_slice(),
                                base as usize,
                                None,
                            )
                            .unwrap(),
                        );
                        drop(mapping);
                    }
                });
            }
        });
    }
}

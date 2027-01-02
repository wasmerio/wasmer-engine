//! Backtrace and trap information for compiled native modules.

use crate::engine::artifact::TrapReader;
use crate::engine::mapped_binary::{DebugInfo, DebugInfoSource};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};
use wasmer_types::{
    FrameInfo, LocalFunctionIndex, ModuleInfo, SourceLoc, TrapInformation,
    entity::{BoxedSlice, EntityRef},
};
use wasmer_vm::FunctionBodyPtr;

/// Global cache used to symbolicate frames for active modules.
pub static FRAME_INFO: LazyLock<RwLock<GlobalFrameInfo>> = LazyLock::new(RwLock::default);

#[derive(Default)]
pub struct GlobalFrameInfo {
    // Each key is the highest address in a disjoint module range.
    ranges: BTreeMap<usize, ModuleInfoFrameInfo>,
}

/// Unregisters a module's frame information when dropped.
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
pub struct GlobalFrameInfoRegistration {
    key: usize,
}

struct ModuleInfoFrameInfo {
    start: usize,
    functions: Box<[FunctionInfo]>,
    module: Arc<ModuleInfo>,
    /// Base address used to translate a PC into an ELF image offset.
    image_base: usize,
    debug_info: DebugInfo,
    trap_reader: Option<TrapReader>,
}

impl ModuleInfoFrameInfo {
    fn function_info(&self, pc: usize) -> Option<&FunctionInfo> {
        // The first function ending at or after pc may start after a gap.
        let i = self.functions.partition_point(|func| func.end < pc);
        self.functions.get(i).filter(|func| func.start <= pc)
    }
}

#[derive(Debug)]
struct FunctionInfo {
    start: usize,
    // Inclusive, like the keys of GlobalFrameInfo::ranges.
    end: usize,
    local_index: LocalFunctionIndex,
}

impl GlobalFrameInfo {
    /// Fetches frame information about a program counter in a backtrace.
    pub fn lookup_frame_info(&self, pc: usize) -> Option<FrameInfo> {
        let module = self.module_info(pc)?;
        let func = module.function_info(pc)?;
        let func_index = module.module.func_index(func.local_index);
        let wasm_name = module.module.function_name(func_index);

        // Resolve DWARF line info using offsets into the original ELF image.
        let get_line = |context: &addr2line::Context<crate::engine::mapped_binary::DwarfReader>,
                        pc: u64| {
            if let Ok(Some(location)) = context.find_location(pc)
                && let Some(line) = location.line
                && let Some(line) = line.checked_sub(1)
            {
                SourceLoc::new(line)
            } else {
                SourceLoc::default()
            }
        };

        let (func_start, instr, resolved_name) = module.debug_info.with_context(|context| {
            let Some(context) = context else {
                return (SourceLoc::default(), SourceLoc::default(), None);
            };

            let probe = (pc - module.image_base) as u64;
            let instr = get_line(context, probe);
            let func_start = get_line(context, (func.start - module.image_base) as u64);

            let resolved_name = if let Ok(mut frames) = context.find_frames(probe).skip_all_loads()
                && let Ok(Some(frame)) = frames.next()
                && let Some(function) = frame.function
                && let Ok(name) = function.raw_name()
                && wasm_name.map_or_else(
                    || name != format!("function_{}", func_index.as_u32()),
                    |wasm_name| name != wasm_name,
                ) {
                Some(name.into_owned())
            } else {
                None
            };

            (func_start, instr, resolved_name)
        });
        let function_name = resolved_name.or_else(|| wasm_name.map(str::to_owned));
        Some(FrameInfo::new(
            module.module.name(),
            func_index.index() as u32,
            function_name,
            func_start,
            instr,
        ))
    }

    /// Fetches trap information about a program counter in a backtrace.
    pub fn lookup_trap_info(&self, pc: usize) -> Option<TrapInformation> {
        let module = self.module_info(pc)?;
        let func = module.function_info(pc)?;
        let rel_pos = u32::try_from(pc - func.start).ok()?;
        module
            .trap_reader
            .as_ref()?
            .lookup(func.local_index, rel_pos)
    }

    fn module_info(&self, pc: usize) -> Option<&ModuleInfoFrameInfo> {
        let (end, module_info) = self.ranges.range(pc..).next()?;
        if module_info.start <= pc && pc <= *end {
            Some(module_info)
        } else {
            None
        }
    }
}

impl Drop for GlobalFrameInfoRegistration {
    fn drop(&mut self) {
        // Drop the removed entry (its lazily built debug info and image copy)
        // after releasing the lock, so traps on other threads do not wait for it.
        let removed = FRAME_INFO
            .write()
            .ok()
            .and_then(|mut info| info.ranges.remove(&self.key));
        drop(removed);
    }
}

/// A continuous region of executable memory starting at a function entry point.
#[derive(Debug)]
#[repr(C)]
pub struct FunctionExtent {
    /// Entry point of the function.
    pub ptr: FunctionBodyPtr,
    /// Length in bytes.
    pub length: usize,
}

/// Registers a compiled module's frame information until the result is dropped.
/// Returns `None` for modules without functions.
pub fn register(
    module: Arc<ModuleInfo>,
    finished_functions: &BoxedSlice<LocalFunctionIndex, FunctionExtent>,
    image_base: usize,
    elf_data: Option<Arc<[u8]>>,
) -> Option<GlobalFrameInfoRegistration> {
    register_with_source(
        module,
        finished_functions,
        image_base,
        elf_data.map(|data| {
            DebugInfoSource::new(crate::OwnedFile::InMemory(bytes::Bytes::from_owner(data)))
        }),
    )
}

pub(crate) fn register_with_source(
    module: Arc<ModuleInfo>,
    finished_functions: &BoxedSlice<LocalFunctionIndex, FunctionExtent>,
    image_base: usize,
    elf_data: Option<DebugInfoSource>,
) -> Option<GlobalFrameInfoRegistration> {
    let trap_reader = elf_data.clone().map(TrapReader::new);
    let mut functions = Vec::with_capacity(finished_functions.len());
    let mut min = usize::MAX;
    for (local_index, extent) in finished_functions {
        let Some(last) = extent.length.checked_sub(1) else {
            continue;
        };
        let start = extent.ptr.0 as usize;
        let end = start.checked_add(last).expect("function address overflow");
        min = min.min(start);
        functions.push(FunctionInfo {
            start,
            end,
            local_index,
        });
    }

    // Native artifacts already supply functions in address order. The public
    // registration API also accepts extents in arbitrary local-index order.
    if !functions.is_sorted_by_key(|func| func.end) {
        functions.sort_unstable_by_key(|func| func.end);
    }
    assert!(functions.windows(2).all(|pair| pair[0].end != pair[1].end));
    let max = functions.last()?.end;
    let functions = functions.into_boxed_slice();

    let mut info = FRAME_INFO.write().unwrap();
    // Module code ranges must not overlap.
    if let Some((_, prev)) = info.ranges.range(max..).next() {
        assert!(prev.start > max);
    }
    if let Some((prev_end, _)) = info.ranges.range(..=min).next_back() {
        assert!(*prev_end < min);
    }

    let prev = info.ranges.insert(
        max,
        ModuleInfoFrameInfo {
            start: min,
            functions,
            module,
            image_base,
            debug_info: DebugInfo::new(elf_data),
            trap_reader,
        },
    );
    assert!(prev.is_none());
    Some(GlobalFrameInfoRegistration { key: max })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmer_types::entity::PrimaryMap;

    #[test]
    fn frame_lookup_preserves_indices_boundaries_and_gaps() {
        let code = [0_u8; 32];
        let base = code.as_ptr() as usize;
        let mut functions = PrimaryMap::new();
        for (offset, length) in [(16, 4), (0, 4), (4, 1), (12, 0)] {
            functions.push(FunctionExtent {
                ptr: FunctionBodyPtr(code.as_ptr().wrapping_add(offset).cast()),
                length,
            });
        }
        let registration = register(
            Arc::new(ModuleInfo::default()),
            &functions.into_boxed_slice(),
            base,
            None,
        )
        .unwrap();
        {
            let info = FRAME_INFO.read().unwrap();
            let lookup = |offset| {
                info.module_info(base + offset)?
                    .function_info(base + offset)
                    .map(|func| func.local_index.index())
            };
            assert_eq!(lookup(0), Some(1));
            assert_eq!(lookup(3), Some(1));
            assert_eq!(lookup(4), Some(2));
            assert_eq!(lookup(5), None);
            assert_eq!(lookup(12), None);
            assert_eq!(lookup(16), Some(0));
            assert_eq!(lookup(19), Some(0));
            assert_eq!(lookup(20), None);
        }
        drop(registration);
        assert!(FRAME_INFO.read().unwrap().module_info(base).is_none());
    }

    #[test]
    fn no_frames_for_empty_functions() {
        let functions = PrimaryMap::new();
        assert!(
            register(
                Arc::new(ModuleInfo::default()),
                &functions.into_boxed_slice(),
                0,
                None
            )
            .is_none()
        );
    }
}

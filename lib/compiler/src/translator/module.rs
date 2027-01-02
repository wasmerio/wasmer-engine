// This file contains code from external sources.
// Attributions: https://github.com/wasmerio/wasmer/blob/main/docs/ATTRIBUTIONS.md

//! Translation skeleton that traverses the whole WebAssembly module and call helper functions
//! to deal with each part of it.
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{FunctionBinaryReader, MiddlewareBinaryReader};

use super::environ::ModuleEnvironment;
use super::error::from_binaryreadererror_wasmerror;
use super::sections::{
    parse_data_section, parse_element_section, parse_export_section, parse_function_section,
    parse_global_section, parse_import_section, parse_memory_section, parse_name_section,
    parse_start_section, parse_table_section, parse_tag_section, parse_type_section,
};
use super::state::ModuleTranslationState;
use itertools::Itertools;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use wasmer_types::entity::PrimaryMap;
use wasmer_types::{
    ExportIndex, InitExpr, LocalFunctionIndex, ModuleInfo, TableIndex, TableMutabilityAnalysis,
    WasmError, WasmResult,
};
use wasmparser::{BinaryReader, NameSectionReader, Parser, Payload};

/// Set the flag in `modified_tables` of each table modified by a function body.
///
/// The body is skipped if every table is already marked as modified.
fn mark_tables_modified_by_function(
    function_body: &super::environ::FunctionBodyData<'_>,
    modified_tables: &PrimaryMap<TableIndex, AtomicBool>,
) -> WasmResult<()> {
    if modified_tables
        .values()
        .all(|modified| modified.load(Ordering::Relaxed))
    {
        return Ok(());
    }

    let mut reader =
        MiddlewareBinaryReader::new_with_offset(function_body.data, function_body.module_offset);

    let local_count = reader.read_local_count()?;
    for _ in 0..local_count {
        reader.read_local_decl()?;
    }

    while !reader.eof() {
        let offset = reader.original_position();
        match reader.read_operator()? {
            wasmparser::Operator::TableSet { table }
            | wasmparser::Operator::TableFill { table }
            | wasmparser::Operator::TableGrow { table }
            | wasmparser::Operator::TableInit { table, .. }
            | wasmparser::Operator::TableCopy {
                dst_table: table, ..
            }
            | wasmparser::Operator::TableAtomicSet {
                table_index: table, ..
            }
            | wasmparser::Operator::TableAtomicRmwXchg {
                table_index: table, ..
            }
            | wasmparser::Operator::TableAtomicRmwCmpxchg {
                table_index: table, ..
            } => {
                modified_tables
                    .get(TableIndex::from_u32(table))
                    .ok_or_else(|| WasmError::InvalidWebAssembly {
                        message: format!("table index out of bounds: {table}"),
                        offset,
                    })?
                    .store(true, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    Ok(())
}

pub(crate) fn analyze_table_mutability(
    module: &ModuleInfo,
    function_body_inputs: &PrimaryMap<LocalFunctionIndex, super::environ::FunctionBodyData<'_>>,
) -> WasmResult<PrimaryMap<TableIndex, TableMutabilityAnalysis>> {
    let modified_tables = module
        .tables
        .keys()
        .map(|_| AtomicBool::new(false))
        .collect::<PrimaryMap<TableIndex, _>>();
    function_body_inputs
        .iter()
        .collect_vec()
        .par_iter()
        .try_for_each(|(_local_func_index, function_body)| {
            mark_tables_modified_by_function(function_body, &modified_tables)
        })?;

    // Exported tables can be mutated by the host or other modules.
    let exported_tables = module
        .exports
        .values()
        .filter_map(|export| match export {
            ExportIndex::Table(index) => Some(*index),
            _ => None,
        })
        .collect::<HashSet<_>>();

    Ok(module
        .tables
        .iter()
        .map(|(table_index, table)| {
            if modified_tables[table_index].load(Ordering::Relaxed) {
                TableMutabilityAnalysis::ModifiedByBody
            } else if module.local_table_index(table_index).is_some()
                && table.is_fixed_funcref_table()
                && !exported_tables.contains(&table_index)
                && analyze_readonly_codegen_table(module, table_index)
            {
                TableMutabilityAnalysis::ReadonlyEligible
            } else {
                TableMutabilityAnalysis::NotModifiedByBody
            }
        })
        .collect())
}

/// Whether the table layout allows readonly codegen.
fn analyze_readonly_codegen_table(module: &ModuleInfo, table_index: TableIndex) -> bool {
    let table = module.tables[table_index];
    let Ok(table_initializer) = module
        .table_initializers
        .iter()
        .filter(|initializer| initializer.table_index == table_index)
        .exactly_one()
    else {
        return false;
    };

    // We're expecting all table elements are initialized except the first one (null pointer).
    if table_initializer.offset_expr != InitExpr::I32Const(1)
        || table_initializer.elements.len() as u32 != table.minimum().saturating_sub(1)
    {
        return false;
    }

    // Imported functions carry their own host environment / callee VMContext.
    !table_initializer
        .elements
        .iter()
        .any(|func_index| module.is_imported_function(*func_index))
}

/// Translate a sequence of bytes forming a valid Wasm binary into a
/// parsed ModuleInfo `ModuleTranslationState`.
pub fn translate_module<'data>(
    data: &'data [u8],
    environ: &mut ModuleEnvironment<'data>,
) -> WasmResult<ModuleTranslationState> {
    let mut module_translation_state = ModuleTranslationState::new();

    // Custom sections can precede the function declarations. Defer names
    // until the index space, including imported functions, is known.
    let mut name_sections = Vec::new();
    for payload in Parser::new(0).parse_all(data) {
        match payload.map_err(from_binaryreadererror_wasmerror)? {
            Payload::Version { .. } | Payload::End { .. } => {}

            Payload::TypeSection(types) => {
                parse_type_section(types, &mut module_translation_state, environ)?;
            }

            Payload::ImportSection(imports) => {
                parse_import_section(imports, environ)?;
            }

            Payload::FunctionSection(functions) => {
                parse_function_section(functions, environ)?;
            }

            Payload::TableSection(tables) => {
                parse_table_section(tables, environ)?;
            }

            Payload::MemorySection(memories) => {
                parse_memory_section(memories, environ)?;
            }

            Payload::GlobalSection(globals) => {
                parse_global_section(globals, environ)?;
            }

            Payload::ExportSection(exports) => {
                parse_export_section(exports, environ)?;
            }

            Payload::StartSection { func, .. } => {
                parse_start_section(func, environ)?;
            }

            Payload::ElementSection(elements) => {
                parse_element_section(elements, environ)?;
            }

            Payload::CodeSectionStart {
                unchecked_range, ..
            } => {
                module_translation_state.code_section_offset = Some(unchecked_range.start);
            }
            Payload::CodeSectionEntry(code) => {
                let mut code = code.get_binary_reader();
                let size = code.bytes_remaining();
                let offset = code.original_position();
                environ.define_function_body(
                    &module_translation_state,
                    code.read_bytes(size)
                        .map_err(from_binaryreadererror_wasmerror)?,
                    offset,
                )?;
            }

            Payload::DataSection(data) => {
                parse_data_section(data, environ)?;
            }

            Payload::DataCountSection { count, .. } => {
                environ.reserve_passive_data(count)?;
            }

            Payload::TagSection(t) => parse_tag_section(t, environ)?,

            Payload::CustomSection(sectionreader) => {
                // We still add the custom section data, but also read it as name section reader
                let name = sectionreader.name();
                environ.custom_section(name, sectionreader.data())?;
                if name == "name" {
                    name_sections.push(NameSectionReader::new(BinaryReader::new(
                        sectionreader.data(),
                        sectionreader.data_offset(),
                    )));
                }
            }

            Payload::UnknownSection { .. } => unreachable!(),
            k => {
                return Err(WasmError::Unsupported(format!(
                    "Unsupported payload kind: {k:?}"
                )));
            }
        }
    }

    for names in name_sections {
        parse_name_section(names, environ)?;
    }
    Ok(module_translation_state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmer_types::FunctionIndex;

    #[test]
    fn early_names_respect_function_indices() {
        // Four functions. Name the first and third "dup", the fourth "",
        // repeat the empty entry, and append invalid indices u32::MAX - 1 and u32::MAX.
        let wasm = b"\0asm\x01\0\0\0\
            \x00\x24\x04name\x01\x1d\x06\x00\x03dup\x02\x03dup\x03\x00\x03\x00\xfe\xff\xff\xff\x0f\x01x\xff\xff\xff\xff\x0f\x01y\
            \x01\x04\x01\x60\x00\x00\x03\x05\x04\x00\x00\x00\x00\
            \x0a\x0d\x04\x02\x00\x0b\x02\x00\x0b\x02\x00\x0b\x02\x00\x0b";
        let module = ModuleEnvironment::new().translate(wasm).unwrap().module;
        assert_eq!(module.function_names.get(FunctionIndex::from_u32(3)), None);
        assert_eq!(module.function_names[FunctionIndex::from_u32(3)], "");
        assert_eq!(
            module.function_name(FunctionIndex::from_u32(0)),
            Some("dup")
        );
        assert_eq!(module.function_name(FunctionIndex::from_u32(1)), None);
        assert_eq!(
            module.function_name(FunctionIndex::from_u32(2)),
            Some("dup.0")
        );
        assert_eq!(module.function_name(FunctionIndex::from_u32(3)), None);
        assert_eq!(
            module.get_function_name(FunctionIndex::from_u32(1)),
            "function_1"
        );
    }
}

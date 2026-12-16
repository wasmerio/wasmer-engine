// This file contains code from external sources.
// Attributions: https://github.com/wasmerio/wasmer/blob/main/docs/ATTRIBUTIONS.md

//! Helper functions to gather information for each of the non-function sections of a
//! WebAssembly module.
//!
//! The code of these helper functions is straightforward since they only read metadata
//! about linear memories, tables, globals, etc. and store them for later use.
//!
//! The special case of the initialize expressions for table elements offsets or global variables
//! is handled, according to the semantics of WebAssembly, to only specific expressions that are
//! interpreted on the fly.

use super::environ::ModuleEnvironment;
use super::error::from_binaryreadererror_wasmerror;
use super::state::ModuleTranslationState;
use std::borrow::Cow;
use std::boxed::Box;
use std::collections::HashMap;
use std::vec::Vec;
use wasmer_types::entity::packed_option::ReservedValue;
use wasmer_types::entity::{EntityRef, PrimaryMap};
use wasmer_types::{
    DataIndex, DataInitializer, DataOffset, ElemIndex, FunctionIndex, FunctionType, GlobalIndex,
    GlobalInit, GlobalType, InitExpr, InitExprOp, MemoryIndex, MemoryType, ModuleInfo, Pages,
    SignatureIndex, TableIndex, TableType, TagIndex, Type, V128,
};
use wasmer_types::{WasmError, WasmResult};
use wasmparser::{
    self, Data, DataKind, DataSectionReader, Element, ElementItems, ElementKind,
    ElementSectionReader, Export, ExportSectionReader, ExternalKind, FunctionSectionReader,
    GlobalSectionReader, GlobalType as WPGlobalType, ImportSectionReader, Imports,
    MemorySectionReader, MemoryType as WPMemoryType, NameSectionReader, Operator,
    TableSectionReader, TagType as WPTagType, TypeRef, TypeSectionReader,
};

/// Helper function translating wasmparser types to Wasm Type.
pub fn wptype_to_type(ty: wasmparser::ValType) -> WasmResult<Type> {
    match ty {
        wasmparser::ValType::I32 => Ok(Type::I32),
        wasmparser::ValType::I64 => Ok(Type::I64),
        wasmparser::ValType::F32 => Ok(Type::F32),
        wasmparser::ValType::F64 => Ok(Type::F64),
        wasmparser::ValType::V128 => Ok(Type::V128),
        wasmparser::ValType::Ref(ty) => wpreftype_to_type(ty),
    }
}

/// Converts a wasmparser ref type to a Wasm Type.
pub fn wpreftype_to_type(ty: wasmparser::RefType) -> WasmResult<Type> {
    if ty.is_extern_ref() {
        Ok(Type::ExternRef)
    } else if ty.is_func_ref() {
        Ok(Type::FuncRef)
    } else if ty == wasmparser::RefType::EXNREF || ty == wasmparser::RefType::EXN {
        // no `.is_exnref` yet
        Ok(Type::ExceptionRef)
    } else {
        Err(wasm_unsupported!("unsupported reference type: {:?}", ty))
    }
}

/// Converts a wasmparser table element type to a Wasm Type.
fn wptabletype_to_type(ty: wasmparser::RefType) -> WasmResult<Type> {
    match wpreftype_to_type(ty)? {
        Type::ExceptionRef => Err(wasm_unsupported!(
            "tables of exnref elements are not supported yet"
        )),
        ty => Ok(ty),
    }
}

/// Converts a wasmparser heap type to a Wasm Type.
pub fn wpheaptype_to_type(ty: wasmparser::HeapType) -> WasmResult<Type> {
    match ty {
        wasmparser::HeapType::Abstract { ty, .. } => match ty {
            wasmparser::AbstractHeapType::Func => Ok(Type::FuncRef),
            wasmparser::AbstractHeapType::Extern => Ok(Type::ExternRef),
            wasmparser::AbstractHeapType::Exn => Ok(Type::ExceptionRef),
            other => Err(wasm_unsupported!("unsupported reference type: {other:?}")),
        },
        other => Err(wasm_unsupported!("unsupported reference type: {other:?}")),
    }
}

/// Parses the Type section of the wasm module.
pub fn parse_type_section(
    types: TypeSectionReader,
    module_translation_state: &mut ModuleTranslationState,
    environ: &mut ModuleEnvironment,
) -> WasmResult<()> {
    let count = types.count();
    environ.reserve_signatures(count)?;

    for res in types.into_iter_err_on_gc_types() {
        let functype = res.map_err(from_binaryreadererror_wasmerror)?;

        let params = functype.params();
        let returns = functype.results();
        let sig_params: Box<[Type]> = params
            .iter()
            .map(|ty| {
                wptype_to_type(*ty)
                    .expect("only numeric types are supported in function signatures")
            })
            .collect();
        let sig_returns: Box<[Type]> = returns
            .iter()
            .map(|ty| {
                wptype_to_type(*ty)
                    .expect("only numeric types are supported in function signatures")
            })
            .collect();
        let sig = FunctionType::new(sig_params, sig_returns);
        environ.declare_signature(sig)?;
        module_translation_state
            .wasm_types
            .push((params.to_vec().into(), returns.to_vec().into()));
    }

    Ok(())
}

fn wpmemorytype_to_type(ty: WPMemoryType) -> WasmResult<MemoryType> {
    if ty.memory64 {
        return Err(wasm_unsupported!("64bit memory not implemented yet"));
    }
    let pages = |count| {
        let count = u32::try_from(count).map_err(|_| WasmError::ImplLimitExceeded)?;
        Pages::try_from_pages(count).map_err(|_| WasmError::ImplLimitExceeded)
    };
    let Ok(memory) = MemoryType::new(
        pages(ty.initial)?,
        ty.maximum.map(pages).transpose()?,
        ty.shared,
    );
    Ok(memory)
}

/// Parses the Import section of the wasm module.
pub fn parse_import_section<'data>(
    imports: ImportSectionReader<'data>,
    environ: &mut ModuleEnvironment<'data>,
) -> WasmResult<()> {
    environ.reserve_imports(imports.count())?;

    for entry in imports {
        let import = entry.map_err(from_binaryreadererror_wasmerror)?;
        let Imports::Single(_index, import) = import else {
            return Err(WasmError::Generic(
                "non-Single section Imports not implemented yet".to_string(),
            ));
        };
        let module_name = import.module;
        let field_name = import.name;

        match import.ty {
            TypeRef::Func(sig) => {
                environ.declare_func_import(
                    SignatureIndex::from_u32(sig),
                    module_name,
                    field_name,
                )?;
            }
            TypeRef::FuncExact(_) => {
                return Err(WasmError::Generic(
                    "custom-descriptors not implemented yet".to_string(),
                ));
            }
            TypeRef::Tag(t) => {
                environ.declare_tag_import(t, module_name, field_name)?;
            }
            TypeRef::Memory(ty) => {
                environ.declare_memory_import(
                    wpmemorytype_to_type(ty)?,
                    module_name,
                    field_name,
                )?;
            }
            TypeRef::Global(ref ty) => {
                environ.declare_global_import(
                    GlobalType {
                        ty: wptype_to_type(ty.content_type)?,
                        mutability: ty.mutable.into(),
                    },
                    module_name,
                    field_name,
                )?;
            }
            TypeRef::Table(ref tab) => {
                environ.declare_table_import(
                    TableType::new(
                        wptabletype_to_type(tab.element_type)?,
                        tab.initial as u32,
                        tab.maximum.map(|v| v as u32),
                    ),
                    module_name,
                    field_name,
                )?;
            }
        }
    }

    environ.finish_imports()?;
    Ok(())
}

/// Parses the Function section of the wasm module.
pub fn parse_function_section(
    functions: FunctionSectionReader,
    environ: &mut ModuleEnvironment,
) -> WasmResult<()> {
    let num_functions = functions.count();
    if num_functions == u32::MAX {
        // We reserve `u32::MAX` for our own use.
        return Err(WasmError::ImplLimitExceeded);
    }

    environ.reserve_func_types(num_functions)?;

    for entry in functions {
        let sigindex = entry.map_err(from_binaryreadererror_wasmerror)?;
        environ.declare_func_type(SignatureIndex::from_u32(sigindex))?;
    }

    Ok(())
}

/// Parses the Table section of the wasm module.
pub fn parse_table_section(
    tables: TableSectionReader,
    environ: &mut ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_tables(tables.count())?;

    for entry in tables {
        let table = entry.map_err(from_binaryreadererror_wasmerror)?;
        if table.ty.table64 {
            unimplemented!("64bit tables are not implemented yet");
        }
        environ.declare_table(TableType::new(
            wptabletype_to_type(table.ty.element_type)?,
            table.ty.initial as u32,
            table.ty.maximum.map(|v| v as u32),
        ))?;
    }

    Ok(())
}

/// Parses the Memory section of the wasm module.
pub fn parse_memory_section(
    memories: MemorySectionReader,
    environ: &mut ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_memories(memories.count())?;

    for entry in memories {
        let ty = entry.map_err(from_binaryreadererror_wasmerror)?;
        environ.declare_memory(wpmemorytype_to_type(ty)?)?;
    }

    Ok(())
}

/// Parser the Tag section of the wasm module.
pub fn parse_tag_section(
    tags: wasmparser::SectionLimited<wasmparser::TagType>,
    environ: &mut ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_tags(tags.count())?;

    for entry in tags {
        let WPTagType { func_type_idx, .. } = entry.map_err(from_binaryreadererror_wasmerror)?;
        environ.declare_tag(SignatureIndex::from_u32(func_type_idx))?;
    }

    Ok(())
}

fn parse_serialized_init_expr(
    expr: &wasmparser::ConstExpr<'_>,
    section_name: &str,
    module: &ModuleInfo,
) -> WasmResult<InitExpr> {
    let mut reader = expr.get_operators_reader();
    let mut ops = Vec::new();
    loop {
        let op = reader.read().map_err(from_binaryreadererror_wasmerror)?;
        match op {
            Operator::End => break,
            Operator::I32Const { value } => ops.push(InitExprOp::I32Const(value)),
            Operator::I64Const { value } => ops.push(InitExprOp::I64Const(value)),
            Operator::GlobalGet { global_index } => {
                let global_index = GlobalIndex::from_u32(global_index);
                let global_type = module
                    .global_type(global_index)
                    .expect("Global index must be valid");

                match global_type.ty {
                    Type::I32 => ops.push(InitExprOp::GlobalGetI32(global_index)),
                    Type::I64 => ops.push(InitExprOp::GlobalGetI64(global_index)),
                    other => {
                        return Err(wasm_unsupported!(
                            "unsupported init expr in {section_name}: global.get type must be i32 or i64, got {other:?}",
                        ));
                    }
                }
            }
            Operator::I32Add => ops.push(InitExprOp::I32Add),
            Operator::I32Sub => ops.push(InitExprOp::I32Sub),
            Operator::I32Mul => ops.push(InitExprOp::I32Mul),
            Operator::I64Add => ops.push(InitExprOp::I64Add),
            Operator::I64Sub => ops.push(InitExprOp::I64Sub),
            Operator::I64Mul => ops.push(InitExprOp::I64Mul),
            other => {
                return Err(wasm_unsupported!(
                    "unsupported init expr in {section_name}: {other:?}",
                ));
            }
        }
    }

    if ops.is_empty() {
        return Err(wasm_unsupported!("empty init expr in {section_name}"));
    }

    Ok(InitExpr::new(ops.into_boxed_slice()))
}

fn parse_global_initializer(
    init_expr: &wasmparser::ConstExpr<'_>,
    module: &ModuleInfo,
) -> WasmResult<GlobalInit> {
    let mut init_expr_reader = init_expr.get_operators_reader();
    let first = init_expr_reader
        .read()
        .map_err(from_binaryreadererror_wasmerror)?;
    let second = init_expr_reader
        .read()
        .map_err(from_binaryreadererror_wasmerror)?;

    if matches!(second, Operator::End) {
        return match first {
            Operator::I32Const { value } => Ok(GlobalInit::I32Const(value)),
            Operator::I64Const { value } => Ok(GlobalInit::I64Const(value)),
            Operator::F32Const { value } => Ok(GlobalInit::F32Const(f32::from_bits(value.bits()))),
            Operator::F64Const { value } => Ok(GlobalInit::F64Const(f64::from_bits(value.bits()))),
            Operator::V128Const { value } => Ok(GlobalInit::V128Const(V128::from(*value.bytes()))),
            Operator::RefNull { hty: _ } => {
                // TODO: Do we need to handle different heap types here?
                Ok(GlobalInit::RefNullConst)
            }
            Operator::RefFunc { function_index } => {
                Ok(GlobalInit::RefFunc(FunctionIndex::from_u32(function_index)))
            }
            Operator::GlobalGet { global_index } => {
                Ok(GlobalInit::GetGlobal(GlobalIndex::from_u32(global_index)))
            }
            other => Err(wasm_unsupported!(
                "unsupported init expr in global section: {other:?}",
            )),
        };
    }

    let expr = parse_serialized_init_expr(init_expr, "global section", module)?;
    Ok(GlobalInit::Expr(expr))
}

/// Parses the Global section of the wasm module.
pub fn parse_global_section(
    globals: GlobalSectionReader,
    environ: &mut ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_globals(globals.count())?;

    for entry in globals {
        let wasmparser::Global {
            ty:
                WPGlobalType {
                    content_type,
                    mutable,
                    ..
                },
            init_expr,
        } = entry.map_err(from_binaryreadererror_wasmerror)?;
        let initializer = parse_global_initializer(&init_expr, &environ.module)?;
        let global = GlobalType {
            ty: wptype_to_type(content_type).unwrap(),
            mutability: mutable.into(),
        };
        environ.declare_global(global, initializer)?;
    }

    Ok(())
}

/// Parses the Export section of the wasm module.
pub fn parse_export_section<'data>(
    exports: ExportSectionReader<'data>,
    environ: &mut ModuleEnvironment<'data>,
) -> WasmResult<()> {
    environ.reserve_exports(exports.count())?;

    for entry in exports {
        let Export {
            name: field,
            ref kind,
            index,
        } = entry.map_err(from_binaryreadererror_wasmerror)?;

        // The input has already been validated, so we should be able to
        // assume valid UTF-8 and use `from_utf8_unchecked` if performance
        // becomes a concern here.
        let index = index as usize;
        match *kind {
            ExternalKind::Func => environ.declare_func_export(FunctionIndex::new(index), field)?,
            ExternalKind::Table => environ.declare_table_export(TableIndex::new(index), field)?,
            ExternalKind::Memory => {
                environ.declare_memory_export(MemoryIndex::new(index), field)?
            }
            ExternalKind::Global => {
                environ.declare_global_export(GlobalIndex::new(index), field)?
            }
            ExternalKind::Tag => environ.declare_tag_export(TagIndex::new(index), field)?,
            ExternalKind::FuncExact => unimplemented!("custom-descriptors not implemented yet"),
        }
    }

    environ.finish_exports()?;
    Ok(())
}

/// Parses the Start section of the wasm module.
pub fn parse_start_section(index: u32, environ: &mut ModuleEnvironment) -> WasmResult<()> {
    environ.declare_start_function(FunctionIndex::from_u32(index))?;
    Ok(())
}

fn read_elems(items: &ElementItems) -> WasmResult<Box<[FunctionIndex]>> {
    let mut out = Vec::new();

    match items {
        ElementItems::Functions(funcs) => {
            for res in funcs.clone().into_iter() {
                let func_index = res.map_err(from_binaryreadererror_wasmerror)?;
                out.push(FunctionIndex::from_u32(func_index));
            }
        }
        ElementItems::Expressions(ty, section) => {
            // TODO: check type is supported
            if !(ty.is_extern_ref() || ty.is_func_ref()) {
                return Err(wasm_unsupported!(
                    "unsupported element type in element section: {:?}",
                    ty
                ));
            }

            for res in section.clone().into_iter() {
                let expr = res.map_err(from_binaryreadererror_wasmerror)?;

                let op = expr
                    .get_operators_reader()
                    .read()
                    .map_err(from_binaryreadererror_wasmerror)?;
                match op {
                    Operator::RefNull { .. } => out.push(FunctionIndex::reserved_value()),
                    Operator::RefFunc { function_index } => {
                        out.push(FunctionIndex::from_u32(function_index))
                    }
                    other => {
                        return Err(WasmError::Unsupported(format!(
                            "unsupported init expr in element section: {other:?}",
                        )));
                    }
                }
            }
        }
    }

    Ok(out.into_boxed_slice())
}

/// Parses the Element section of the wasm module.
pub fn parse_element_section(
    elements: ElementSectionReader<'_>,
    environ: &mut ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_table_initializers(elements.count())?;

    for (index, elem) in elements.into_iter().enumerate() {
        let Element {
            kind,
            items,
            range: _,
        } = elem.map_err(from_binaryreadererror_wasmerror)?;

        match kind {
            ElementKind::Active {
                table_index,
                offset_expr,
            } => {
                let segments = read_elems(&items)?;
                let table_index = TableIndex::from_u32(table_index.unwrap_or(0));
                let offset_expr =
                    parse_serialized_init_expr(&offset_expr, "element section", &environ.module)?;
                environ.declare_table_initializers(table_index, offset_expr, segments)?
            }
            ElementKind::Passive => {
                let segments = read_elems(&items)?;
                let index = ElemIndex::from_u32(index as u32);
                environ.declare_passive_element(index, segments)?;
            }
            ElementKind::Declared => (),
        }
    }
    Ok(())
}

// Avoid building a boxed operator list for the common i32.const ... end form.
fn parse_data_offset(
    expr: &wasmparser::ConstExpr<'_>,
    module: &ModuleInfo,
) -> WasmResult<DataOffset> {
    let mut reader = expr.get_operators_reader();
    if let Operator::I32Const { value } = reader.read().map_err(from_binaryreadererror_wasmerror)?
        && matches!(
            reader.read().map_err(from_binaryreadererror_wasmerror)?,
            Operator::End
        )
        && reader.eof()
    {
        return Ok(DataOffset::Constant(value));
    }
    parse_serialized_init_expr(expr, "data section", module).map(DataOffset::Expression)
}

/// Parses the Data section of the wasm module.
pub fn parse_data_section<'data>(
    data: DataSectionReader<'data>,
    environ: &mut ModuleEnvironment<'data>,
) -> WasmResult<()> {
    environ
        .data_initializers
        .reserve_exact(data.count() as usize);

    for (index, entry) in data.into_iter().enumerate() {
        let Data {
            kind,
            data,
            range: _,
        } = entry.map_err(from_binaryreadererror_wasmerror)?;
        match kind {
            DataKind::Active {
                memory_index,
                offset_expr,
            } => {
                environ.data_initializers.push((
                    DataInitializer {
                        memory_index: MemoryIndex::from_u32(memory_index),
                        offset: parse_data_offset(&offset_expr, &environ.module)?,
                        length: u32::try_from(data.len())
                            .map_err(|_| wasm_unsupported!("active segment exceeds u32"))?,
                    },
                    data,
                ));
            }
            DataKind::Passive => {
                let index = DataIndex::from_u32(index as u32);
                environ.declare_passive_data(index, data)?;
            }
        }
    }

    environ.module.num_active_data_segments = environ.data_initializers.len();
    Ok(())
}

/// Parses the Name section of the wasm module.
pub fn parse_name_section<'data>(
    names: NameSectionReader<'data>,
    environ: &mut ModuleEnvironment<'data>,
) -> WasmResult<()> {
    let mut functions = PrimaryMap::new();
    let mut suffixes = HashMap::<Cow<'_, str>, usize>::new();

    for subsection in names.into_iter().flatten() {
        match subsection {
            wasmparser::Name::Module { name, .. } => environ.declare_module_name(name)?,
            wasmparser::Name::Function(entries) => {
                for naming in entries.into_iter().flatten() {
                    // A custom section can refer to a nonexistent function.
                    if naming.index as usize >= environ.module.functions.len() {
                        continue;
                    }
                    if functions.is_empty() {
                        functions = environ.module.functions.values().map(|_| None).collect();
                    }
                    // Borrow unique names from the section while assigning duplicate suffixes.
                    let name = match suffixes.get_mut(naming.name) {
                        Some(next) => {
                            let name = format!("{}.{next}", naming.name);
                            *next += 1;
                            suffixes.entry(Cow::Owned(name.clone())).or_default();
                            name
                        }
                        None => {
                            suffixes.insert(Cow::Borrowed(naming.name), 0);
                            naming.name.to_owned()
                        }
                    };
                    functions[FunctionIndex::from_u32(naming.index)] = Some(name);
                }
            }
            _ => {}
        }
    }

    environ.module.function_names = wasmer_types::FunctionNames::from_map(functions)
        .map_err(|e| WasmError::Generic(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_offset_requires_a_single_i32_constant() {
        let parse = |bytes: &[u8]| {
            let expr = wasmparser::ConstExpr::new(wasmparser::BinaryReader::new(bytes, 0));
            parse_data_offset(&expr, &ModuleInfo::default()).unwrap()
        };
        assert_eq!(parse(b"\x41\x7f\x0b"), DataOffset::Constant(-1));
        assert_eq!(
            parse(b"\x41\x01\x41\x02\x6a\x0b"),
            DataOffset::Expression(InitExpr::new([
                InitExprOp::I32Const(1),
                InitExprOp::I32Const(2),
                InitExprOp::I32Add,
            ]))
        );
        assert_eq!(
            parse(b"\x42\x01\x0b"),
            DataOffset::Expression(InitExpr::new([InitExprOp::I64Const(1)]))
        );
    }
}

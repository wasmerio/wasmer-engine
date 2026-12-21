// This file contains code from external sources.
// Attributions: https://github.com/wasmerio/wasmer/blob/main/docs/ATTRIBUTIONS.md

//! Data structure for representing WebAssembly modules in a
//! `wasmer_engine::Module`.

use crate::entity::{EntityRef, PrimaryMap, SecondaryMap};
use crate::indexes::SignatureHash;
use crate::{
    CustomSectionIndex, DataIndex, ElemIndex, ExportIndex, ExportType, ExternType, FunctionIndex,
    FunctionType, GlobalIndex, GlobalInit, GlobalType, ImportIndex, ImportType, LocalFunctionIndex,
    LocalGlobalIndex, LocalMemoryIndex, LocalTableIndex, LocalTagIndex, MemoryIndex, MemoryType,
    ModuleHash, SignatureIndex, TableIndex, TableInitializer, TableType, TagIndex, TagType,
    WasmError, WasmResult,
};

use bytes::Bytes;
use indexmap::IndexMap;
use itertools::Itertools;
use rkyv::rancor::Fallible;
use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
#[cfg(feature = "enable-serde")]
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fmt;
use std::iter::ExactSizeIterator;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

/// Current ABI version. Increment this any time breaking changes are made
/// to the format of the serialized data, or to the ABI between compiled code
/// and the runtime (such as the `VMContext` layout).
///
/// It is stored in every native artifact, and an artifact with another
/// version, or none, fails to load.
pub const ARTIFACT_VERSION: u32 = 34;

#[derive(Debug, Clone, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[rkyv(derive(Debug))]
pub struct ModuleId {
    id: usize,
}

impl ModuleId {
    pub fn id(&self) -> String {
        format!("{}", self.id)
    }
}

impl Default for ModuleId {
    fn default() -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        Self {
            id: NEXT_ID.fetch_add(1, SeqCst),
        }
    }
}

/// The compiler that built a module.
///
/// Code built by different compilers does not follow the same conventions
/// (calling conventions, hidden parameters, trampolines), so a store only
/// runs modules built by one compiler.
#[derive(
    Debug,
    Copy,
    Clone,
    Eq,
    PartialEq,
    Hash,
    RkyvSerialize,
    RkyvDeserialize,
    Archive,
    strum::Display,
    strum::IntoStaticStr,
)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[rkyv(derive(Debug), compare(PartialEq))]
#[strum(serialize_all = "lowercase")]
#[repr(u8)]
pub enum CompilerKind {
    /// The Singlepass compiler.
    Singlepass,
    /// The Cranelift compiler.
    Cranelift,
    /// The LLVM compiler.
    LLVM,
}

/// Hash key of an import
#[derive(Debug, Hash, Eq, PartialEq, Clone, Default, RkyvSerialize, RkyvDeserialize, Archive)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
#[rkyv(derive(PartialOrd, Ord, PartialEq, Eq, Hash, Debug))]
pub struct ImportKey {
    /// Module name
    pub module: String,
    /// Field name
    pub field: String,
    /// Import index
    pub import_idx: u32,
}

impl From<(String, String, u32)> for ImportKey {
    fn from((module, field, import_idx): (String, String, u32)) -> Self {
        Self {
            module,
            field,
            import_idx,
        }
    }
}

#[cfg(feature = "enable-serde")]
mod serde_imports {

    use crate::ImportIndex;
    use crate::ImportKey;
    use indexmap::IndexMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    type InitialType = IndexMap<ImportKey, ImportIndex>;
    type SerializedType = Vec<(ImportKey, ImportIndex)>;
    // IndexMap<ImportKey, ImportIndex>
    // Vec<
    pub fn serialize<S: Serializer>(s: &InitialType, serializer: S) -> Result<S::Ok, S::Error> {
        let vec: SerializedType = s
            .iter()
            .map(|(a, b)| (a.clone(), b.clone()))
            .collect::<Vec<_>>();
        vec.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<InitialType, D::Error> {
        let serialized = <SerializedType as Deserialize>::deserialize(deserializer)?;
        Ok(serialized.into_iter().collect())
    }
}

// Preserve the sequence encoding of the original Arc<[u8]> and Box<[u8]>.
// Bytes' own Serde implementation uses the distinct byte-buffer encoding.
#[cfg(feature = "enable-serde")]
mod serde_passive_data {
    use super::{BTreeMap, Bytes, DataIndex};
    use serde::{Deserialize, Deserializer, Serializer};

    type Segments = BTreeMap<DataIndex, Bytes>;

    pub fn serialize<S: Serializer>(data: &Segments, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(data.iter().map(|(key, bytes)| (key, bytes.as_ref())))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Segments, D::Error> {
        let data = BTreeMap::<DataIndex, Vec<u8>>::deserialize(de)?;
        Ok(data
            .into_iter()
            .map(|(key, bytes)| (key, bytes.into()))
            .collect())
    }
}

#[cfg(feature = "enable-serde")]
mod serde_custom_sections {
    use super::{Bytes, CustomSectionIndex, PrimaryMap};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    type Sections = PrimaryMap<CustomSectionIndex, Bytes>;

    pub fn serialize<S: Serializer>(data: &Sections, serializer: S) -> Result<S::Ok, S::Error> {
        let sections: PrimaryMap<CustomSectionIndex, &[u8]> =
            data.values().map(Bytes::as_ref).collect();
        sections.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Sections, D::Error> {
        let data = PrimaryMap::<CustomSectionIndex, Vec<u8>>::deserialize(de)?;
        Ok(data.elems.into_iter().map(Bytes::from).collect())
    }
}

/// A translated WebAssembly module, excluding the function bodies and
/// memory initializers.
///
/// IMPORTANT: since this struct will be serialized as part of the compiled module artifact,
/// if you change this struct, do not forget to update [`ARTIFACT_VERSION`]
/// to make sure we don't break compatibility between versions.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "enable-serde", derive(Serialize, Deserialize))]
pub struct ModuleInfo {
    /// A unique identifier (within this process) for this module.
    ///
    /// We skip serialization/deserialization of this field, as it
    /// should be computed by the process.
    /// It's not skipped in rkyv, but that is okay, because even though it's skipped in bincode/serde
    /// it's still deserialized back as a garbage number, and later override from computed by the process
    #[cfg_attr(feature = "enable-serde", serde(skip_serializing, skip_deserializing))]
    pub id: ModuleId,

    /// hash of the module
    pub hash: Option<ModuleHash>,

    /// The name of this wasm module, often found in the wasm file.
    pub name: Option<String>,

    /// Imported entities with the (module, field, index_of_the_import)
    ///
    /// Keeping the `index_of_the_import` is important, as there can be
    /// two same references to the same import, and we don't want to confuse
    /// them.
    #[cfg_attr(feature = "enable-serde", serde(with = "serde_imports"))]
    pub imports: IndexMap<ImportKey, ImportIndex>,

    /// Exported entities.
    pub exports: IndexMap<String, ExportIndex>,

    /// The module "start" function, if present.
    pub start_function: Option<FunctionIndex>,

    /// WebAssembly table initializers.
    pub table_initializers: Vec<TableInitializer>,

    /// WebAssembly passive elements.
    pub passive_elements: HashMap<ElemIndex, Box<[FunctionIndex]>>,

    /// WebAssembly passive data segments.
    ///
    /// Instances share immutable bytes and track `data.drop` independently.
    #[cfg_attr(feature = "enable-serde", serde(with = "serde_passive_data"))]
    pub passive_data: BTreeMap<DataIndex, Bytes>,

    /// WebAssembly global initializers: one for every global the module
    /// defines. A backend whose host compiles the module leaves this empty
    /// when one of them is outside what [`GlobalInit`] expresses.
    pub global_initializers: PrimaryMap<LocalGlobalIndex, GlobalInit>,

    /// Function names by Wasm index. Unnamed functions default to an empty string.
    pub function_names: SecondaryMap<FunctionIndex, String>,

    /// WebAssembly function signatures.
    pub signatures: PrimaryMap<SignatureIndex, FunctionType>,

    /// WebAssembly function signature hashes.
    pub signature_hashes: PrimaryMap<SignatureIndex, SignatureHash>,

    /// Whether local function entry points take a hidden memory #0 base parameter (used by LLVM).
    pub m0_pass_param_enabled: bool,

    /// Whether local functions use Cranelift's tail calling convention.
    pub uses_tail_call_conv: bool,

    /// The compiler that built the module, or `None` if it is not compiled.
    pub compiler: Option<CompilerKind>,

    /// WebAssembly functions (imported and local).
    pub functions: PrimaryMap<FunctionIndex, SignatureIndex>,

    /// WebAssembly tables (imported and local).
    pub tables: PrimaryMap<TableIndex, TableType>,

    /// WebAssembly linear memories (imported and local).
    pub memories: PrimaryMap<MemoryIndex, MemoryType>,

    /// WebAssembly global variables (imported and local).
    pub globals: PrimaryMap<GlobalIndex, GlobalType>,

    /// WebAssembly tag variables (imported and local).
    pub tags: PrimaryMap<TagIndex, SignatureIndex>,

    /// Custom sections in the module.
    pub custom_sections: IndexMap<String, CustomSectionIndex>,

    /// Custom section bytes, shared with the artifact mapping on file loads.
    #[cfg_attr(feature = "enable-serde", serde(with = "serde_custom_sections"))]
    pub custom_sections_data: PrimaryMap<CustomSectionIndex, Bytes>,

    /// Number of imported functions in the module.
    pub num_imported_functions: usize,

    /// Number of imported tables in the module.
    pub num_imported_tables: usize,

    /// Number of imported memories in the module.
    pub num_imported_memories: usize,

    /// Number of imported tags in the module.
    pub num_imported_tags: usize,

    /// Number of imported globals in the module.
    pub num_imported_globals: usize,

    /// Number of active data segments in the module. Their bytes are not
    /// kept here: a compiled artifact holds them as its data initializers,
    /// and restores this number from them when it is read back, so it is not
    /// part of the serialized info.
    pub num_active_data_segments: usize,
}

// Bytes is external to both Wasmer and loupe. Count its payload directly
// and delegate the remaining heap-backed fields to their usual implementations.
#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for ModuleInfo {
    fn size_of_val(&self, tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        use std::mem::{size_of, size_of_val};
        // A field's heap part: its deep size less its inline size, which `size_of_val(self)`
        // already counts. loupe sizes some values (a `String`, a `&str`) below their inline
        // size, so this saturates rather than underflow.
        let mut heap = |field: &dyn loupe::MemoryUsage| {
            field
                .size_of_val(tracker)
                .saturating_sub(size_of_val(field))
        };
        size_of_val(self)
            + heap(&self.hash)
            + heap(&self.name)
            + heap(&self.imports)
            + heap(&self.exports)
            + heap(&self.table_initializers)
            + heap(&self.passive_elements)
            + heap(&self.global_initializers)
            + heap(&self.function_names)
            + heap(&self.signatures)
            + heap(&self.signature_hashes)
            + heap(&self.functions)
            + heap(&self.tables)
            + heap(&self.memories)
            + heap(&self.globals)
            + heap(&self.tags)
            + heap(&self.custom_sections)
            + self
                .custom_sections_data
                .values()
                .map(|data| size_of::<Bytes>() + data.len())
                .sum::<usize>()
            + self
                .passive_data
                .values()
                .map(|data| size_of::<DataIndex>() + size_of::<Bytes>() + data.len())
                .sum::<usize>()
    }
}

/// Mirror version of ModuleInfo that can derive rkyv traits
#[derive(Debug, RkyvSerialize, RkyvDeserialize, Archive)]
#[rkyv(derive(Debug))]
pub struct ArchivableModuleInfo {
    name: Option<String>,
    hash: Option<ModuleHash>,
    imports: IndexMap<ImportKey, ImportIndex>,
    exports: IndexMap<String, ExportIndex>,
    start_function: Option<FunctionIndex>,
    table_initializers: Vec<TableInitializer>,
    passive_elements: BTreeMap<ElemIndex, Box<[FunctionIndex]>>,
    #[rkyv(with = rkyv::with::MapKV<rkyv::with::Identity, crate::metadata::Payload>)]
    passive_data: BTreeMap<DataIndex, Bytes>,
    global_initializers: PrimaryMap<LocalGlobalIndex, GlobalInit>,
    function_names: SecondaryMap<FunctionIndex, String>,
    signatures: PrimaryMap<SignatureIndex, FunctionType>,
    signature_hashes: PrimaryMap<SignatureIndex, SignatureHash>,
    m0_pass_param_enabled: bool,
    uses_tail_call_conv: bool,
    compiler: Option<CompilerKind>,
    functions: PrimaryMap<FunctionIndex, SignatureIndex>,
    tables: PrimaryMap<TableIndex, TableType>,
    memories: PrimaryMap<MemoryIndex, MemoryType>,
    globals: PrimaryMap<GlobalIndex, GlobalType>,
    tags: PrimaryMap<TagIndex, SignatureIndex>,
    custom_sections: IndexMap<String, CustomSectionIndex>,
    // PrimaryMap archives its Vec and a zero-sized PhantomData. Map the
    // elements of the underlying Vec without allocating another container.
    #[rkyv(with = rkyv::with::Map<crate::metadata::Payload>)]
    custom_sections_data: Vec<Bytes>,
    num_imported_functions: usize,
    num_imported_tables: usize,
    num_imported_tags: usize,
    num_imported_memories: usize,
    num_imported_globals: usize,
}

impl From<ModuleInfo> for ArchivableModuleInfo {
    fn from(it: ModuleInfo) -> Self {
        Self {
            m0_pass_param_enabled: it.m0_pass_param_enabled,
            uses_tail_call_conv: it.uses_tail_call_conv,
            compiler: it.compiler,
            name: it.name,
            hash: it.hash,
            imports: it.imports,
            exports: it.exports,
            start_function: it.start_function,
            table_initializers: it.table_initializers,
            passive_elements: it.passive_elements.into_iter().collect(),
            passive_data: it.passive_data,
            global_initializers: it.global_initializers,
            function_names: it.function_names,
            signatures: it.signatures,
            signature_hashes: it.signature_hashes,
            functions: it.functions,
            tables: it.tables,
            memories: it.memories,
            globals: it.globals,
            tags: it.tags,
            custom_sections: it.custom_sections,
            custom_sections_data: it.custom_sections_data.elems,
            num_imported_functions: it.num_imported_functions,
            num_imported_tables: it.num_imported_tables,
            num_imported_tags: it.num_imported_tags,
            num_imported_memories: it.num_imported_memories,
            num_imported_globals: it.num_imported_globals,
        }
    }
}

impl From<ArchivableModuleInfo> for ModuleInfo {
    fn from(it: ArchivableModuleInfo) -> Self {
        Self {
            m0_pass_param_enabled: it.m0_pass_param_enabled,
            uses_tail_call_conv: it.uses_tail_call_conv,
            compiler: it.compiler,
            id: Default::default(),
            name: it.name,
            hash: it.hash,
            imports: it.imports,
            exports: it.exports,
            start_function: it.start_function,
            table_initializers: it.table_initializers,
            passive_elements: it.passive_elements.into_iter().collect(),
            passive_data: it.passive_data,
            global_initializers: it.global_initializers,
            function_names: it.function_names,
            signatures: it.signatures,
            signature_hashes: it.signature_hashes,
            functions: it.functions,
            tables: it.tables,
            memories: it.memories,
            globals: it.globals,
            tags: it.tags,
            custom_sections: it.custom_sections,
            custom_sections_data: it.custom_sections_data.into_iter().collect(),
            num_imported_functions: it.num_imported_functions,
            num_imported_tables: it.num_imported_tables,
            num_imported_tags: it.num_imported_tags,
            num_imported_memories: it.num_imported_memories,
            num_imported_globals: it.num_imported_globals,
            // Not archived: `CompileModuleInfo` restores it from its data initializers.
            num_active_data_segments: 0,
        }
    }
}

impl From<&ModuleInfo> for ArchivableModuleInfo {
    fn from(it: &ModuleInfo) -> Self {
        Self::from(it.clone())
    }
}

impl Archive for ModuleInfo {
    type Archived = <ArchivableModuleInfo as Archive>::Archived;
    type Resolver = <ArchivableModuleInfo as Archive>::Resolver;

    fn resolve(&self, resolver: Self::Resolver, out: rkyv::Place<Self::Archived>) {
        ArchivableModuleInfo::from(self).resolve(resolver, out)
    }
}

impl<S: Fallible + ?Sized> RkyvSerialize<S> for ModuleInfo
where
    ArchivableModuleInfo: RkyvSerialize<S>,
{
    fn serialize(&self, serializer: &mut S) -> Result<Self::Resolver, S::Error> {
        ArchivableModuleInfo::from(self).serialize(serializer)
    }
}

impl<D: Fallible + ?Sized> RkyvDeserialize<ModuleInfo, D> for ArchivedArchivableModuleInfo
where
    Self: RkyvDeserialize<ArchivableModuleInfo, D>,
{
    fn deserialize(&self, deserializer: &mut D) -> Result<ModuleInfo, D::Error> {
        let archived = RkyvDeserialize::<ArchivableModuleInfo, D>::deserialize(self, deserializer)?;
        Ok(ModuleInfo::from(archived))
    }
}

// For test serialization correctness, everything except module id should be same
impl PartialEq for ModuleInfo {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.m0_pass_param_enabled == other.m0_pass_param_enabled
            && self.uses_tail_call_conv == other.uses_tail_call_conv
            && self.compiler == other.compiler
            && self.imports == other.imports
            && self.exports == other.exports
            && self.start_function == other.start_function
            && self.table_initializers == other.table_initializers
            && self.passive_elements == other.passive_elements
            && self.passive_data == other.passive_data
            && self.global_initializers == other.global_initializers
            && self.function_names == other.function_names
            && self.signatures == other.signatures
            && self.signature_hashes == other.signature_hashes
            && self.functions == other.functions
            && self.tables == other.tables
            && self.memories == other.memories
            && self.globals == other.globals
            && self.tags == other.tags
            && self.custom_sections == other.custom_sections
            && self.custom_sections_data == other.custom_sections_data
            && self.num_imported_functions == other.num_imported_functions
            && self.num_imported_tables == other.num_imported_tables
            && self.num_imported_tags == other.num_imported_tags
            && self.num_imported_memories == other.num_imported_memories
            && self.num_imported_globals == other.num_imported_globals
            && self.num_active_data_segments == other.num_active_data_segments
    }
}

impl Eq for ModuleInfo {}

impl ModuleInfo {
    /// Allocates the module data structures.
    pub fn new() -> Self {
        Default::default()
    }

    /// Returns the module hash if available
    pub fn hash(&self) -> Option<ModuleHash> {
        self.hash
    }

    /// Returns the module hash as String if available
    pub fn hash_string(&self) -> Option<String> {
        self.hash.map(|m| m.to_string())
    }

    /// Validates invariants for the precomputed signature hashes.
    pub fn validate_signature_hashes(&self) -> WasmResult<()> {
        // TODO: the signatures are not distinct, thus we cannot just validate signature_hashes.
        if self
            .signatures
            .iter()
            .map(|(_, signature)| signature)
            .unique()
            .map(|signature| signature.signature_hash())
            .all_unique()
        {
            Ok(())
        } else {
            Err(WasmError::Generic("signature hash collision".to_string()))
        }
    }

    /// Get the given passive element, if it exists.
    pub fn get_passive_element(&self, index: ElemIndex) -> Option<&[FunctionIndex]> {
        self.passive_elements.get(&index).map(|es| &**es)
    }

    /// Get the exported signatures of the module
    pub fn exported_signatures(&self) -> Vec<FunctionType> {
        self.exports
            .iter()
            .filter_map(|(_name, export_index)| match export_index {
                ExportIndex::Function(i) => {
                    let signature = self.functions.get(*i).unwrap();
                    let func_type = self.signatures.get(*signature).unwrap();
                    Some(func_type.clone())
                }
                _ => None,
            })
            .collect::<Vec<FunctionType>>()
    }

    /// Get the export types of the module
    pub fn exports(&'_ self) -> ExportsIterator<Box<dyn Iterator<Item = ExportType> + '_>> {
        let iter = self.exports.iter().map(move |(name, export_index)| {
            let extern_type = match export_index {
                ExportIndex::Function(i) => {
                    let signature = self.functions.get(*i).unwrap();
                    let func_type = self.signatures.get(*signature).unwrap();
                    ExternType::Function(func_type.clone())
                }
                ExportIndex::Table(i) => {
                    let table_type = self.tables.get(*i).unwrap();
                    ExternType::Table(*table_type)
                }
                ExportIndex::Memory(i) => {
                    let memory_type = self.memories.get(*i).unwrap();
                    ExternType::Memory(*memory_type)
                }
                ExportIndex::Global(i) => {
                    let global_type = self.globals.get(*i).unwrap();
                    ExternType::Global(*global_type)
                }
                ExportIndex::Tag(i) => {
                    let signature = self.tags.get(*i).unwrap();
                    let tag_type = self.signatures.get(*signature).unwrap();

                    ExternType::Tag(TagType {
                        kind: crate::types::TagKind::Exception,
                        params: tag_type.params().into(),
                    })
                }
            };
            ExportType::new(name, extern_type)
        });
        ExportsIterator::new(Box::new(iter), self.exports.len())
    }

    /// Get the import types of the module
    pub fn imports(&'_ self) -> ImportsIterator<Box<dyn Iterator<Item = ImportType> + '_>> {
        let iter =
            self.imports
                .iter()
                .map(move |(ImportKey { module, field, .. }, import_index)| {
                    let extern_type = match import_index {
                        ImportIndex::Function(i) => {
                            let signature = self.functions.get(*i).unwrap();
                            let func_type = self.signatures.get(*signature).unwrap();
                            ExternType::Function(func_type.clone())
                        }
                        ImportIndex::Table(i) => {
                            let table_type = self.tables.get(*i).unwrap();
                            ExternType::Table(*table_type)
                        }
                        ImportIndex::Memory(i) => {
                            let memory_type = self.memories.get(*i).unwrap();
                            ExternType::Memory(*memory_type)
                        }
                        ImportIndex::Global(i) => {
                            let global_type = self.globals.get(*i).unwrap();
                            ExternType::Global(*global_type)
                        }
                        ImportIndex::Tag(i) => {
                            let tag_type = self.tags.get(*i).unwrap();
                            let func_type = self.signatures.get(*tag_type).unwrap();
                            ExternType::Tag(TagType::from_fn_type(
                                crate::TagKind::Exception,
                                func_type.clone(),
                            ))
                        }
                    };
                    ImportType::new(module.clone(), field.clone(), extern_type)
                });
        ImportsIterator::new(Box::new(iter), self.imports.len())
    }

    /// Get the custom sections of the module given a `name`.
    pub fn custom_sections<'a>(
        &'a self,
        name: &'a str,
    ) -> Box<impl Iterator<Item = Box<[u8]>> + 'a> {
        Box::new(
            self.custom_sections
                .iter()
                .filter_map(move |(section_name, section_index)| {
                    if name != section_name {
                        return None;
                    }
                    Some(Box::from(
                        self.custom_sections_data[*section_index].as_ref(),
                    ))
                }),
        )
    }

    /// Convert a `LocalFunctionIndex` into a `FunctionIndex`.
    pub fn func_index(&self, local_func: LocalFunctionIndex) -> FunctionIndex {
        FunctionIndex::new(self.num_imported_functions + local_func.index())
    }

    /// Convert a `FunctionIndex` into a `LocalFunctionIndex`. Returns None if the
    /// index is an imported function.
    pub fn local_func_index(&self, func: FunctionIndex) -> Option<LocalFunctionIndex> {
        func.index()
            .checked_sub(self.num_imported_functions)
            .map(LocalFunctionIndex::new)
    }

    /// Test whether the given function index is for an imported function.
    pub fn is_imported_function(&self, index: FunctionIndex) -> bool {
        index.index() < self.num_imported_functions
    }

    /// Get number of local functions.
    pub fn local_func_count(&self) -> usize {
        self.functions.len() - self.num_imported_functions
    }

    /// Convert a `LocalTableIndex` into a `TableIndex`.
    pub fn table_index(&self, local_table: LocalTableIndex) -> TableIndex {
        TableIndex::new(self.num_imported_tables + local_table.index())
    }

    /// Convert a `TableIndex` into a `LocalTableIndex`. Returns None if the
    /// index is an imported table.
    pub fn local_table_index(&self, table: TableIndex) -> Option<LocalTableIndex> {
        table
            .index()
            .checked_sub(self.num_imported_tables)
            .map(LocalTableIndex::new)
    }

    /// Test whether the given table index is for an imported table.
    pub fn is_imported_table(&self, index: TableIndex) -> bool {
        index.index() < self.num_imported_tables
    }

    /// Convert a `LocalMemoryIndex` into a `MemoryIndex`.
    pub fn memory_index(&self, local_memory: LocalMemoryIndex) -> MemoryIndex {
        MemoryIndex::new(self.num_imported_memories + local_memory.index())
    }

    /// Convert a `MemoryIndex` into a `LocalMemoryIndex`. Returns None if the
    /// index is an imported memory.
    pub fn local_memory_index(&self, memory: MemoryIndex) -> Option<LocalMemoryIndex> {
        memory
            .index()
            .checked_sub(self.num_imported_memories)
            .map(LocalMemoryIndex::new)
    }

    /// Test whether the given memory index is for an imported memory.
    pub fn is_imported_memory(&self, index: MemoryIndex) -> bool {
        index.index() < self.num_imported_memories
    }

    /// Convert a `LocalGlobalIndex` into a `GlobalIndex`.
    pub fn global_index(&self, local_global: LocalGlobalIndex) -> GlobalIndex {
        GlobalIndex::new(self.num_imported_globals + local_global.index())
    }

    /// Convert a `GlobalIndex` into a `LocalGlobalIndex`. Returns None if the
    /// index is an imported global.
    pub fn local_global_index(&self, global: GlobalIndex) -> Option<LocalGlobalIndex> {
        global
            .index()
            .checked_sub(self.num_imported_globals)
            .map(LocalGlobalIndex::new)
    }

    /// Test whether the given global index is for an imported global.
    pub fn is_imported_global(&self, index: GlobalIndex) -> bool {
        index.index() < self.num_imported_globals
    }

    /// Get the type of a global by its index.
    pub fn global_type(&self, global_index: GlobalIndex) -> Option<GlobalType> {
        self.globals.get(global_index).copied()
    }

    /// Convert a `LocalTagIndex` into a `TagIndex`.
    pub fn tag_index(&self, local_tag: LocalTagIndex) -> TagIndex {
        TagIndex::new(self.num_imported_tags + local_tag.index())
    }

    /// Convert a `TagIndex` into a `LocalTagIndex`. Returns None if the
    /// index is an imported tag.
    pub fn local_tag_index(&self, tag: TagIndex) -> Option<LocalTagIndex> {
        tag.index()
            .checked_sub(self.num_imported_tags)
            .map(LocalTagIndex::new)
    }

    /// Test whether the given tag index is for an imported tag.
    pub fn is_imported_tag(&self, index: TagIndex) -> bool {
        index.index() < self.num_imported_tags
    }

    /// Get the Module name
    pub fn name(&self) -> String {
        match self.name {
            Some(ref name) => name.to_string(),
            None => "<module>".to_string(),
        }
    }

    /// Get the imported function types of the module.
    pub fn imported_function_types(&'_ self) -> impl Iterator<Item = FunctionType> + '_ {
        self.functions
            .values()
            .take(self.num_imported_functions)
            .map(move |sig_index| self.signatures[*sig_index].clone())
    }

    /// Borrow a nonempty name, if the function has one.
    pub fn function_name(&self, index: FunctionIndex) -> Option<&str> {
        let name = self.function_names.get(index)?;
        (!name.is_empty()).then_some(name.as_str())
    }

    /// Get the name of a function by its index.
    pub fn get_function_name(&self, func_index: FunctionIndex) -> String {
        self.function_name(func_index).map_or_else(
            || format!("function_{}", func_index.as_u32()),
            str::to_owned,
        )
    }
}

impl fmt::Display for ModuleInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}

// Code inspired from
// https://www.reddit.com/r/rust/comments/9vspv4/extending_iterators_ergonomically/

/// This iterator allows us to iterate over the exports
/// and offer nice API ergonomics over it.
pub struct ExportsIterator<I: Iterator<Item = ExportType> + Sized> {
    iter: I,
    size: usize,
}

impl<I: Iterator<Item = ExportType> + Sized> ExportsIterator<I> {
    /// Create a new `ExportsIterator` for a given iterator and size
    pub fn new(iter: I, size: usize) -> Self {
        Self { iter, size }
    }
}

impl<I: Iterator<Item = ExportType> + Sized> ExactSizeIterator for ExportsIterator<I> {
    // We can easily calculate the remaining number of iterations.
    fn len(&self) -> usize {
        self.size
    }
}

impl<I: Iterator<Item = ExportType> + Sized> ExportsIterator<I> {
    /// Get only the functions
    pub fn functions(self) -> impl Iterator<Item = ExportType<FunctionType>> + Sized {
        self.iter.filter_map(|extern_| match extern_.ty() {
            ExternType::Function(ty) => Some(ExportType::new(extern_.name(), ty.clone())),
            _ => None,
        })
    }
    /// Get only the memories
    pub fn memories(self) -> impl Iterator<Item = ExportType<MemoryType>> + Sized {
        self.iter.filter_map(|extern_| match extern_.ty() {
            ExternType::Memory(ty) => Some(ExportType::new(extern_.name(), *ty)),
            _ => None,
        })
    }
    /// Get only the tables
    pub fn tables(self) -> impl Iterator<Item = ExportType<TableType>> + Sized {
        self.iter.filter_map(|extern_| match extern_.ty() {
            ExternType::Table(ty) => Some(ExportType::new(extern_.name(), *ty)),
            _ => None,
        })
    }
    /// Get only the globals
    pub fn globals(self) -> impl Iterator<Item = ExportType<GlobalType>> + Sized {
        self.iter.filter_map(|extern_| match extern_.ty() {
            ExternType::Global(ty) => Some(ExportType::new(extern_.name(), *ty)),
            _ => None,
        })
    }
    /// Get only the tags
    pub fn tags(self) -> impl Iterator<Item = ExportType<TagType>> + Sized {
        self.iter.filter_map(|extern_| match extern_.ty() {
            ExternType::Tag(ty) => Some(ExportType::new(extern_.name(), ty.clone())),
            _ => None,
        })
    }
}

impl<I: Iterator<Item = ExportType> + Sized> Iterator for ExportsIterator<I> {
    type Item = ExportType;
    fn next(&mut self) -> Option<Self::Item> {
        self.iter.next()
    }
}

/// This iterator allows us to iterate over the imports
/// and offer nice API ergonomics over it.
pub struct ImportsIterator<I: Iterator<Item = ImportType> + Sized> {
    iter: I,
    size: usize,
}

impl<I: Iterator<Item = ImportType> + Sized> ImportsIterator<I> {
    /// Create a new `ImportsIterator` for a given iterator and size
    pub fn new(iter: I, size: usize) -> Self {
        Self { iter, size }
    }
}

impl<I: Iterator<Item = ImportType> + Sized> ExactSizeIterator for ImportsIterator<I> {
    // We can easily calculate the remaining number of iterations.
    fn len(&self) -> usize {
        self.size
    }
}

impl<I: Iterator<Item = ImportType> + Sized> ImportsIterator<I> {
    /// Get only the functions
    pub fn functions(self) -> impl Iterator<Item = ImportType<FunctionType>> + Sized {
        self.filter_map_type(|ty| match ty {
            ExternType::Function(ty) => Some(ty),
            _ => None,
        })
    }
    /// Get only the memories
    pub fn memories(self) -> impl Iterator<Item = ImportType<MemoryType>> + Sized {
        self.filter_map_type(|ty| match ty {
            ExternType::Memory(ty) => Some(ty),
            _ => None,
        })
    }
    /// Get only the tables
    pub fn tables(self) -> impl Iterator<Item = ImportType<TableType>> + Sized {
        self.filter_map_type(|ty| match ty {
            ExternType::Table(ty) => Some(ty),
            _ => None,
        })
    }
    /// Get only the globals
    pub fn globals(self) -> impl Iterator<Item = ImportType<GlobalType>> + Sized {
        self.filter_map_type(|ty| match ty {
            ExternType::Global(ty) => Some(ty),
            _ => None,
        })
    }
    /// Get only the tags
    pub fn tags(self) -> impl Iterator<Item = ImportType<TagType>> + Sized {
        self.filter_map_type(|ty| match ty {
            ExternType::Tag(ty) => Some(ty),
            _ => None,
        })
    }

    fn filter_map_type<T>(
        self,
        mut f: impl FnMut(ExternType) -> Option<T>,
    ) -> impl Iterator<Item = ImportType<T>> {
        self.iter.filter_map(move |import| {
            let (module, name, ty) = import.into_parts();
            f(ty).map(|ty| ImportType::new(module, name, ty))
        })
    }
}

impl<I: Iterator<Item = ImportType> + Sized> Iterator for ImportsIterator<I> {
    type Item = ImportType;
    fn next(&mut self) -> Option<Self::Item> {
        self.iter.next()
    }
}

#[cfg(all(test, feature = "artifact-size"))]
mod memory_usage_tests {
    use super::*;

    /// Short function names, which loupe sizes below a `String`'s inline size, are counted
    /// rather than underflowing the module's size.
    #[test]
    fn module_info_counts_short_function_names() {
        let mut info = ModuleInfo::new();
        let empty = loupe::size_of_val(&info);
        for (index, name) in ["a", "main", "_start"].into_iter().enumerate() {
            info.function_names[FunctionIndex::new(index)] = name.to_owned();
        }
        let size = loupe::size_of_val(&info);
        assert!(size >= empty + "a".len() + "main".len() + "_start".len());
    }
}

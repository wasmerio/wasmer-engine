//! Define `Artifact`, based on `ArtifactBuild`
//! to allow compiling and instantiating to be done as separate steps.

use std::{
    fs::File,
    io::BufReader,
    mem::size_of,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
};

#[cfg(feature = "compiler")]
use crate::ModuleEnvironment;
use crate::{
    ArtifactBuild, ArtifactCreate, Engine, EngineInner, Features, FunctionExtent,
    InstantiationError, LinkError, Tunables, WASMER_TRAP_FUNCTION_OFFSETS_SECTION_NAME,
    WASMER_TRAPS_SECTION_NAME,
    engine::{resolver::resolve_tags, trap::register_frame_info_source},
    get_object_for_target, resolve_imports,
    types::module::CompileModuleInfo,
};
use itertools::Itertools;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(feature = "compiler")]
use wasmer_types::CompilationProgressCallback;

use enumset::EnumSet;
use object::{Object as _, ObjectSection as _, ReadCache, ReadRef};
use shared_buffer::OwnedBuffer;

use crate::engine::mapped_binary::{DebugInfoSource, MemoryMappedBinary};

use wasmer_types::{
    CompileError, DeserializeError, FunctionIndex, LocalFunctionIndex, MemoryIndex, ModuleInfo,
    SerializeError, SignatureIndex, TableIndex, TrapCode, TrapInformation,
    entity::{BoxedSlice, EntityRef, PrimaryMap},
    target::{CpuFeature, Target},
};

use wasmer_types::VMOffsets;
use wasmer_vm::{
    FunctionBodyPtr, InstanceAllocator, MemoryStyle, StoreObjects, TableStyle, TrapHandlerFn,
    VMConfig, VMExtern, VMInstance, VMSignatureHash, VMTrampoline,
};

#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
pub struct AllocatedArtifact {
    /// The mapped native image, with its unwind and frame-info registrations.
    /// Every pointer below points into it. Stores that instantiate the
    /// artifact hold a clone (see `StoreObjects::keep_alive`).
    #[cfg_attr(feature = "artifact-size", loupe(skip))]
    code: Arc<MemoryMappedBinary>,
    finished_functions: BoxedSlice<LocalFunctionIndex, FunctionBodyPtr>,

    #[cfg_attr(feature = "artifact-size", loupe(skip))]
    finished_function_call_trampolines: BoxedSlice<SignatureIndex, VMTrampoline>,
    finished_dynamic_function_trampolines: BoxedSlice<FunctionIndex, FunctionBodyPtr>,
    signatures: BoxedSlice<SignatureIndex, VMSignatureHash>,
    finished_function_lengths: BoxedSlice<LocalFunctionIndex, usize>,

    /// Precomputed `VMOffsets` for this artifact's module, cloned by
    /// `Artifact::instantiate` instead of recomputing on every call.
    ///
    /// Safe to cache because `VMOffsets::try_new(pointer_size, module_info)`
    /// is deterministic, `module_info` is immutable after compile, and the
    /// host's pointer size is a runtime constant.
    ///
    /// Built once during native ELF allocation; `VMOffsets::try_new` was ~9% of
    /// `Instance::new` time on profile traces of a per-request wasm
    /// host calling `Module::instantiate` in a tight loop.
    #[cfg_attr(feature = "artifact-size", loupe(skip))]
    vm_offsets: VMOffsets,
}

impl AllocatedArtifact {
    fn function_extents(&self) -> PrimaryMap<LocalFunctionIndex, FunctionExtent> {
        assert_eq!(
            self.finished_functions.len(),
            self.finished_function_lengths.len(),
            "finished_functions and finished_function_lengths must have equal length"
        );
        self.finished_functions
            .iter()
            .map(|(index, &ptr)| {
                let length = self.finished_function_lengths[index];
                FunctionExtent { ptr, length }
            })
            .collect()
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
#[repr(transparent)]
/// A unique identifier for an Artifact.
pub struct ArtifactId {
    id: usize,
}

impl ArtifactId {
    /// Format this identifier as a string.
    pub fn id(&self) -> String {
        format!("{}", self.id)
    }
}

impl Clone for ArtifactId {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Default for ArtifactId {
    fn default() -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        Self {
            id: NEXT_ID.fetch_add(1, SeqCst),
        }
    }
}

/// A compiled wasm module, ready to be instantiated.
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
pub struct Artifact {
    id: ArtifactId,
    artifact: ArtifactBuild,
    #[cfg_attr(feature = "artifact-size", loupe(skip))]
    module_file: Option<PathBuf>,
    // The artifact will only be allocated in memory in case we can execute it
    // (that means, if the target != host then this will be None).
    allocated: Option<AllocatedArtifact>,
}

impl Artifact {
    /// Compile a data buffer into a `ArtifactBuild`, which may then be instantiated.
    #[cfg(feature = "compiler")]
    pub fn new(
        engine: &Engine,
        data: &[u8],
        tunables: &dyn Tunables,
        progress_callback: Option<CompilationProgressCallback>,
    ) -> Result<Self, CompileError> {
        let environ = ModuleEnvironment::new();
        let translation = environ.translate(data).map_err(CompileError::Wasm)?;
        let module = translation.module;
        let memory_styles: PrimaryMap<MemoryIndex, MemoryStyle> = module
            .memories
            .values()
            .map(|memory_type| tunables.memory_style(memory_type))
            .collect();
        let table_styles: PrimaryMap<TableIndex, TableStyle> = module
            .tables
            .values()
            .map(|table_type| tunables.table_style(table_type))
            .collect();

        // The engine is only locked to publish the result, so that it can be
        // used, for example to instantiate other modules, during the compile.
        let artifact = ArtifactBuild::compile(
            &engine.compiler(),
            data,
            engine.target(),
            memory_styles,
            table_styles,
            progress_callback.as_ref(),
        )?;

        let mut inner_engine = engine.inner_mut();
        Self::from_parts_with_module_file(&mut inner_engine, artifact, engine.target(), None)
            .map_err(|e| match e {
                DeserializeError::Compiler(c) => c,
                DeserializeError::Generic(c) => CompileError::Resource(c),
                other => CompileError::Codegen(other.to_string()),
            })
    }

    /// This indicates if the Artifact is allocated and can be run by the current
    /// host. In case it can't be run (for example, if the artifact is cross compiled to
    /// other architecture), it will return false.
    pub fn allocated(&self) -> bool {
        self.allocated.is_some()
    }

    /// The size in bytes of this artifact's native image: the length of what
    /// [`ArtifactCreate::serialize`] returns, without making that copy.
    ///
    /// For an artifact that was loaded from a file, this is the length of the
    /// file.
    pub fn size(&self) -> Result<usize, SerializeError> {
        if let Some(module_file) = &self.module_file {
            let length = std::fs::metadata(module_file)
                .map_err(|e| {
                    SerializeError::Generic(format!("Failed to read Artifact file size: {e}"))
                })?
                .len();
            return usize::try_from(length).map_err(|e| SerializeError::Generic(e.to_string()));
        }
        self.artifact.size()
    }

    /// A unique identifier for this object.
    ///
    /// This exists to allow us to compare two Artifacts for equality. Otherwise,
    /// comparing two trait objects unsafely relies on implementation details
    /// of trait representation.
    pub fn id(&self) -> &ArtifactId {
        &self.id
    }

    /// Compile a data buffer into a `ArtifactBuild`, which may then be instantiated.
    #[cfg(not(feature = "compiler"))]
    pub fn new(_engine: &Engine, _data: &[u8]) -> Result<Self, CompileError> {
        Err(CompileError::Codegen(
            "Compilation is not enabled in the engine".to_string(),
        ))
    }

    /// Load a native artifact directly from a file-backed memory map.
    ///
    /// Like [`Self::deserialize`], this entrypoint only accepts ELF or Mach-O artifacts.
    ///
    /// # Safety
    /// This function loads executable code into memory. The file must be trusted
    /// and must stay unchanged while the artifact, any store that instantiated
    /// it, or any clones of its file-backed metadata remain alive.
    pub unsafe fn deserialize_file(
        engine: &Engine,
        path: impl AsRef<Path>,
    ) -> Result<Self, DeserializeError> {
        let path = path.as_ref().to_path_buf();
        let compile_info = {
            let file = File::open(&path)?;
            // SAFETY: the caller guarantees the file is not modified while in use.
            let mmap = unsafe { memmap2::Mmap::map(&file)? };
            let bytes = bytes::Bytes::from_owner(mmap);
            let metadata = Self::compile_info_section(&bytes)?;
            CompileModuleInfo::deserialize_mapped(bytes.slice_ref(metadata))?
        };

        // A Wasm start function can run memory.init during Instance::new. Fault
        // in the source pages once, before taking the engine lock, without
        // copying the segments or touching passive data in modules without start.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if compile_info.module.start_function.is_some()
            && !compile_info.module.passive_data.is_empty()
        {
            let page_size = region::page::size();
            for data in compile_info.module.passive_data.values() {
                for byte in page_samples(data, page_size) {
                    // SAFETY: each byte is in the validated, live mapping. Volatile
                    // keeps the read even though we do not use its value.
                    unsafe { std::ptr::read_volatile(byte) };
                }
            }
        }

        let artifact = ArtifactBuild {
            compilation: Vec::new(),
            compile_info,
        };
        let mut inner_engine = engine.inner_mut();
        Self::from_parts_with_module_file(&mut inner_engine, artifact, engine.target(), Some(path))
    }

    fn compile_info_section(bytes: &[u8]) -> Result<&[u8], DeserializeError> {
        if !ArtifactBuild::is_deserializable(bytes) {
            return Err(DeserializeError::Incompatible(
                "The provided bytes are not a native Wasmer ELF or Mach-O artifact".to_string(),
            ));
        }

        let image = object::File::parse(bytes)
            .map_err(|e| DeserializeError::CorruptedBinary(format!("cannot parse image: {e}")))?;
        Self::check_native_image(&image)?;

        let module_info = image
            .section_by_name_bytes(crate::WASMER_MODULE_INFO_SECTION_NAME)
            .ok_or_else(|| {
                DeserializeError::CorruptedBinary("missing ModuleInfo section".to_string())
            })?
            .data()
            .map_err(|e| {
                DeserializeError::CorruptedBinary(format!(
                    "cannot load ModuleInfo section data: {e}"
                ))
            })?;
        Ok(module_info)
    }

    fn check_native_image<'a, R: ReadRef<'a>>(
        image: &object::File<'a, R>,
    ) -> Result<(), DeserializeError> {
        let host = get_object_for_target(&target_lexicon::Triple::host())
            .map_err(|e| DeserializeError::Incompatible(format!("unsupported host target: {e}")))?;
        if image.format() != host.format() {
            return Err(DeserializeError::Incompatible(format!(
                "native artifact format {:?} does not match host format {:?}",
                image.format(),
                host.format()
            )));
        }
        if image.architecture() != host.architecture() {
            return Err(DeserializeError::Incompatible(format!(
                "native artifact architecture {:?} does not match host architecture {:?}",
                image.architecture(),
                host.architecture()
            )));
        }
        Self::check_artifact_version(image)
    }

    /// Check that the artifact was built for the ABI of this runtime: an
    /// artifact without a version predates the check, and is rejected too.
    fn check_artifact_version<'a, R: ReadRef<'a>>(
        image: &object::File<'a, R>,
    ) -> Result<(), DeserializeError> {
        let version = image
            .section_by_name_bytes(crate::WASMER_ARTIFACT_VERSION_SECTION_NAME)
            .and_then(|section| section.data().ok())
            .and_then(|data| data.get(..4)?.try_into().ok())
            .map(u32::from_le_bytes);
        match version {
            Some(wasmer_types::ARTIFACT_VERSION) => Ok(()),
            Some(version) => Err(DeserializeError::Incompatible(format!(
                "the artifact has version {version}, but this runtime expects version {}; \
                 recompile the module",
                wasmer_types::ARTIFACT_VERSION
            ))),
            None => Err(DeserializeError::Incompatible(format!(
                "the artifact has no version, but this runtime expects version {}; \
                 recompile the module",
                wasmer_types::ARTIFACT_VERSION
            ))),
        }
    }

    /// Deserialize a native ELF or Mach-O artifact.
    ///
    /// # Safety
    /// This function loads executable code into memory.
    /// You must trust the loaded bytes to be valid for the chosen engine and
    /// for the host CPU architecture.
    /// The artifact layout is validated before loading.
    pub unsafe fn deserialize(
        engine: &Engine,
        bytes: OwnedBuffer,
    ) -> Result<Self, DeserializeError> {
        let bytes = bytes.as_ref();
        let compile_info = CompileModuleInfo::deserialize(Self::compile_info_section(bytes)?)?;
        let artifact = ArtifactBuild {
            compilation: bytes.to_vec(),
            compile_info,
        };
        let mut inner_engine = engine.inner_mut();
        Self::from_parts(&mut inner_engine, artifact, engine.target())
    }

    /// Deserialize a serialized artifact.
    ///
    /// NOTE: You should prefer [`Self::deserialize`].
    ///
    /// # Safety
    /// See [`Self::deserialize`].
    /// This is equivalent to [`Self::deserialize`] for native artifacts.
    pub unsafe fn deserialize_unchecked(
        engine: &Engine,
        bytes: OwnedBuffer,
    ) -> Result<Self, DeserializeError> {
        unsafe { Self::deserialize(engine, bytes) }
    }

    /// Construct a `ArtifactBuild` from component parts.
    pub fn from_parts(
        engine_inner: &mut EngineInner,
        artifact: ArtifactBuild,
        target: &Target,
    ) -> Result<Self, DeserializeError> {
        Self::from_parts_with_module_file(engine_inner, artifact, target, None)
    }

    fn from_parts_with_module_file(
        engine_inner: &mut EngineInner,
        artifact: ArtifactBuild,
        target: &Target,
        module_file: Option<PathBuf>,
    ) -> Result<Self, DeserializeError> {
        if !target.is_native() {
            return Ok(Self {
                id: Default::default(),
                artifact,
                module_file,
                allocated: None,
            });
        } else {
            // check if cpu features are compatible before anything else
            let cpu_features = artifact.cpu_features();
            if !target.cpu_features().is_superset(cpu_features) {
                return Err(DeserializeError::Incompatible(format!(
                    "Some CPU Features needed for the artifact are missing: {:?}",
                    cpu_features.difference(*target.cpu_features())
                )));
            }
        }
        let module_info = artifact.create_module_info();

        let elf_file_data = artifact.compilation.as_slice();
        let allocated = if let Some(module_file) = module_file.as_ref() {
            Self::allocate_elf_artifact_from_path(engine_inner, module_info, module_file)?
        } else {
            Self::allocate_elf_artifact(engine_inner, module_info, elf_file_data)?
        };

        Ok(Self {
            id: Default::default(),
            artifact,
            module_file,
            allocated: Some(allocated),
        })
    }

    /// Build an [`AllocatedArtifact`] from a compiled native ELF image.
    ///
    /// Note that, unlike [`Self::allocate_elf_artifact_from_path`], no debugger
    /// command file is registered here: the image only exists in memory, so
    /// there is no path a debugger could load symbols from.
    fn allocate_elf_artifact(
        engine_inner: &mut EngineInner,
        module_info: Arc<ModuleInfo>,
        elf_file_data: &[u8],
    ) -> Result<AllocatedArtifact, DeserializeError> {
        let image = object::File::parse(elf_file_data)
            .map_err(|e| DeserializeError::CorruptedBinary(format!("cannot parse image: {e}")))?;
        let code = MemoryMappedBinary::try_from_bytes(&image, elf_file_data)
            .map_err(CompileError::Resource)?;
        Self::allocate_elf_artifact_from_image(
            engine_inner,
            module_info,
            &image,
            code,
            DebugInfoSource::Bytes(Arc::from(elf_file_data)),
        )
    }

    #[cfg(unix)]
    fn allocate_elf_artifact_from_path(
        engine_inner: &mut EngineInner,
        module_info: Arc<ModuleInfo>,
        path: &Path,
    ) -> Result<AllocatedArtifact, DeserializeError> {
        use std::sync::Mutex;

        let file = File::open(path)?;
        let fd = file.as_raw_fd();
        let debug_file = file.try_clone()?;

        // Mach-O needs the full loadable segments for MAP_JIT. Borrow their
        // bytes from the file mapping instead of buffering them in ReadCache.
        #[cfg(target_os = "macos")]
        // SAFETY: deserialize_file requires the artifact to remain unchanged.
        let mapping = unsafe { memmap2::Mmap::map(&file)? };
        #[cfg(target_os = "macos")]
        let source = &mapping[..];
        #[cfg(not(target_os = "macos"))]
        let source = &ReadCache::new(BufReader::new(file));

        let image = object::File::parse(source)
            .map_err(|e| DeserializeError::CorruptedBinary(format!("cannot parse image: {e}")))?;
        if !matches!(
            image.format(),
            object::BinaryFormat::Elf | object::BinaryFormat::MachO
        ) {
            return Err(DeserializeError::Incompatible(
                "file-backed Artifact is not ELF or Mach-O".to_string(),
            ));
        }
        let code = MemoryMappedBinary::try_from_file(&image, fd).map_err(CompileError::Resource)?;
        #[cfg(feature = "compiler")]
        if let Some(debugger) = engine_inner.debugger() {
            engine_inner.register_debugger(path, code.base(), debugger)?;
        }
        Self::allocate_elf_artifact_from_image(
            engine_inner,
            module_info,
            &image,
            code,
            DebugInfoSource::File(Arc::new(Mutex::new(debug_file))),
        )
    }

    #[cfg(not(unix))]
    fn allocate_elf_artifact_from_path(
        _engine_inner: &mut EngineInner,
        _module_info: Arc<ModuleInfo>,
        _path: &Path,
    ) -> Result<AllocatedArtifact, DeserializeError> {
        Err(DeserializeError::Incompatible(
            "file-backed ELF artifacts are only supported on Unix".to_string(),
        ))
    }

    fn allocate_elf_artifact_from_image<'a, R: object::ReadRef<'a>>(
        engine_inner: &mut EngineInner,
        module_info: Arc<ModuleInfo>,
        image: &object::File<'a, R>,
        mut code: MemoryMappedBinary,
        debug_info: DebugInfoSource,
    ) -> Result<AllocatedArtifact, DeserializeError> {
        const FN_OFFSET_SIZE: usize = std::mem::size_of::<usize>();
        let base = code.base();
        let map_size = code.size();
        let is_macho = image.format() == object::BinaryFormat::MachO;

        let mut function_offsets = None;
        for section in image.sections() {
            let Ok(section_name) = section.name_bytes() else {
                continue;
            };
            match section_name {
                crate::WASMER_FUNCTION_OFFSETS_SECTION_NAME => {
                    let data = section.data().map_err(|e| {
                        DeserializeError::CorruptedBinary(format!(
                            "cannot load image section data: {e}"
                        ))
                    })?;

                    function_offsets = Some(if is_macho {
                        let invalid_offset = || {
                            DeserializeError::CorruptedBinary(
                                "Function offset points outside the mapped image".to_string(),
                            )
                        };
                        data.as_chunks::<FN_OFFSET_SIZE>()
                            .0
                            .iter()
                            .map(|&chunk| {
                                section_relative_address(section.address(), chunk)
                                    .filter(|&address| address < map_size)
                                    .ok_or_else(invalid_offset)
                            })
                            .collect::<Result<Vec<_>, _>>()?
                    } else {
                        data.as_chunks::<FN_OFFSET_SIZE>()
                            .0
                            .iter()
                            .map(|chunk| usize::from_le_bytes(*chunk))
                            .collect_vec()
                    });
                }
                crate::ELF_EH_FRAME_SECTION_NAME | crate::MACHO_EH_FRAME_SECTION_NAME => {
                    code.publish_eh_frame_section(section.address(), section.size())
                        .map_err(|e| {
                            CompileError::Resource(format!(
                                "Error while publishing the unwind code: {e}"
                            ))
                        })?;
                }
                _ => {}
            }
        }

        let Some(function_offsets) = function_offsets else {
            return Err(DeserializeError::CorruptedBinary(
                "missing function offset section in the image".to_string(),
            ));
        };

        let local_function_count = module_info.local_func_count();
        let corrupted_offsets = || {
            DeserializeError::CorruptedBinary(format!(
                "corrupted {} section",
                String::from_utf8_lossy(crate::WASMER_FUNCTION_OFFSETS_SECTION_NAME)
            ))
        };
        let signature_count = module_info.signatures.len();
        let dynamic_trampoline_count = module_info.imported_function_types().count();
        let expected_offset_count = local_function_count
            .checked_add(signature_count)
            .and_then(|count| count.checked_add(dynamic_trampoline_count))
            .ok_or_else(corrupted_offsets)?;
        if function_offsets.len() != expected_offset_count {
            return Err(corrupted_offsets());
        }

        let (local_fn_offsets, rest) = function_offsets.split_at(local_function_count);
        let (trampoline_offsets, dynamic_trampoline_offsets) = rest.split_at(signature_count);

        // Right now, we calculate function sizes as the difference from the next function.
        let local_fn_sizes = function_offsets
            .iter()
            .skip(1)
            .take(local_function_count)
            .zip(function_offsets.iter())
            .map(|(f1, f0)| f1.checked_sub(*f0).ok_or_else(corrupted_offsets))
            .collect::<Result<Vec<_>, _>>()?;

        let signatures = {
            let signature_registry = engine_inner.signatures();
            module_info
                .signatures
                .values()
                .zip(module_info.signature_hashes.values())
                .map(|(sig, sig_hash)| signature_registry.register(sig, *sig_hash))
                .collect::<PrimaryMap<_, _>>()
                .into_boxed_slice()
        };

        let finished_functions = local_fn_offsets
            .iter()
            .map(|&offset| FunctionBodyPtr(unsafe { base.add(offset) as _ }))
            .collect::<PrimaryMap<LocalFunctionIndex, _>>();

        let finished_function_extents = finished_functions
            .values()
            .zip(local_fn_sizes.iter())
            .map(|(&ptr, &length)| FunctionExtent { ptr, length })
            .collect::<PrimaryMap<LocalFunctionIndex, _>>();
        #[cfg(all(not(target_arch = "wasm32"), feature = "compiler"))]
        engine_inner.register_perfmap(&finished_function_extents, &module_info)?;
        let finished_function_call_trampolines = trampoline_offsets
            .iter()
            .map(|&offset| unsafe {
                std::mem::transmute::<*mut std::ffi::c_void, VMTrampoline>(base.add(offset))
            })
            .collect::<PrimaryMap<SignatureIndex, _>>()
            .into_boxed_slice();
        let finished_dynamic_function_trampolines = dynamic_trampoline_offsets
            .iter()
            .map(|&offset| FunctionBodyPtr(unsafe { base.add(offset) as _ }))
            .collect::<PrimaryMap<FunctionIndex, _>>()
            .into_boxed_slice();
        let finished_function_lengths =
            PrimaryMap::<LocalFunctionIndex, _>::from_iter(local_fn_sizes).into_boxed_slice();

        let vm_offsets = VMOffsets::try_new(std::mem::size_of::<usize>() as u8, &module_info)
            .map_err(DeserializeError::Generic)?;

        // Register the frame info while the mapping is still exclusively
        // owned: it is dropped with the mapping, before the code is unmapped.
        if let Some(registration) = register_frame_info_source(
            module_info,
            &finished_function_extents.into_boxed_slice(),
            base as usize,
            Some(debug_info),
        ) {
            code.register_frame_info(registration);
        }

        Ok(AllocatedArtifact {
            code: Arc::new(code),
            finished_functions: finished_functions.into_boxed_slice(),
            finished_function_call_trampolines,
            finished_dynamic_function_trampolines,
            signatures,
            finished_function_lengths,
            vm_offsets,
        })
    }

    /// Check if the provided bytes look like a serialized `ArtifactBuild`.
    pub fn is_deserializable(bytes: &[u8]) -> bool {
        ArtifactBuild::is_deserializable(bytes)
    }
}

impl PartialEq for Artifact {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for Artifact {}

impl std::fmt::Debug for Artifact {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Artifact")
            .field("artifact_id", &self.id)
            .field("module_info", &self.module_info())
            .finish()
    }
}

impl<'a> ArtifactCreate<'a> for Artifact {
    type OwnedDataInitializer = <ArtifactBuild as ArtifactCreate<'a>>::OwnedDataInitializer;
    type OwnedDataInitializerIterator =
        <ArtifactBuild as ArtifactCreate<'a>>::OwnedDataInitializerIterator;

    fn create_module_info(&self) -> Arc<ModuleInfo> {
        self.artifact.create_module_info()
    }

    fn module_info(&self) -> &ModuleInfo {
        self.artifact.module_info()
    }

    fn features(&self) -> &Features {
        self.artifact.features()
    }

    fn cpu_features(&self) -> EnumSet<CpuFeature> {
        self.artifact.cpu_features()
    }

    fn data_initializers(&'a self) -> Self::OwnedDataInitializerIterator {
        self.artifact.data_initializers()
    }

    fn memory_styles(&self) -> &PrimaryMap<MemoryIndex, MemoryStyle> {
        self.artifact.memory_styles()
    }

    fn table_styles(&self) -> &PrimaryMap<TableIndex, TableStyle> {
        self.artifact.table_styles()
    }

    fn serialize(&self) -> Result<Vec<u8>, SerializeError> {
        if let Some(module_file) = &self.module_file {
            return std::fs::read(module_file).map_err(|e| {
                SerializeError::Generic(format!("Failed to serialize Artifact file: {e}"))
            });
        }
        self.artifact.serialize()
    }
}

impl Artifact {
    /// Returns the functions allocated in memory or this `Artifact`
    /// ready to be run.
    ///
    /// Like every pointer this artifact hands out, they point into its code,
    /// which is unmapped once the artifact and all the stores that
    /// instantiated it ([`Self::instantiate`]) are gone.
    pub fn finished_functions(&self) -> &BoxedSlice<LocalFunctionIndex, FunctionBodyPtr> {
        &self
            .allocated
            .as_ref()
            .expect("It must be allocated")
            .finished_functions
    }

    /// Returns the start address and byte length of each locally-defined
    /// function body in this artifact.
    ///
    /// Returns `None` for cross-compiled artifacts (where the artifact has not
    /// been allocated into the host process).
    ///
    /// The addresses are only valid while the code is mapped: see
    /// [`Self::finished_functions`].
    ///
    /// # Security
    ///
    /// The returned addresses are host-process pointers. They are not stable
    /// across runs and must not be forwarded to untrusted parties, as they
    /// reveal ASLR layout information.
    pub fn finished_function_extents(&self) -> Option<Vec<(LocalFunctionIndex, FunctionExtent)>> {
        let allocated = self.allocated.as_ref()?;
        Some(allocated.function_extents().into_iter().collect())
    }

    /// Return the maximum stack size used for each function (available only for the Singlepass compiler).
    pub fn finished_functions_max_stack_usage(
        &self,
    ) -> Option<Vec<(LocalFunctionIndex, Option<usize>)>> {
        let allocated = self.allocated.as_ref()?;
        let stack_usage = self.artifact.get_function_max_stack_usage();
        Some(
            allocated
                .finished_functions
                .iter()
                .map(|(index, _)| {
                    let usage = stack_usage
                        .and_then(|usage| usage.get(index))
                        .copied()
                        .flatten();
                    (index, usage)
                })
                .collect(),
        )
    }

    /// Returns the function call trampolines allocated in memory of this
    /// `Artifact`, ready to be run, for as long as its code is mapped: see
    /// [`Self::finished_functions`].
    pub fn finished_function_call_trampolines(&self) -> &BoxedSlice<SignatureIndex, VMTrampoline> {
        &self
            .allocated
            .as_ref()
            .expect("It must be allocated")
            .finished_function_call_trampolines
    }

    /// Returns the dynamic function trampolines allocated in memory
    /// of this `Artifact`, ready to be run, for as long as its code is
    /// mapped: see [`Self::finished_functions`].
    pub fn finished_dynamic_function_trampolines(
        &self,
    ) -> &BoxedSlice<FunctionIndex, FunctionBodyPtr> {
        &self
            .allocated
            .as_ref()
            .expect("It must be allocated")
            .finished_dynamic_function_trampolines
    }

    /// Returns the associated VM signatures for this `Artifact`.
    pub fn signatures(&self) -> &BoxedSlice<SignatureIndex, VMSignatureHash> {
        &self
            .allocated
            .as_ref()
            .expect("It must be allocated")
            .signatures
    }

    /// Do preinstantiation logic that is executed before instantiating
    #[allow(clippy::result_large_err)]
    pub fn preinstantiate(&self) -> Result<(), InstantiationError> {
        Ok(())
    }

    /// Crate an `Instance` from this `Artifact`.
    ///
    /// # Safety
    ///
    /// See [`VMInstance::new`].
    #[allow(clippy::result_large_err)]
    pub unsafe fn instantiate(
        &self,
        tunables: &dyn Tunables,
        imports: &[VMExtern],
        context: &mut StoreObjects,
    ) -> Result<VMInstance, InstantiationError> {
        unsafe {
            // Validate the CPU features this module was compiled with against the
            // host CPU features.
            let host_cpu_features = CpuFeature::for_host();
            if !host_cpu_features.is_superset(self.cpu_features()) {
                return Err(InstantiationError::CpuFeature(format!(
                    "{:?}",
                    self.cpu_features().difference(host_cpu_features)
                )));
            }

            // Checked before the store keeps anything of this module.
            if let Some(module) = self.artifact.compile_info.module.compiler {
                context
                    .use_compiler(module)
                    .map_err(|store| InstantiationError::DifferentCompilers { store, module })?;
            }

            self.preinstantiate()?;

            // Allocate the poll page before creating store objects backed by VMContext.
            let interrupt_page = context
                .interrupt_page_addr(self.artifact.compile_info.host_interrupts)
                .map_err(|err| {
                    InstantiationError::Link(LinkError::Resource(format!(
                        "Failed to allocate interrupt page: {err}"
                    )))
                })?;

            let allocated = self
                .allocated
                .as_ref()
                .expect("Artifact::instantiate called on a non-host artifact");

            // The store keeps the code alive for everything of it that points
            // into it: the instance, and the functions and tables that receive
            // its functions and trampolines. `resolve_imports` already writes
            // dynamic-function trampolines into host functions of the store,
            // which a later import can still fail after, so the code is kept
            // before resolving anything. A failed instantiation keeps it for
            // the life of the store, like the memories, tables and globals it
            // may already have created there.
            context.keep_alive(allocated.code.clone());

            let module = self.create_module_info();

            let tags = resolve_tags(&module, imports, context).map_err(InstantiationError::Link)?;

            let imports = resolve_imports(
                &module,
                imports,
                context,
                self.finished_dynamic_function_trampolines(),
                self.memory_styles(),
                self.table_styles(),
            )
            .map_err(InstantiationError::Link)?;

            // Get pointers to where metadata about local memories should live in VM memory.
            // Get pointers to where metadata about local tables should live in VM memory.

            let cached_offsets = allocated.vm_offsets.clone();

            let (
                allocator,
                memory_definition_locations,
                table_definition_locations,
                global_definition_locations,
            ) = InstanceAllocator::new_with_offsets(cached_offsets, &module);
            let finished_memories = tunables
                .create_memories(
                    context,
                    &module,
                    self.memory_styles(),
                    &memory_definition_locations,
                )
                .map_err(InstantiationError::Link)?
                .into_boxed_slice();
            // The local tables of the module are charged to the store, which
            // all the tables in it, local, imported or of the host, share.
            let initial_table_elements = module
                .tables
                .values()
                .skip(module.num_imported_tables)
                .fold(0u32, |total, ty| total.saturating_add(ty.minimum()));
            context
                .reserve_table_elements(initial_table_elements)
                .map_err(|e| InstantiationError::Link(LinkError::Resource(e)))?;
            let finished_tables = tunables
                .create_tables(
                    context,
                    &module,
                    self.table_styles(),
                    &table_definition_locations,
                )
                .map_err(InstantiationError::Link)?
                .into_boxed_slice();
            let finished_globals = tunables
                .create_globals(context, &module, &global_definition_locations)
                .map_err(InstantiationError::Link)?
                .into_boxed_slice();
            let handle = VMInstance::new(
                allocator,
                module,
                context,
                interrupt_page,
                self.finished_functions().clone(),
                self.finished_function_call_trampolines().clone(),
                finished_memories,
                finished_tables,
                finished_globals,
                tags,
                imports,
                self.signatures().clone(),
            )
            .map_err(InstantiationError::Start)?;
            Ok(handle)
        }
    }

    /// Finishes the instantiation of a just created `VMInstance`.
    ///
    /// # Safety
    ///
    /// See [`VMInstance::finish_instantiation`].
    #[allow(clippy::result_large_err)]
    pub unsafe fn finish_instantiation(
        &self,
        config: &VMConfig,
        trap_handler: Option<*const TrapHandlerFn<'static>>,
        handle: &mut VMInstance,
    ) -> Result<(), InstantiationError> {
        unsafe {
            let data = &self.artifact.compile_info.data_initializers;
            match data.archived() {
                Some(segments) => handle.finish_instantiation(config, trap_handler, segments),
                None => handle.finish_instantiation(config, trap_handler, data.iter()),
            }
            .map_err(InstantiationError::Start)
        }
    }
}

fn section_relative_address(address: u64, offset: [u8; size_of::<usize>()]) -> Option<usize> {
    usize::try_from(address)
        .ok()?
        .checked_add_signed(isize::from_le_bytes(offset))
}

/// On-demand reader of per-function trap information from a native artifact.
///
/// Trap lookups only happen when a trap fires, so the trap sections are
/// parsed lazily instead of duplicating all trap tables in memory.
pub(crate) struct TrapReader {
    source: DebugInfoSource,
}

impl TrapReader {
    pub(crate) fn new(source: DebugInfoSource) -> Self {
        Self { source }
    }

    /// Looks up the trap information for `local_index` at `rel_pos`, the offset
    /// relative to the start of the function.
    pub(crate) fn lookup(
        &self,
        local_index: LocalFunctionIndex,
        rel_pos: u32,
    ) -> Option<TrapInformation> {
        match &self.source {
            DebugInfoSource::Bytes(data) => {
                let image = object::File::parse(&data[..]).ok()?;
                self.lookup_in_image(&image, local_index, rel_pos)
            }
            DebugInfoSource::File(file) => {
                let file = file.lock().unwrap();
                let cache = ReadCache::new(BufReader::new(file.try_clone().ok()?));
                let image = object::File::parse(&cache).ok()?;
                self.lookup_in_image(&image, local_index, rel_pos)
            }
        }
    }

    fn lookup_in_image<'data, R: ReadRef<'data>>(
        &self,
        image: &object::File<'data, R>,
        local_index: LocalFunctionIndex,
        rel_pos: u32,
    ) -> Option<TrapInformation> {
        let traps_section = image.section_by_name_bytes(WASMER_TRAPS_SECTION_NAME)?;
        let offsets_section =
            image.section_by_name_bytes(WASMER_TRAP_FUNCTION_OFFSETS_SECTION_NAME)?;
        let trap_offsets = offsets_section.data().ok()?;
        let slot = local_index.index().checked_mul(size_of::<usize>())?;
        let offset_bytes = trap_offsets.get(slot..)?.first_chunk()?;

        let trap_address = if image.format() == object::BinaryFormat::MachO {
            section_relative_address(offsets_section.address(), *offset_bytes)?
        } else {
            usize::from_le_bytes(*offset_bytes)
        };
        let trap_offset = trap_address.checked_sub(traps_section.address() as usize)?;
        let traps = Self::parse_function_traps(traps_section.data().ok()?, trap_offset)?;
        traps
            .binary_search_by_key(&rel_pos, |info| info.code_offset)
            .ok()
            .map(|index| traps[index])
    }

    fn parse_function_traps(
        traps_section: &[u8],
        trap_offset: usize,
    ) -> Option<Vec<TrapInformation>> {
        const WORD_SIZE: usize = size_of::<u32>();
        const RECORD_SIZE: usize = 2 * WORD_SIZE;

        let data = traps_section.get(trap_offset..)?;
        let count = u32::from_le_bytes(data.get(..WORD_SIZE)?.try_into().ok()?) as usize;
        let records_len = count.checked_mul(RECORD_SIZE)?;
        let records = data.get(WORD_SIZE..WORD_SIZE.checked_add(records_len)?)?;

        records
            .as_chunks::<RECORD_SIZE>()
            .0
            .iter()
            .map(|record| {
                let code_offset = u32::from_le_bytes(record[..WORD_SIZE].try_into().ok()?);
                let code = u32::from_le_bytes(record[WORD_SIZE..].try_into().ok()?);
                let trap_code = TrapCode::try_from(code).ok()?;
                Some(TrapInformation {
                    code_offset,
                    trap_code,
                })
            })
            .collect()
    }
}

/// One byte per page, including a possible unaligned first page.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn page_samples(data: &[u8], page_size: usize) -> impl Iterator<Item = &u8> {
    let offset = data.as_ptr().align_offset(page_size);
    let (prefix, aligned) = data.split_at(offset.min(data.len()));
    prefix
        .first()
        .into_iter()
        .chain(aligned.iter().step_by(page_size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use object::write::Object;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn page_samples_cover_only_intersecting_pages() {
        #[repr(align(8))]
        struct Aligned([u8; 24]);
        let data = Aligned(std::array::from_fn(|i| i as u8));
        let samples = |range| page_samples(&data.0[range], 8).copied().collect::<Vec<_>>();
        assert!(samples(3..3).is_empty());
        assert_eq!(samples(2..5), [2]);
        assert_eq!(samples(7..17), [7, 8, 16]);
        assert_eq!(samples(8..24), [8, 16]);
        assert_eq!(samples(9..16), [9]);
    }

    /// A host object file with the given contents of the artifact version
    /// section, or without that section.
    fn image_with_version(version: Option<&[u8]>) -> Vec<u8> {
        let mut obj: Object<'static> =
            get_object_for_target(&target_lexicon::Triple::host()).unwrap();
        if let Some(version) = version {
            let section = obj.add_section(
                obj.segment_name(object::write::StandardSegment::Data)
                    .to_vec(),
                crate::WASMER_ARTIFACT_VERSION_SECTION_NAME.to_vec(),
                object::SectionKind::ReadOnlyData,
            );
            obj.append_section_data(section, version, 4);
        }
        obj.write().unwrap()
    }

    fn check(version: Option<&[u8]>) -> Result<(), DeserializeError> {
        let bytes = image_with_version(version);
        let image = object::File::parse(bytes.as_slice()).unwrap();
        Artifact::check_native_image(&image)
    }

    #[test]
    fn artifact_of_this_version_is_accepted() {
        check(Some(&wasmer_types::ARTIFACT_VERSION.to_le_bytes())).unwrap();
    }

    #[test]
    fn artifact_of_another_version_is_rejected() {
        let version = (wasmer_types::ARTIFACT_VERSION - 1).to_le_bytes();
        assert!(matches!(
            check(Some(&version)),
            Err(DeserializeError::Incompatible(_))
        ));
        assert!(matches!(
            check(Some(&[0, 1])),
            Err(DeserializeError::Incompatible(_))
        ));
    }

    #[test]
    fn artifact_without_a_version_is_rejected() {
        assert!(matches!(
            check(None),
            Err(DeserializeError::Incompatible(_))
        ));
    }
}

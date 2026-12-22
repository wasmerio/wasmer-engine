//! Data types, functions and traits for `sys` runtime's `Module` implementation.
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use wasmer_compiler::{AllocatedArtifact, Artifact, ArtifactCreate};
use wasmer_types::{
    CompilationProgressCallback, CompileError, DeserializeError, ExportType, ExportsIterator,
    ImportType, ImportsIterator, ModuleInfo, SerializeError,
};
use wasmer_vm::{Trap, TrapCode, interrupt_registry};

use crate::{
    AsStoreMut, AsStoreRef, BackendModule, IntoBytes, StoreContext,
    backend::sys::entities::engine::NativeEngineExt, engine::AsEngineRef,
    error::InstantiationError,
};
use wasmer_vm::StoreHandle;

#[derive(Clone)]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
/// A WebAssembly `module` in the `sys` runtime.
pub struct Module {
    artifact: ModuleArtifact,
}

/// The artifact of a module, with its code mapped into memory if the engine
/// targets the host.
#[derive(Clone)]
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
enum ModuleArtifact {
    // The artifact owns the code of the module. A store that instantiates
    // the module keeps the code alive too (`StoreObjects::keep_alive`), so
    // the code outlives this handle, and the engine that compiled it, for as
    // long as such a store can run it.
    Allocated(Arc<AllocatedArtifact>),
    /// An artifact cross-compiled for another target.
    Unallocated(Arc<Artifact>),
}

impl ModuleArtifact {
    fn artifact(&self) -> &Artifact {
        match self {
            Self::Allocated(allocated) => allocated.artifact(),
            Self::Unallocated(artifact) => artifact,
        }
    }

    fn allocated(&self) -> Option<&AllocatedArtifact> {
        match self {
            Self::Allocated(allocated) => Some(allocated),
            Self::Unallocated(_) => None,
        }
    }
}

impl PartialEq for Module {
    fn eq(&self, other: &Self) -> bool {
        self.artifact.artifact() == other.artifact.artifact()
    }
}

impl Eq for Module {}

impl Module {
    pub(crate) fn from_binary(
        engine: &impl AsEngineRef,
        binary: &[u8],
    ) -> Result<Self, CompileError> {
        Self::validate(engine, binary)?;
        unsafe { Self::from_binary_unchecked(engine, binary) }
    }

    pub(crate) fn from_binary_with_progress(
        engine: &impl AsEngineRef,
        binary: &[u8],
        callback: CompilationProgressCallback,
    ) -> Result<Self, CompileError> {
        Self::validate(engine, binary)?;

        let engine = engine.as_engine_ref();
        let engine = engine.engine().as_sys();
        let artifact = engine.compile_with_progress(binary, Some(callback))?;
        Self::from_compiled_artifact(engine, artifact)
    }

    pub(crate) unsafe fn from_binary_unchecked(
        engine: &impl AsEngineRef,
        binary: &[u8],
    ) -> Result<Self, CompileError> {
        Self::compile(engine, binary)
    }

    #[cfg(feature = "compiler")]
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) fn validate(engine: &impl AsEngineRef, binary: &[u8]) -> Result<(), CompileError> {
        engine.as_engine_ref().engine().as_sys().validate(binary)
    }

    #[cfg(not(feature = "compiler"))]
    pub(crate) fn validate(_engine: &impl AsEngineRef, _binary: &[u8]) -> Result<(), CompileError> {
        Err(CompileError::UnsupportedTarget(
            "The compiler feature is not enabled, but is required to validate a Module".to_string(),
        ))
    }

    #[cfg(feature = "compiler")]
    fn compile(engine: &impl AsEngineRef, binary: &[u8]) -> Result<Self, CompileError> {
        let engine = engine.as_engine_ref();
        let engine = engine.engine().as_sys();
        let artifact = engine.compile(binary)?;
        Self::from_compiled_artifact(engine, artifact)
    }

    #[cfg(not(feature = "compiler"))]
    fn compile(_engine: &impl AsEngineRef, _binary: &[u8]) -> Result<Self, CompileError> {
        Err(CompileError::UnsupportedTarget(
            "The compiler feature is not enabled, but is required to compile a Module".to_string(),
        ))
    }

    pub(crate) fn serialize(&self) -> Result<Bytes, SerializeError> {
        self.artifact
            .artifact()
            .serialize()
            .map(|bytes| bytes.into())
    }

    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) unsafe fn deserialize_unchecked(
        engine: &impl AsEngineRef,
        bytes: impl IntoBytes,
    ) -> Result<Self, DeserializeError> {
        let engine = engine.as_engine_ref();
        let engine = engine.engine().as_sys();
        unsafe {
            let artifact = engine.deserialize_unchecked(bytes.into_bytes().into())?;
            Self::from_artifact(engine, artifact)
        }
    }

    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) unsafe fn deserialize(
        engine: &impl AsEngineRef,
        bytes: impl IntoBytes,
    ) -> Result<Self, DeserializeError> {
        let engine = engine.as_engine_ref();
        let engine = engine.engine().as_sys();
        unsafe {
            let artifact = engine.deserialize(bytes.into_bytes().into())?;
            Self::from_artifact(engine, artifact)
        }
    }

    pub(crate) unsafe fn deserialize_from_file_unchecked(
        engine: &impl AsEngineRef,
        path: impl AsRef<Path>,
    ) -> Result<Self, DeserializeError> {
        let engine = engine.as_engine_ref();
        let engine = engine.engine().as_sys();
        unsafe {
            let artifact = engine.deserialize_from_file_unchecked(path.as_ref())?;
            Self::from_artifact(engine, artifact)
        }
    }

    pub(crate) unsafe fn deserialize_from_file(
        engine: &impl AsEngineRef,
        path: impl AsRef<Path>,
    ) -> Result<Self, DeserializeError> {
        let engine = engine.as_engine_ref();
        let engine = engine.engine().as_sys();
        unsafe {
            let artifact = engine.deserialize_from_file(path.as_ref())?;
            Self::from_artifact(engine, artifact)
        }
    }

    /// Map the code of `artifact` into memory if `engine` targets the host.
    ///
    /// # Safety
    /// See [`AllocatedArtifact::new`].
    pub(super) unsafe fn from_artifact(
        engine: &wasmer_compiler::Engine,
        artifact: Artifact,
    ) -> Result<Self, DeserializeError> {
        let artifact = if engine.target().is_native() {
            ModuleArtifact::Allocated(Arc::new(unsafe {
                AllocatedArtifact::new(engine, artifact)?
            }))
        } else {
            ModuleArtifact::Unallocated(Arc::new(artifact))
        };
        Ok(Self { artifact })
    }

    /// Like [`Self::from_artifact`], for an artifact that `engine` compiled.
    fn from_compiled_artifact(
        engine: &wasmer_compiler::Engine,
        artifact: Artifact,
    ) -> Result<Self, CompileError> {
        // SAFETY: the engine compiled the code itself.
        unsafe { Self::from_artifact(engine, artifact) }.map_err(|e| match e {
            DeserializeError::Compiler(e) => e,
            DeserializeError::Generic(e) => CompileError::Resource(e),
            e => CompileError::Codegen(e.to_string()),
        })
    }

    #[allow(clippy::result_large_err)]
    pub(crate) fn instantiate(
        &self,
        store: &mut impl AsStoreMut,
        imports: &[crate::Extern],
    ) -> Result<StoreHandle<wasmer_vm::VMInstance>, InstantiationError> {
        let Some(artifact) = self.artifact.allocated() else {
            // Return an error mentioning that the artifact is compiled for a different
            // platform.
            return Err(InstantiationError::DifferentArchOS);
        };
        // Ensure all imports come from the same context.
        for import in imports {
            if !import.is_from_store(store) {
                return Err(InstantiationError::DifferentStores);
            }
        }
        let signal_handler = store.as_store_ref().signal_handler();
        let mut store_mut = store.as_store_mut();
        let store_ptr = store_mut.inner as *mut _;
        let (engine, objects) = store_mut.engine_and_objects_mut();
        // The store's engine reads the funcrefs of the instance back, and
        // must know their signatures: it does not if another engine, with a
        // registry of its own, compiled the module.
        {
            let info = self.info();
            engine.as_sys().inner().signatures().register_missing(
                info.signatures
                    .values()
                    .zip(info.signature_hashes.values().copied()),
            );
        }
        let config = engine.tunables().vmconfig();
        unsafe {
            let instance_handle = artifact.instantiate(
                engine.tunables(),
                &imports
                    .iter()
                    .map(|e| crate::Extern::to_vm_extern(e).unwrap_sys())
                    .collect::<Vec<_>>(),
                objects.as_sys_mut(),
            )?;

            // Before the store takes the instance: one refused here has put
            // nothing anywhere, and is dropped.
            let interrupt_guard = match interrupt_registry::install(objects.as_sys()) {
                Ok(x) => x,
                Err(interrupt_registry::InstallError::AlreadyInterrupted) => {
                    return Err(InstantiationError::Start(
                        Trap::lib(TrapCode::HostInterrupt).into(),
                    ));
                }
            };

            // The store owns the instance from here on, also if finishing it
            // fails or unwinds: its elements may put its functions into tables
            // of the store, and an unwind, through a host panic or the
            // cancellation of a `call_async` that the start function suspended,
            // may not use the store. It is finished through a copy of its
            // handle that is never dropped: the store frees the instance, with
            // the store.
            let handle = StoreHandle::new(objects.as_sys_mut(), instance_handle);
            let mut instance =
                std::mem::ManuallyDrop::new(std::ptr::read(handle.get(objects.as_sys())));

            let store_entry = StoreContext::new(store_ptr);
            let store_install_guard = store_entry.install();

            // After the instance handle is created, we need to initialize
            // the data, call the start function and so. If any of these steps
            // traps, the instance stays with the store.
            //
            // A start function cannot suspend its caller: an async import it
            // calls works if it is ready and traps if it has to wait.
            artifact.finish_instantiation(config, signal_handler, &mut instance)?;

            drop(store_install_guard);
            drop(interrupt_guard);

            Ok(handle)
        }
    }

    pub(crate) fn name(&self) -> Option<&str> {
        self.info().name.as_deref()
    }

    pub(crate) fn imports(&self) -> ImportsIterator<Box<dyn Iterator<Item = ImportType> + '_>> {
        self.info().imports()
    }

    pub(crate) fn exports(&self) -> ExportsIterator<Box<dyn Iterator<Item = ExportType> + '_>> {
        self.info().exports()
    }

    pub(crate) fn custom_sections<'a>(
        &'a self,
        name: &'a str,
    ) -> Box<dyn Iterator<Item = Box<[u8]>> + 'a> {
        self.info().custom_sections(name)
    }

    pub(crate) fn info(&self) -> &ModuleInfo {
        self.artifact.artifact().module_info()
    }
}

impl crate::Module {
    /// Consume [`self`] into a reference [`crate::backend::sys::module::Module`].
    pub fn into_sys(self) -> crate::backend::sys::module::Module {
        match self.0 {
            BackendModule::Sys(s) => s,
            _ => panic!("Not a `sys` module!"),
        }
    }

    /// Convert a reference to [`self`] into a reference [`crate::backend::sys::module::Module`].
    pub fn as_sys(&self) -> &crate::backend::sys::module::Module {
        match self.0 {
            BackendModule::Sys(ref s) => s,
            _ => panic!("Not a `sys` module!"),
        }
    }

    /// Convert a mutable reference to [`self`] into a mutable reference [`crate::backend::sys::module::Module`].
    pub fn as_sys_mut(&mut self) -> &mut crate::backend::sys::module::Module {
        match self.0 {
            BackendModule::Sys(ref mut s) => s,
            _ => panic!("Not a `sys` module!"),
        }
    }

    /// Returns the compiled [`Artifact`] backing this module, or `None` if this
    /// is not a `sys`-backend module.
    pub fn sys_artifact(&self) -> Option<&Artifact> {
        match self.0 {
            BackendModule::Sys(ref s) => Some(s.artifact.artifact()),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Returns an estimate, in bytes, of the heap memory the module's
    /// metadata needs, based on the size of the serialized compilation
    /// metadata embedded in its artifact.
    ///
    /// Returns `None` if this is not a `sys`-backend module.
    pub fn heap_allocation_estimate(&self) -> Option<usize> {
        self.sys_artifact()
            .map(Artifact::compile_info_serialized_size)
    }

    /// Returns the [`AllocatedArtifact`] backing this module, with its code
    /// mapped into memory, or `None` if this is not a `sys`-backend module or
    /// its engine does not target the host.
    ///
    /// # Security
    ///
    /// The artifact exposes host-process memory addresses (e.g. via
    /// [`AllocatedArtifact::finished_function_extents`]). These are not stable
    /// across runs and must not be forwarded to untrusted parties, as they
    /// reveal ASLR layout information.
    pub fn sys_allocated_artifact(&self) -> Option<&AllocatedArtifact> {
        match self.0 {
            BackendModule::Sys(ref s) => s.artifact.allocated(),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}

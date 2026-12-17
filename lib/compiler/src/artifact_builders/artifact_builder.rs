//! Define `ArtifactBuild` to allow compiling and instantiating to be
//! done as separate steps.

#[cfg(feature = "compiler")]
use crate::translator::analyze_table_mutability;
use crate::{
    ArtifactCreate, Features,
    types::{function::Compilation, module::CompileModuleInfo},
};
#[cfg(feature = "compiler")]
use crate::{EngineInner, ModuleEnvironment, ModuleMiddlewareChain, engine::EngineCompiler};
#[cfg(feature = "compiler")]
use wasmer_types::{CompilationProgressCallback, target::Target};

use enumset::EnumSet;
use std::sync::Arc;
use wasmer_types::{entity::PrimaryMap, target::CpuFeature};

// Not every compiler backend uses these.
#[allow(unused)]
use wasmer_types::*;

/// A compiled wasm module, ready to be instantiated.
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
pub struct ArtifactBuild {
    pub(crate) compilation: Compilation,
    pub(crate) compile_info: CompileModuleInfo,
}

impl ArtifactBuild {
    /// Check if the provided bytes look like a serialized `ArtifactBuild`.
    pub fn is_deserializable(bytes: &[u8]) -> bool {
        bytes.starts_with(&object::elf::ELFMAG)
            || bytes.starts_with(&object::macho::MH_MAGIC_64.to_le_bytes())
    }

    /// Compile a data buffer into a `ArtifactBuild`, which may then be instantiated.
    #[cfg(feature = "compiler")]
    pub fn new(
        inner_engine: &mut EngineInner,
        data: &[u8],
        target: &Target,
        memory_styles: PrimaryMap<MemoryIndex, MemoryStyle>,
        table_styles: PrimaryMap<TableIndex, TableStyle>,
        progress_callback: Option<&CompilationProgressCallback>,
    ) -> Result<Self, CompileError> {
        Self::compile(
            inner_engine.engine_compiler(),
            data,
            target,
            memory_styles,
            table_styles,
            progress_callback,
        )
    }

    /// Like [`Self::new`], but does not need the lock of the engine.
    #[cfg(feature = "compiler")]
    pub(crate) fn compile(
        engine_compiler: &EngineCompiler,
        data: &[u8],
        target: &Target,
        memory_styles: PrimaryMap<MemoryIndex, MemoryStyle>,
        mut table_styles: PrimaryMap<TableIndex, TableStyle>,
        progress_callback: Option<&CompilationProgressCallback>,
    ) -> Result<Self, CompileError> {
        let environ = ModuleEnvironment::new();
        let features = engine_compiler.features().clone();
        let translation = environ.translate(data).map_err(CompileError::Wasm)?;
        let compiler = engine_compiler.compiler()?;
        let _middlewares_guard = engine_compiler.lock_middlewares();

        // We try to apply the middleware first
        let mut module = translation.module;
        let middlewares = compiler.get_middlewares();
        middlewares
            .apply_on_module_info(&mut module)
            .map_err(|err| CompileError::MiddlewareError(err.to_string()))?;
        let table_analysis = analyze_table_mutability(&module, &translation.function_body_inputs)?;
        for (table_index, analysis) in table_analysis {
            let style = &mut table_styles[table_index];
            style.mutability = Some(analysis);
            style.set_readonly_codegen(
                compiler.enable_readonly_funcref_table()
                    && analysis == TableMutabilityAnalysis::ReadonlyEligible,
            );
        }

        module.m0_pass_param_enabled = compiler.m0_pass_param_enabled(&memory_styles);
        module.uses_tail_call_conv = compiler.uses_tail_call_conv();
        module.compiler = Some(compiler.kind());
        module.hash = Some(ModuleHash::new(data));
        let cpu_features = compiler.get_cpu_features_used(target.cpu_features());
        // Only materialize the payload when building an artifact. Translation
        // for memory/table style selection can keep borrowing the Wasm input.
        let (segments, payloads): (Vec<_>, Vec<_>) =
            translation.data_initializers.into_iter().unzip();
        let data_initializers =
            DataInitializers::new(segments.into_boxed_slice(), payloads.concat().into())
                .map_err(|e| CompileError::Codegen(e.to_string()))?;
        let mut compile_info = CompileModuleInfo {
            module: Arc::new(module),
            features,
            memory_styles,
            table_styles,
            function_max_stack_usage: PrimaryMap::new(),
            data_initializers,
            cpu_features: cpu_features.as_u64(),
            host_interrupts: compiler.host_interrupts_enabled(),
        };
        let compilation = compiler.compile_module(
            target,
            &mut compile_info,
            // SAFETY: Calling `unwrap` is correct since
            // `environ.translate()` above will write some data into
            // `module_translation_state`.
            translation.module_translation_state.as_ref().unwrap(),
            translation.function_body_inputs,
            progress_callback,
        )?;

        Ok(Self {
            compilation,
            compile_info,
        })
    }

    /// The maximum stack allocation directly connected to the function itself
    /// if tracked (does not include any potential function calls).
    /// Available only for the Singlepass compiler
    pub fn get_function_max_stack_usage(
        &self,
    ) -> Option<&PrimaryMap<LocalFunctionIndex, Option<usize>>> {
        Some(&self.compile_info.function_max_stack_usage)
    }

    /// The size in bytes of the native image: the length of what
    /// [`ArtifactCreate::serialize`] returns, without making that copy.
    pub fn size(&self) -> Result<usize, SerializeError> {
        self.image().map(<[u8]>::len)
    }

    fn image(&self) -> Result<&[u8], SerializeError> {
        if self.compilation.is_empty() {
            return Err(SerializeError::Generic(
                "No in-memory compilation bytes to serialize".to_string(),
            ));
        }
        Ok(&self.compilation)
    }
}

impl<'a> ArtifactCreate<'a> for ArtifactBuild {
    fn create_module_info(&self) -> Arc<ModuleInfo> {
        self.compile_info.module.clone()
    }

    fn module_info(&self) -> &ModuleInfo {
        &self.compile_info.module
    }

    fn features(&self) -> &Features {
        &self.compile_info.features
    }

    fn cpu_features(&self) -> EnumSet<CpuFeature> {
        EnumSet::from_u64(self.compile_info.cpu_features)
    }

    fn data_initializers(&self) -> &DataInitializers {
        &self.compile_info.data_initializers
    }

    fn memory_styles(&self) -> &PrimaryMap<MemoryIndex, MemoryStyle> {
        &self.compile_info.memory_styles
    }

    fn table_styles(&self) -> &PrimaryMap<TableIndex, TableStyle> {
        &self.compile_info.table_styles
    }

    fn serialize(&self) -> Result<Vec<u8>, SerializeError> {
        self.image().map(<[u8]>::to_vec)
    }
}

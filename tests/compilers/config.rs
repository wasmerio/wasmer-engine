use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Arc;
use wasmer_engine::WASM_PAGE_SIZE;
use wasmer_engine::sys::Features;
use wasmer_engine::{
    MemoryError, MemoryStyle, MemoryType, Store, TableStyle, TableType,
    sys::{
        BaseTunables, CompilerConfig, ModuleMiddleware, Tunables,
        vm::{StackSize, VMConfig, VMMemory, VMMemoryDefinition, VMTable, VMTableDefinition},
    },
};

/// Tunables that can force dynamic memories and override the Wasm stack size.
struct TestTunables {
    base: BaseTunables,
    dynamic_memory: bool,
    vmconfig: VMConfig,
}

impl Tunables for TestTunables {
    fn memory_style(&self, memory: &MemoryType) -> MemoryStyle {
        if self.dynamic_memory {
            MemoryStyle::Dynamic {
                offset_guard_size: WASM_PAGE_SIZE as u64,
            }
        } else {
            self.base.memory_style(memory)
        }
    }

    fn table_style(&self, table: &TableType) -> TableStyle {
        self.base.table_style(table)
    }

    fn create_host_memory(
        &self,
        ty: &MemoryType,
        style: &MemoryStyle,
    ) -> Result<VMMemory, MemoryError> {
        self.base.create_host_memory(ty, style)
    }

    unsafe fn create_vm_memory(
        &self,
        ty: &MemoryType,
        style: &MemoryStyle,
        vm_definition_location: NonNull<VMMemoryDefinition>,
    ) -> Result<VMMemory, MemoryError> {
        unsafe {
            self.base
                .create_vm_memory(ty, style, vm_definition_location)
        }
    }

    fn create_host_table(&self, ty: &TableType, style: &TableStyle) -> Result<VMTable, String> {
        self.base.create_host_table(ty, style)
    }

    unsafe fn create_vm_table(
        &self,
        ty: &TableType,
        style: &TableStyle,
        vm_definition_location: NonNull<VMTableDefinition>,
    ) -> Result<VMTable, String> {
        unsafe { self.base.create_vm_table(ty, style, vm_definition_location) }
    }

    fn vmconfig(&self) -> &VMConfig {
        &self.vmconfig
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Compiler {
    LLVM,
    Cranelift,
    Singlepass,
    V8,
}

#[derive(Clone)]
pub struct Config {
    pub compiler: Compiler,
    pub features: Option<Features>,
    pub middlewares: Vec<Arc<dyn ModuleMiddleware>>,
    pub canonicalize_nans: bool,
    pub allow_unaligned_memory_accesses: bool,
    pub dynamic_memory: bool,
    pub wasm_stack_size: Option<StackSize>,
    pub sse42: bool,
    pub non_neon: bool,
    pub host_interrupts: bool,
}

impl Config {
    pub fn new(compiler: Compiler) -> Self {
        Self {
            compiler,
            features: None,
            canonicalize_nans: false,
            allow_unaligned_memory_accesses: false,
            dynamic_memory: false,
            wasm_stack_size: None,
            sse42: false,
            non_neon: false,
            host_interrupts: false,
            middlewares: vec![],
        }
    }

    pub fn with_dynamic_memory(mut self) -> Self {
        self.dynamic_memory = true;
        self
    }

    pub fn set_wasm_stack_size(&mut self, size: usize) {
        self.wasm_stack_size = Some(StackSize::Exact(size));
    }

    pub fn with_sse42(mut self) -> Self {
        self.sse42 = true;
        self
    }

    pub fn with_non_neon(mut self) -> Self {
        self.non_neon = true;
        self
    }

    pub fn set_middlewares(&mut self, middlewares: Vec<Arc<dyn ModuleMiddleware>>) {
        self.middlewares = middlewares;
    }

    pub fn set_features(&mut self, features: Features) {
        self.features = Some(features);
    }

    pub fn set_nan_canonicalization(&mut self, canonicalize_nans: bool) {
        self.canonicalize_nans = canonicalize_nans;
    }

    pub fn set_allow_unaligned_memory_accesses(&mut self, enable: bool) {
        self.allow_unaligned_memory_accesses = enable;
    }

    pub fn set_host_interrupts(&mut self, enable: bool) {
        self.host_interrupts = enable;
    }

    pub fn store(&self) -> Store {
        let engine = self.engine();
        Store::new(engine)
    }

    pub fn headless_store(&self) -> Store {
        let engine = self.engine_headless();
        Store::new(engine)
    }

    pub fn engine(&self) -> wasmer_engine::Engine {
        match self.compiler {
            #[cfg(feature = "v8")]
            Compiler::V8 => wasmer_engine::v8::V8::new().into(),
            _ => {
                let mut compiler_config = self
                    .compiler_config(self.canonicalize_nans, self.allow_unaligned_memory_accesses);
                compiler_config.enable_host_interrupts(self.host_interrupts);
                let mut engine = wasmer_engine::sys::EngineBuilder::new(compiler_config);
                if self.sse42 {
                    use wasmer_engine::sys::{CpuFeature, Target};

                    let target = Target::default();
                    let cpu_features = CpuFeature::SSE2
                        | CpuFeature::SSE3
                        | CpuFeature::SSSE3
                        | CpuFeature::SSE41
                        | CpuFeature::SSE42
                        | CpuFeature::POPCNT;
                    engine =
                        engine.set_target(Some(Target::new(target.triple().clone(), cpu_features)));
                } else if self.non_neon {
                    use wasmer_engine::sys::{CpuFeature, Target};

                    let target = Target::default();
                    let mut cpu_features = *target.cpu_features();
                    cpu_features.remove(CpuFeature::NEON);
                    engine =
                        engine.set_target(Some(Target::new(target.triple().clone(), cpu_features)));
                }
                if let Some(ref features) = self.features {
                    engine = engine.set_features(Some(features.clone()));
                }
                let mut engine = engine.engine();
                if self.dynamic_memory || self.wasm_stack_size.is_some() {
                    engine.set_tunables(TestTunables {
                        base: BaseTunables::new(),
                        dynamic_memory: self.dynamic_memory,
                        vmconfig: VMConfig {
                            wasm_stack_size: self.wasm_stack_size,
                        },
                    });
                }
                engine.into()
            }
        }
    }

    pub fn engine_headless(&self) -> wasmer_engine::Engine {
        wasmer_engine::sys::EngineBuilder::headless()
            .engine()
            .into()
    }

    pub fn compiler_config(
        &self,
        #[allow(unused_variables)] canonicalize_nans: bool,
        #[allow(unused_variables)] allow_unaligned_memory_accesses: bool,
    ) -> Box<dyn CompilerConfig> {
        #[allow(unused_variables)]
        let debug_dir = std::env::var("WASMER_COMPILER_DEBUG_DIR")
            .ok()
            .map(PathBuf::from);

        match &self.compiler {
            #[cfg(feature = "cranelift")]
            Compiler::Cranelift => {
                use wasmer_compiler_cranelift::CraneliftCallbacks;

                let mut compiler = wasmer_compiler_cranelift::Cranelift::new();
                compiler.canonicalize_nans(canonicalize_nans);
                compiler
                    .allow_experimental_unaligned_memory_accesses(allow_unaligned_memory_accesses);
                compiler.enable_verifier();
                if let Some(mut debug_dir) = debug_dir {
                    debug_dir.push("cranelift");
                    compiler.callbacks(Some(
                        CraneliftCallbacks::new(debug_dir)
                            .expect("cannot crate debug directory: {debug_dir}"),
                    ));
                }
                self.add_middlewares(&mut compiler);
                Box::new(compiler)
            }
            #[cfg(feature = "llvm")]
            Compiler::LLVM => {
                let mut compiler = wasmer_compiler_llvm::LLVM::new();
                compiler.canonicalize_nans(canonicalize_nans);
                compiler.readonly_funcref_table(true);
                if let Some(mut debug_dir) = debug_dir {
                    use wasmer_compiler_llvm::LLVMCallbacks;
                    debug_dir.push("llvm");
                    compiler.callbacks(Some(
                        LLVMCallbacks::new(debug_dir)
                            .expect("cannot crate debug directory: {debug_dir}"),
                    ));
                }
                self.add_middlewares(&mut compiler);
                Box::new(compiler)
            }
            #[cfg(feature = "singlepass")]
            Compiler::Singlepass => {
                let mut compiler = wasmer_compiler_singlepass::Singlepass::new();
                compiler.canonicalize_nans(canonicalize_nans);
                compiler
                    .allow_experimental_unaligned_memory_accesses(allow_unaligned_memory_accesses);
                compiler.enable_verifier();
                if let Some(mut debug_dir) = debug_dir {
                    use wasmer_compiler_singlepass::SinglepassCallbacks;
                    debug_dir.push("singlepass");
                    compiler.callbacks(Some(
                        SinglepassCallbacks::new(debug_dir)
                            .expect("cannot crate debug directory: {debug_dir}"),
                    ));
                }
                self.add_middlewares(&mut compiler);
                Box::new(compiler)
            }
            #[allow(unreachable_patterns)]
            compiler => {
                panic!("The {compiler:?} Compiler is not enabled. Enable it via the features")
            }
        }
    }

    #[allow(dead_code)]
    fn add_middlewares(&self, config: &mut dyn CompilerConfig) {
        for middleware in self.middlewares.iter() {
            config.push_middleware(middleware.clone());
        }
    }
}

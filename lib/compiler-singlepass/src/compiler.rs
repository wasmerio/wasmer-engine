//! Support for compiling with Singlepass.

use crate::codegen::FuncGen;
use crate::config::Singlepass;
use crate::elf::{self, CompileOutput};
use crate::machine::Machine;
use crate::machine::{gen_std_dynamic_import_trampoline, gen_std_trampoline};
use crate::machine_arm64::MachineARM64;
use crate::machine_riscv::MachineRiscv;
use crate::machine_x64::MachineX86_64;
use enumset::EnumSet;
use itertools::Itertools;
use rayon::prelude::{IntoParallelIterator, ParallelIterator};
use std::sync::Arc;
use wasmer_compiler::WASM_TRAMPOLINE_ESTIMATED_BODY_SIZE;
use wasmer_compiler::misc::CompiledKind;
use wasmer_compiler::progress::ProgressContext;
use wasmer_compiler::{
    Compiler, FunctionBinaryReader, FunctionBodyData, MiddlewareBinaryReader, ModuleMiddleware,
    ModuleMiddlewareChain, ModuleTranslationState, WasmSourceMap,
    types::module::{CompileModuleInfo, CompiledModule},
};
use wasmer_types::entity::PrimaryMap;
use wasmer_types::target::{Architecture, CallingConvention, CpuFeature, Target};
use wasmer_types::{
    CompilationProgressCallback, CompileError, FunctionIndex, FunctionType, LocalFunctionIndex,
    VMOffsets,
};

/// A compiler that compiles a WebAssembly module with Singlepass.
/// It does the compilation in one pass
#[derive(Debug)]
pub struct SinglepassCompiler {
    config: Singlepass,
}

impl SinglepassCompiler {
    /// Creates a new Singlepass compiler
    pub fn new(config: Singlepass) -> Self {
        Self { config }
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_module_internal(
        &self,
        pool: &rayon::ThreadPool,
        target: &Target,
        mut compile_info: CompileModuleInfo,
        module_translation: &ModuleTranslationState,
        function_body_inputs: PrimaryMap<LocalFunctionIndex, FunctionBodyData<'_>>,
        progress_callback: Option<&CompilationProgressCallback>,
    ) -> Result<CompiledModule, CompileError> {
        wasmer_compiler::validate_module_fixed_table_size(
            &compile_info.module,
            self.config.max_table_elements,
        )?;
        let arch = target.triple().architecture;
        match arch {
            Architecture::X86_64 => MachineX86_64::requires_features(target)?,
            Architecture::Aarch64(_) => MachineARM64::requires_features(target)?,
            Architecture::Riscv64(_) => MachineRiscv::requires_features(target)?,
            _ => {
                return Err(CompileError::UnsupportedTarget(
                    target.triple().architecture.to_string(),
                ));
            }
        };

        let calling_convention = match target.triple().default_calling_convention() {
            Ok(CallingConvention::SystemV) => CallingConvention::SystemV,
            Ok(CallingConvention::AppleAarch64) => CallingConvention::AppleAarch64,
            _ => match target.triple().architecture {
                Architecture::Riscv64(_) => CallingConvention::SystemV,
                _ => {
                    return Err(CompileError::UnsupportedTarget(
                        "Unsupported Calling convention for Singlepass compiler".to_string(),
                    ));
                }
            },
        };

        let module = &compile_info.module;
        let source_map = Arc::new(
            WasmSourceMap::for_debug_info_level(
                self.config.debug_info_level,
                pool,
                module,
                module_translation,
                &function_body_inputs,
            )
            .map_err(CompileError::Codegen)?,
        );
        let total_function_call_trampolines = module.signatures.len() as u64;
        let total_dynamic_trampolines = module.num_imported_functions as u64;
        let total_steps = WASM_TRAMPOLINE_ESTIMATED_BODY_SIZE
            * (total_dynamic_trampolines + total_function_call_trampolines)
            + function_body_inputs
                .iter()
                .map(|(_, body)| body.data.len() as u64)
                .sum::<u64>();
        let progress = progress_callback
            .cloned()
            .map(|cb| ProgressContext::new(cb, total_steps, "singlepass::functions"));

        let memory_styles = &compile_info.memory_styles;
        let host_interrupts = compile_info.host_interrupts;
        let vmoffsets =
            VMOffsets::try_new(8, &compile_info.module).map_err(CompileError::Resource)?;
        let module = &compile_info.module;
        let functions = function_body_inputs
            .iter()
            .collect::<Vec<(LocalFunctionIndex, &FunctionBodyData<'_>)>>()
            .into_par_iter()
            .map(|(i, input)| {
                let middleware_chain = self
                    .config
                    .middlewares
                    .generate_function_middleware_chain(i);
                let mut reader =
                    MiddlewareBinaryReader::new_with_offset(input.data, input.module_offset);
                reader.set_middleware_chain(middleware_chain);

                // This local list excludes arguments.
                let mut locals = vec![];
                let num_locals = reader.read_local_count()?;
                for _ in 0..num_locals {
                    let (count, ty) = reader.read_local_decl()?;
                    for _ in 0..count {
                        locals.push(ty);
                    }
                }

                let res = match arch {
                    Architecture::X86_64 => {
                        let machine = MachineX86_64::new(target.clone());
                        let mut generator = FuncGen::new(
                            module,
                            target,
                            &self.config,
                            &vmoffsets,
                            memory_styles,
                            host_interrupts,
                            i,
                            &locals,
                            machine,
                            calling_convention,
                            progress_callback,
                        )?;
                        while generator.has_control_frames() {
                            generator.set_srcloc(reader.original_position() as u32);
                            let op = reader.read_operator()?;
                            generator.feed_operator(op)?;
                        }

                        generator.finalize(input, arch, target, &source_map)
                    }
                    Architecture::Aarch64(_) => {
                        let machine = MachineARM64::new(Some(target.clone()));
                        let mut generator = FuncGen::new(
                            module,
                            target,
                            &self.config,
                            &vmoffsets,
                            memory_styles,
                            host_interrupts,
                            i,
                            &locals,
                            machine,
                            calling_convention,
                            progress_callback,
                        )?;
                        while generator.has_control_frames() {
                            generator.set_srcloc(reader.original_position() as u32);
                            let op = reader.read_operator()?;
                            generator.feed_operator(op)?;
                        }

                        generator.finalize(input, arch, target, &source_map)
                    }
                    Architecture::Riscv64(_) => {
                        let machine = MachineRiscv::new(
                            Some(target.clone()),
                            self.config.allow_experimental_unaligned_memory_accesses,
                        )?;
                        let mut generator = FuncGen::new(
                            module,
                            target,
                            &self.config,
                            &vmoffsets,
                            memory_styles,
                            host_interrupts,
                            i,
                            &locals,
                            machine,
                            calling_convention,
                            progress_callback,
                        )?;
                        while generator.has_control_frames() {
                            generator.set_srcloc(reader.original_position() as u32);
                            let op = reader.read_operator()?;
                            generator.feed_operator(op)?;
                        }

                        generator.finalize(input, arch, target, &source_map)
                    }
                    _ => unimplemented!(),
                }?;

                if let Some(progress) = progress.as_ref() {
                    progress.notify_steps(input.data.len() as u64)?;
                }

                Ok(res)
            })
            .collect::<Result<Vec<_>, CompileError>>()?;
        let function_max_stack_usage = functions
            .iter()
            .map(|output| output.maximum_stack_usage)
            .collect::<PrimaryMap<LocalFunctionIndex, Option<usize>>>();

        let module_hash = module.hash_string();
        let function_call_trampolines = module
            .signatures
            .iter()
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(
                |(sig_index, func_type)| -> Result<CompileOutput, CompileError> {
                    let kind = CompiledKind::FunctionCallTrampoline(sig_index, func_type.clone());
                    let body = gen_std_trampoline(
                        func_type,
                        target,
                        calling_convention,
                        &kind,
                        progress_callback,
                    )?;
                    if let Some(callbacks) = self.config.callbacks.as_ref() {
                        callbacks.obj_memory_buffer(&kind, &module_hash, &body.object);
                    }
                    if let Some(progress) = progress.as_ref() {
                        progress.notify_steps(WASM_TRAMPOLINE_ESTIMATED_BODY_SIZE)?;
                    }

                    Ok(body)
                },
            )
            .collect::<Result<Vec<_>, _>>()?;

        let dynamic_function_trampolines = module
            .imported_function_types()
            .enumerate()
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(
                |(index, func_type)| -> Result<CompileOutput, CompileError> {
                    let kind = CompiledKind::DynamicFunctionTrampoline(
                        FunctionIndex::from_u32(index as u32),
                        func_type.clone(),
                    );
                    // Trampoline generators only support a single result, and
                    // imported functions returning multiple values are rejected at instantiation.
                    let trampoline_type = if func_type.results().len() > 1 {
                        FunctionType::new(func_type.params(), [])
                    } else {
                        func_type.clone()
                    };
                    let body = gen_std_dynamic_import_trampoline(
                        &vmoffsets,
                        &trampoline_type,
                        target,
                        calling_convention,
                        &kind,
                        progress_callback,
                    )?;
                    if let Some(callbacks) = self.config.callbacks.as_ref() {
                        callbacks.obj_memory_buffer(&kind, &module_hash, &body.object);
                    }
                    if let Some(progress) = progress.as_ref() {
                        progress.notify_steps(WASM_TRAMPOLINE_ESTIMATED_BODY_SIZE)?;
                    }
                    Ok(body)
                },
            )
            .collect::<Result<Vec<_>, _>>()?;

        let module_hash = module.hash_string();
        compile_info.function_max_stack_usage = function_max_stack_usage;
        let compile_info_blob = compile_info.serialize().map_err(|e| {
            CompileError::Codegen(format!("cannot serialize CompileModuleInfo: {e}"))
        })?;
        let image = elf::link_module(
            pool,
            target,
            &compile_info_blob,
            functions,
            Vec::new(),
            function_call_trampolines,
            dynamic_function_trampolines,
            self.config
                .callbacks
                .as_ref()
                .map(|callbacks| callbacks.debug_dir().clone()),
            module_hash,
        )?;
        Ok(CompiledModule {
            image,
            compile_info,
            compile_info_serialized_size: compile_info_blob.len(),
        })
    }
}

impl Compiler for SinglepassCompiler {
    fn kind(&self) -> wasmer_types::CompilerKind {
        wasmer_types::CompilerKind::Singlepass
    }

    fn get_debugger(&self) -> Option<wasmer_compiler::Debugger> {
        self.config.debugger
    }

    fn host_interrupts_enabled(&self) -> bool {
        self.config.host_interrupts
    }

    fn deterministic_id(&self) -> String {
        use wasmer_compiler::DeterministicIdComponent as Component;

        let mut components = vec![Component::Singlepass];
        if self.config.enable_nan_canonicalization {
            components.push(Component::NanCanonicalization);
        }
        if self.config.allow_experimental_unaligned_memory_accesses {
            components.push(Component::ExperimentalUnalignedMemoryAccesses);
        }
        if self.host_interrupts_enabled() {
            components.push(Component::HostInterrupts);
        }
        components.extend(Component::from_debug_info_level(
            self.config.debug_info_level,
        ));

        components
            .into_iter()
            .map(|component| component.to_string())
            .collect_vec()
            .join("-")
    }

    /// Get the middlewares for this compiler
    fn get_middlewares(&self) -> &[Arc<dyn ModuleMiddleware>] {
        &self.config.middlewares
    }

    /// Compile the module using Singlepass, producing a compilation result with
    /// associated relocations.
    fn compile_module(
        &self,
        target: &Target,
        compile_info: CompileModuleInfo,
        module_translation: &ModuleTranslationState,
        function_body_inputs: PrimaryMap<LocalFunctionIndex, FunctionBodyData<'_>>,
        progress_callback: Option<&CompilationProgressCallback>,
    ) -> Result<CompiledModule, CompileError> {
        let num_threads = self.config.num_threads.get();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(num_threads)
            .build()
            .map_err(|e| {
                CompileError::Codegen(format!("failed to build rayon thread pool: {e}"))
            })?;

        pool.install(|| {
            self.compile_module_internal(
                &pool,
                target,
                compile_info,
                module_translation,
                function_body_inputs,
                progress_callback,
            )
        })
    }

    fn get_cpu_features_used(&self, cpu_features: &EnumSet<CpuFeature>) -> EnumSet<CpuFeature> {
        let used = CpuFeature::AVX
            | CpuFeature::SSE42
            | CpuFeature::LZCNT
            | CpuFeature::BMI1
            | CpuFeature::POPCNT
            // AArch64
            | CpuFeature::NEON;
        cpu_features.intersection(used)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use target_lexicon::triple;
    use wasmer_compiler::Features;
    use wasmer_types::{
        MemoryIndex, MemoryStyle, ModuleInfo, TableIndex, TableStyle, target::CpuFeature,
    };

    fn dummy_compilation_ingredients<'a>() -> (
        CompileModuleInfo,
        ModuleTranslationState,
        PrimaryMap<LocalFunctionIndex, FunctionBodyData<'a>>,
    ) {
        let compile_info = CompileModuleInfo {
            features: Features::new(),
            module: Arc::new(ModuleInfo::new()),
            memory_styles: PrimaryMap::<MemoryIndex, MemoryStyle>::new(),
            table_styles: PrimaryMap::<TableIndex, TableStyle>::new(),
            function_max_stack_usage: PrimaryMap::new(),
            data_initializers: Default::default(),
            cpu_features: 0,
            host_interrupts: false,
        };
        let module_translation = ModuleTranslationState::new();
        let function_body_inputs = PrimaryMap::<LocalFunctionIndex, FunctionBodyData<'_>>::new();
        (compile_info, module_translation, function_body_inputs)
    }

    #[test]
    fn errors_for_unsupported_targets() {
        let compiler = SinglepassCompiler::new(Singlepass::default());

        // Compile for 32bit Linux
        let linux32 = Target::new(triple!("i686-unknown-linux-gnu"), CpuFeature::for_host());
        let (info, translation, inputs) = dummy_compilation_ingredients();
        let result = compiler.compile_module(&linux32, info, &translation, inputs, None);
        match result {
            Err(CompileError::UnsupportedTarget(name)) => assert_eq!(name, "i686"),
            Err(error) => panic!("Unexpected error: {error:?}"),
            Ok(_) => panic!("Compilation unexpectedly succeeded"),
        };

        // Compile for win32
        let win32 = Target::new(triple!("i686-pc-windows-gnu"), CpuFeature::for_host());
        let (info, translation, inputs) = dummy_compilation_ingredients();
        let result = compiler.compile_module(&win32, info, &translation, inputs, None);
        match result {
            Err(CompileError::UnsupportedTarget(name)) => assert_eq!(name, "i686"), // Windows should be checked before architecture
            Err(error) => panic!("Unexpected error: {error:?}"),
            Ok(_) => panic!("Compilation unexpectedly succeeded"),
        };
    }

    #[test]
    fn rejects_targets_missing_required_cpu_features() {
        let compiler = SinglepassCompiler::new(Singlepass::default());
        let x86_64 = triple!("x86_64-unknown-linux-gnu");
        let cases = [
            (x86_64.clone(), CpuFeature::AVX.into(), "without POPCNT"),
            (x86_64, CpuFeature::POPCNT.into(), "without AVX or SSE 4.2"),
        ];

        for (triple, features, reason) in cases {
            let target = Target::new(triple, features);
            let (info, translation, inputs) = dummy_compilation_ingredients();
            match compiler.compile_module(&target, info, &translation, inputs, None) {
                Err(CompileError::UnsupportedTarget(message)) => assert!(
                    message.contains(reason),
                    "Expected UnsupportedTarget mentioning {reason:?}, got {message:?}"
                ),
                Err(error) => panic!("Expected UnsupportedTarget for {reason}, got {error:?}"),
                Ok(_) => panic!("Compilation unexpectedly succeeded for target {reason}"),
            }
        }
    }

    #[test]
    fn errors_for_unsupported_cpufeatures() {
        let compiler = SinglepassCompiler::new(Singlepass::default());
        let mut features =
            CpuFeature::AVX | CpuFeature::SSE42 | CpuFeature::LZCNT | CpuFeature::BMI1;
        // simple test
        assert!(
            compiler.get_cpu_features_used(&features).is_subset(
                CpuFeature::AVX | CpuFeature::SSE42 | CpuFeature::LZCNT | CpuFeature::BMI1
            )
        );
        // check that an AVX build don't work on SSE4.2 only host
        assert!(
            !compiler
                .get_cpu_features_used(&features)
                .is_subset(CpuFeature::SSE42 | CpuFeature::LZCNT | CpuFeature::BMI1)
        );
        // check that having a host with AVX512 doesn't change anything
        features.insert_all(CpuFeature::AVX512DQ | CpuFeature::AVX512F);
        assert!(
            compiler.get_cpu_features_used(&features).is_subset(
                CpuFeature::AVX | CpuFeature::SSE42 | CpuFeature::LZCNT | CpuFeature::BMI1
            )
        );
    }
}

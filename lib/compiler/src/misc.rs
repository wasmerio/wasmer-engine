//! A common functionality used among various compilers.

use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use std::process::{Command, Stdio};

use itertools::Itertools;
use target_lexicon::Architecture;
use wasmer_types::{
    CompileError, FunctionIndex, FunctionType, LocalFunctionIndex, SignatureIndex, Type,
};

#[cfg(not(target_arch = "wasm32"))]
use tempfile::NamedTempFile;

/// Represents the kind of compiled function or module, used for debugging and identification
/// purposes across multiple compiler backends (e.g., LLVM, Cranelift).
#[derive(Debug, Clone)]
pub enum CompiledKind {
    /// A locally-defined function in the Wasm file.
    Local(LocalFunctionIndex, String),
    /// A function call trampoline for a given signature.
    FunctionCallTrampoline(SignatureIndex, FunctionType),
    /// A dynamic function trampoline for a given imported function.
    DynamicFunctionTrampoline(FunctionIndex, FunctionType),
    /// An import function trampoline.
    ImportFunctionTrampoline(FunctionIndex, FunctionType),
    /// An entire Wasm module.
    Module,
}

/// Converts a slice of `Type` into a string signature, mapping each type to a specific character.
/// Used to represent function signatures in a compact string form.
pub fn types_to_signature(types: &[Type]) -> String {
    let tokens = types
        .iter()
        .map(|ty| match ty {
            Type::I32 => "i",
            Type::I64 => "I",
            Type::F32 => "f",
            Type::F64 => "F",
            Type::V128 => "v",
            Type::ExternRef => "e",
            Type::FuncRef => "r",
            Type::ExceptionRef => "x",
        })
        .collect_vec();
    // Apparently, LLVM has issues if the filename is too long, thus we compact it.
    tokens
        .chunk_by(|a, b| a == b)
        .map(|chunk| {
            if chunk.len() >= 8 {
                format!("{}x{}", chunk.len(), chunk[0])
            } else {
                chunk.to_owned().join("")
            }
        })
        .join("")
}

/// Sanitizes a string so it can be safely used as a filename.
fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Converts a kind into a filename, that we will use to dump
/// the contents of the IR object file to.
pub fn function_kind_to_filename(kind: &CompiledKind, suffix: &str) -> String {
    match kind {
        CompiledKind::Local(local_func_index, name) => {
            let mut name = sanitize_filename(name);

            // Limit to 255 characters to comply with common filesystem path component restrictions.
            const PATH_LIMIT: usize = 255;

            if name.len() + suffix.len() > PATH_LIMIT {
                let id_string = local_func_index.as_u32().to_string();
                name.truncate(PATH_LIMIT - id_string.len() - suffix.len() - 1);
                name.push('_');
                name.push_str(&id_string);
                name.push_str(suffix);
            } else {
                name.push_str(suffix);
            }

            debug_assert!(name.len() <= PATH_LIMIT);
            name
        }
        CompiledKind::FunctionCallTrampoline(_, func_type) => format!(
            "trampoline_call_{}_{}{suffix}",
            types_to_signature(func_type.params()),
            types_to_signature(func_type.results())
        ),
        CompiledKind::DynamicFunctionTrampoline(_, func_type) => format!(
            "trampoline_dynamic_{}_{}{suffix}",
            types_to_signature(func_type.params()),
            types_to_signature(func_type.results())
        ),
        CompiledKind::ImportFunctionTrampoline(_, func_type) => format!(
            "trampoline_import_{}_{}{suffix}",
            types_to_signature(func_type.params()),
            types_to_signature(func_type.results())
        ),
        CompiledKind::Module => "Module".to_string(),
    }
}

/// Extended methods related to a compiled function.
pub trait CompiledFunctionExt {
    /// Return a name of the function for linkage purpose.
    fn linkage_name(&self) -> String;

    /// Symbol name holding the trap information for this function.
    fn traps_name(&self) -> String {
        format!("{}.traps", self.linkage_name())
    }
}

impl CompiledFunctionExt for CompiledKind {
    fn linkage_name(&self) -> String {
        match self {
            Self::Local(index, _) => format!("f{}", index.as_u32()),
            Self::FunctionCallTrampoline(index, _) => format!("t{}", index.as_u32()),
            Self::DynamicFunctionTrampoline(index, _) => format!("dt{}", index.as_u32()),
            Self::ImportFunctionTrampoline(index, _) => format!("i{}", index.as_u32()),
            Self::Module => "Module".to_string(),
        }
    }
}

/// Saves disassembled assembly code to a file.
///
/// This function takes raw machine code bytes, disassembles them using `objdump`, and writes
/// the output to a file in the specified debug directory.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_assembly_to_file(
    arch: Architecture,
    path: PathBuf,
    body: &[u8],
) -> Result<(), CompileError> {
    use std::io::Write;
    use which::which;

    // Note objdump cannot read from stdin.
    let mut tmpfile = NamedTempFile::new()
        .map_err(|err| CompileError::Codegen(format!("cannot create temporary file: {err}")))?;
    tmpfile
        .write_all(body)
        .map_err(|err| CompileError::Codegen(format!("assembly dump write failed: {err}")))?;
    tmpfile
        .flush()
        .map_err(|err| CompileError::Codegen(format!("flush failed: {err}")))?;

    let (objdump_arch, objdump_binary) = match arch {
        Architecture::X86_64 => ("i386:x86-64", "x86_64-linux-gnu-objdump"),
        Architecture::Aarch64(..) => ("aarch64", "aarch64-linux-gnu-objdump"),
        Architecture::Riscv64(..) => ("riscv:rv64", "riscv64-linux-gnu-objdump"),
        _ => {
            return Err(CompileError::Codegen(
                "Assembly dumping is not supported for this architecture".to_string(),
            ));
        }
    };

    let bins = [objdump_binary, "objdump"];
    let objdump_binary = bins.iter().find(|bin| which(bin).is_ok());
    let Some(objdump_binary) = objdump_binary else {
        // Objdump is an optional dependency, do not fail if not present.
        return Ok(());
    };

    let command = Command::new(objdump_binary)
        .arg("-b")
        .arg("binary")
        .arg("-m")
        .arg(objdump_arch)
        .arg("-D")
        .arg(tmpfile.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();

    let Ok(command) = command else {
        // The target might not be supported, do not fail in that case.
        return Ok(());
    };

    let output = command
        .wait_with_output()
        .map_err(|err| CompileError::Codegen(format!("failed to read stdout: {err}")))?;

    std::fs::write(path, &output.stdout)
        .map_err(|err| CompileError::Codegen(format!("cannot write assembly dump file: {err}")))?;

    Ok(())
}

/// Saves disassembled assembly code to a file.
///
/// This function takes raw machine code bytes, disassembles them using `objdump`, and writes
/// the output to a file in the specified debug directory.
#[cfg(target_arch = "wasm32")]
pub fn save_assembly_to_file(
    _arch: Architecture,
    _path: PathBuf,
    _body: &[u8],
) -> Result<(), CompileError> {
    Ok(())
}

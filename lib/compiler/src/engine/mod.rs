//! The Wasmer Engine.

mod error;
#[cfg(not(target_arch = "wasm32"))]
mod resolver;
#[cfg(not(target_arch = "wasm32"))]
mod trap;
#[cfg(not(target_arch = "wasm32"))]
mod tunables;

#[cfg(not(target_arch = "wasm32"))]
mod artifact;
mod builder;
mod inner;
#[cfg(not(target_arch = "wasm32"))]
mod mapped_binary;
#[cfg(not(target_arch = "wasm32"))]
mod owned_file;
#[cfg(not(target_arch = "wasm32"))]
mod unwind;

pub use self::error::{InstantiationError, LinkError};
#[cfg(not(target_arch = "wasm32"))]
pub use self::resolver::resolve_imports;
#[cfg(not(target_arch = "wasm32"))]
pub use self::trap::*;
#[cfg(not(target_arch = "wasm32"))]
pub use self::tunables::{BaseTunables, Tunables};

#[cfg(not(target_arch = "wasm32"))]
pub use self::artifact::{AllocatedArtifact, Artifact};
pub use self::builder::EngineBuilder;
#[cfg(feature = "compiler")]
pub(crate) use self::inner::EngineCompiler;
pub use self::inner::{Engine, EngineInner};
#[cfg(not(target_arch = "wasm32"))]
pub use self::mapped_binary::{LIBCALLS_ELF, LIBCALLS_MACHO};
#[cfg(not(target_arch = "wasm32"))]
pub use self::owned_file::OwnedFile;

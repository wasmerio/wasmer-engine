use std::sync::Arc;
use thiserror::Error;
use wasmer_types::{FrameInfo, FunctionType, ImportError, TrapCode, Type};

use crate::{AsStoreMut, AsStoreRef, BackendTrap as Trap, Exception, Value};

// This type used to be exported from this module, so re-export for
// backwards compatibility.
pub use wasmer_types::error::AtomicsError;

/// The WebAssembly.LinkError object indicates an error during
/// module instantiation (besides traps from the start function).
///
/// This is based on the [link error][link-error] API.
///
/// [link-error]: https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/WebAssembly/LinkError
#[derive(Debug, Clone, Error)]
#[error("Link error: {0}")]
pub enum LinkError {
    /// An error occurred when checking the import types.
    #[error("Error while importing {0:?}.{1:?}: {2}")]
    Import(String, String, ImportError),

    /// A trap occurred during linking.
    #[error("RuntimeError occurred during linking: {0}")]
    Trap(#[source] RuntimeError),
    /// Insufficient resources available for linking.
    #[error("Insufficient resources: {0}")]
    Resource(String),
}

/// An error while instantiating a module.
///
/// This is not a common WebAssembly error, however
/// we need to differentiate from a `LinkError` (an error
/// that happens while linking, on instantiation), a
/// Trap that occurs when calling the WebAssembly module
/// start function, and an error when initializing the user's
/// host environments.
#[derive(Debug, Clone, Error)]
pub enum InstantiationError {
    /// A linking occurred during instantiation.
    #[error(transparent)]
    Link(LinkError),

    /// A runtime error occurred while invoking the start function
    #[error(transparent)]
    Start(RuntimeError),

    /// The module was compiled with a CPU feature that is not available on
    /// the current host.
    #[error("missing required CPU features: {0:?}")]
    CpuFeature(String),

    /// The module was built by another compiler than the modules already
    /// instantiated in the [`Store`][super::Store].
    #[error("cannot instantiate a module built by {module} in a store that runs {store} modules")]
    DifferentCompilers {
        /// The compiler of the modules in the store.
        store: wasmer_types::CompilerKind,
        /// The compiler of the module.
        module: wasmer_types::CompilerKind,
    },

    /// Import from a different [`Store`][super::Store].
    /// This error occurs when an import from a different store is used.
    #[error("cannot mix imports from different stores")]
    DifferentStores,

    /// Import from a different Store.
    /// This error occurs when an import from a different store is used.
    #[error("incorrect OS or architecture")]
    DifferentArchOS,
}

/// A struct representing an aborted instruction execution, with a message
/// indicating the cause.
#[derive(Clone)]
pub struct RuntimeError {
    pub(crate) inner: Arc<RuntimeErrorInner>,
}

#[derive(Debug)]
struct RuntimeStringError {
    details: String,
}

impl RuntimeStringError {
    fn new(msg: String) -> Self {
        Self { details: msg }
    }
}

impl std::fmt::Display for RuntimeStringError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.details)
    }
}

impl std::error::Error for RuntimeStringError {
    fn description(&self) -> &str {
        &self.details
    }
}

pub(crate) struct RuntimeErrorInner {
    /// The source error
    pub(crate) source: Trap,
    /// The trap code (if any)
    trap_code: Option<TrapCode>,
    /// The reconstructed Wasm trace (from the native trace and the `GlobalFrameInfo`).
    wasm_trace: Vec<FrameInfo>,
}

impl RuntimeError {
    /// Creates a new generic `RuntimeError` with the given `message`.
    ///
    /// # Example
    /// ```
    /// let trap = wasmer_engine::RuntimeError::new("unexpected error");
    /// assert_eq!("unexpected error", trap.message());
    /// ```
    pub fn new<I: Into<String>>(message: I) -> Self {
        let msg = message.into();
        let source = RuntimeStringError::new(msg);
        Self::user(Box::new(source))
    }

    /// Creates `RuntimeError` from an error and a WasmTrace
    ///
    /// # Example
    /// ```ignore
    /// let wasm_trace = vec![wasmer_types::FrameInfo::new(
    ///   "my_module".to_string(),
    ///   0,
    ///   Some("my_function".to_string()),
    ///   0.into(),
    ///   2.into()
    /// )];
    /// let trap = wasmer_engine::RuntimeError::new_from_source(my_error, wasm_trace, None);
    /// assert_eq!("unexpected error", trap.message());
    /// ```
    pub fn new_from_source(
        source: Trap,
        wasm_trace: Vec<FrameInfo>,
        trap_code: Option<TrapCode>,
    ) -> Self {
        Self {
            inner: Arc::new(RuntimeErrorInner {
                source,
                wasm_trace,
                trap_code,
            }),
        }
    }

    /// Creates a custom user Error.
    ///
    /// This error object can be passed through Wasm frames and later retrieved
    /// using the `downcast` method.
    pub fn user(error: Box<dyn std::error::Error + Send + Sync>) -> Self {
        match error.downcast::<Self>() {
            Ok(err) => *err,
            Err(error) => error.into(),
        }
    }

    /// Creates a `RuntimeError` containing an exception.
    ///
    /// If this error is returned from an imported function, the exception
    /// will be thrown in the WebAssembly code instead of the usual trapping.
    // Only `sys` has exceptions to raise.
    #[cfg_attr(not(feature = "sys"), allow(unused_variables))]
    pub fn exception(ctx: &impl AsStoreRef, exception: Exception) -> Self {
        let exnref = exception.vm_exceptionref();
        let store = ctx.as_store_ref();
        match store.inner.objects {
            #[cfg(feature = "sys")]
            crate::StoreObjects::Sys(ref store_objects) => {
                crate::backend::sys::vm::Trap::uncaught_exception(
                    exnref.unwrap_sys_ref().clone(),
                    store_objects,
                )
                .into()
            }
            _ => panic!("exceptions are only supported in the `sys` backend"),
        }
    }

    /// Returns a reference the `message` stored in `Trap`.
    pub fn message(&self) -> String {
        if let Some(trap_code) = self.inner.trap_code {
            trap_code.message().to_string()
        } else {
            self.inner.source.to_string()
        }
    }

    /// Returns a list of function frames in WebAssembly code that led to this
    /// trap happening.
    pub fn trace(&self) -> &[FrameInfo] {
        &self.inner.wasm_trace
    }

    /// Returns the trap code, if the error is a trap, without consuming it.
    ///
    /// The V8 and JavaScript backends do not tell which trap a guest hit: on
    /// them a trap of the guest has no code.
    ///
    /// # Example
    ///
    /// ```
    /// # use wasmer_engine::{imports, Instance, Module, Store, TrapCode};
    /// # let mut store = Store::default();
    /// let module = Module::new(&store, r#"(module (func (export "fail") unreachable))"#).unwrap();
    /// let instance = Instance::new(&mut store, &module, &imports! {}).unwrap();
    /// let fail = instance.exports.get_function("fail").unwrap();
    ///
    /// let error = fail.call(&mut store, &[]).unwrap_err();
    /// # #[cfg(all(feature = "sys", not(feature = "v8-default")))]
    /// assert_eq!(error.trap_code(), Some(TrapCode::UnreachableCodeReached));
    /// // The error is still there to report.
    /// assert!(error.message().contains("unreachable"));
    /// ```
    pub fn trap_code(&self) -> Option<TrapCode> {
        self.inner.trap_code
    }

    /// Returns trap code, if it's a Trap
    pub fn to_trap(self) -> Option<TrapCode> {
        self.trap_code()
    }

    // /// Returns trap code, if it's a Trap
    // pub fn to_source(self) -> &'static Trap {
    //     &self.inner.as_ref().source
    // }

    /// Attempts to downcast the `RuntimeError` to a concrete type.
    pub fn downcast<T: std::error::Error + 'static>(self) -> Result<T, Self> {
        match Arc::try_unwrap(self.inner) {
            Ok(inner) if inner.source.is::<T>() => Ok(inner.source.downcast::<T>().unwrap()),
            Ok(inner) => Err(Self {
                inner: Arc::new(inner),
            }),
            Err(inner) => Err(Self { inner }),
        }
    }

    /// Attempts to downcast the `RuntimeError` to a concrete type.
    pub fn downcast_ref<T: std::error::Error + 'static>(&self) -> Option<&T> {
        self.inner.as_ref().source.downcast_ref::<T>()
    }

    /// Returns true if the `RuntimeError` is the same as T
    pub fn is<T: std::error::Error + 'static>(&self) -> bool {
        self.inner.source.is::<T>()
    }

    /// Returns true if the `RuntimeError` is an uncaught exception.
    pub fn is_exception(&self) -> bool {
        self.inner.source.is_exception()
    }

    /// If the `RuntimeError` is an uncaught exception, returns it.
    pub fn to_exception(&self) -> Option<Exception> {
        self.inner.source.to_exception()
    }

    /// Returns a displayable version of the `RuntimeError` that also shows exception payloads.
    pub fn display<'a>(&'a self, store: &'a mut impl AsStoreMut) -> RuntimeErrorDisplay<'a> {
        if let Some(exception) = self.to_exception() {
            RuntimeErrorDisplay::Exception(exception.payload(store), self.trace())
        } else {
            RuntimeErrorDisplay::Other(self)
        }
    }

    /// Write the WASM trace to the given formatter, if we have one.
    pub fn write_trace(trace: &[FrameInfo], f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if trace.is_empty() {
            return Ok(());
        }
        for frame in trace.iter() {
            let name = frame.module_name();
            let func_index = frame.func_index();
            writeln!(f)?;
            write!(f, "    at ")?;
            match frame.function_name() {
                Some(name) => {
                    #[cfg(feature = "demangle")]
                    write!(f, "{}", symbolic_demangle::demangle(name))?;
                    #[cfg(not(feature = "demangle"))]
                    write!(f, "{name}")?;
                }
                None => write!(f, "<unnamed>")?,
            }
            write!(
                f,
                " ({}[{}]:0x{:x})",
                name,
                func_index,
                frame.module_offset()
            )?;
        }
        Ok(())
    }

    #[cfg(feature = "async")]
    pub(crate) fn from_dyn(err: Box<dyn std::error::Error + Send + Sync>) -> Self {
        match err.downcast::<Self>() {
            Ok(runtime_error) => *runtime_error,
            Err(error) => Trap::user(error),
        }
    }
}

impl std::fmt::Debug for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeError")
            .field("source", &self.inner.source)
            .field("wasm_trace", &self.inner.wasm_trace)
            .finish()
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RuntimeError: {}", self.message())?;
        Self::write_trace(self.trace(), f)
    }
}

/// A displayable version of the `RuntimeError` that also shows exception payloads.
pub enum RuntimeErrorDisplay<'a> {
    /// The error is an uncaught exception, with its payload and trace.
    Exception(Vec<Value>, &'a [FrameInfo]),
    /// The error is not an exception, just display it.
    Other(&'a RuntimeError),
}

impl std::fmt::Display for RuntimeErrorDisplay<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuntimeErrorDisplay::Exception(payload, trace) => {
                write!(f, "Uncaught exception")?;
                if !payload.is_empty() {
                    write!(f, " with payload: {payload:?}")?;
                }
                RuntimeError::write_trace(trace, f)
            }
            RuntimeErrorDisplay::Other(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.inner.source.source()
    }
}

impl From<Box<dyn std::error::Error + Send + Sync>> for RuntimeError {
    fn from(error: Box<dyn std::error::Error + Send + Sync>) -> Self {
        match error.downcast::<Self>() {
            // The error is already a RuntimeError, we return it directly
            Ok(runtime_error) => *runtime_error,
            Err(error) => Trap::user(error),
        }
    }
}

/// An error creating a [`Global`](crate::Global) or setting its value.
///
/// It converts into a [`RuntimeError`], which a host function can return it
/// as, and which gives it back with [`RuntimeError::downcast_ref`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum GlobalError {
    /// The value is a reference of another [`Store`](crate::Store).
    #[error("cross-`Store` values are not supported")]
    DifferentStores,
    /// The global is immutable.
    #[error("Attempted to set an immutable global")]
    Immutable,
    /// The value is not of the type of the global.
    #[error("Attempted to operate on a global of type {expected} as a global of type {found}")]
    TypeMismatch {
        /// The type of the global.
        expected: Type,
        /// The type of the value.
        found: Type,
    },
    /// The backend of the store has no global of this value: an `externref`
    /// on `v8`, a `v128` on `js`.
    #[error("{0}")]
    Unsupported(String),
    /// Another error of the backend of the store.
    #[error("{0}")]
    Generic(String),
}

impl From<GlobalError> for RuntimeError {
    fn from(error: GlobalError) -> Self {
        Self::user(Box::new(error))
    }
}

/// An error creating a [`Table`](crate::Table) or changing its elements.
///
/// It converts into a [`RuntimeError`], which a host function can return it
/// as, and which gives it back with [`RuntimeError::downcast_ref`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum TableError {
    /// The value or the other table is of another [`Store`](crate::Store).
    #[error("cross-`Store` values are not supported")]
    DifferentStores,
    /// The value is not of the type of the elements of the table.
    #[error("a table of {expected} cannot hold a value of type {found}")]
    TypeMismatch {
        /// The type of the elements of the table.
        expected: Type,
        /// The type of the value.
        found: Type,
    },
    /// The `len` elements at `index` are not all in a table of `size`
    /// elements.
    #[error("{len} elements at index {index} are out of bounds of a table of {size} elements")]
    OutOfBounds {
        /// The index of the first element.
        index: u32,
        /// The number of elements.
        len: u32,
        /// The number of elements in the table.
        size: u32,
    },
    /// The table cannot grow by `delta` elements: it would exceed its
    /// maximum.
    #[error("failed to grow table by `{delta}`: its current size is {current} elements")]
    CouldNotGrow {
        /// The number of elements in the table.
        current: u32,
        /// The number of elements to grow it by.
        delta: u32,
    },
    /// The element at `index` is null, where a function was asked for.
    #[error("the table element at index {index} is null")]
    NullElement {
        /// The index of the element.
        index: u32,
    },
    /// The function in the table is not of the type it was asked as.
    #[error(transparent)]
    FunctionType(#[from] FunctionTypeError),
    /// The backend of the store does not have this operation, or no table of
    /// this value.
    #[error("{0}")]
    Unsupported(String),
    /// Another error of the backend of the store.
    #[error("{0}")]
    Generic(String),
}

impl From<TableError> for RuntimeError {
    fn from(error: TableError) -> Self {
        Self::user(Box::new(error))
    }
}

/// The error of [`Function::typed`](crate::Function::typed): the function
/// does not have the type it was asked as.
///
/// It converts into a [`RuntimeError`], which a host function can return it
/// as, and which gives it back with [`RuntimeError::downcast_ref`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("the function has type `{expected}`, not the type `{found}` it was asked as")]
pub struct FunctionTypeError {
    /// The type of the function.
    pub expected: FunctionType,
    /// The type the function was asked as: the `Args` and `Rets` of the
    /// [`TypedFunction`](crate::TypedFunction).
    pub found: FunctionType,
}

impl From<FunctionTypeError> for RuntimeError {
    fn from(error: FunctionTypeError) -> Self {
        Self::user(Box::new(error))
    }
}

/// An error creating a [`Tag`](crate::Tag).
///
/// It converts into a [`RuntimeError`], which a host function can return it
/// as, and which gives it back with [`RuntimeError::downcast_ref`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum TagError {
    /// The backend of the store has no tag of these parameters.
    #[error("{0}")]
    Unsupported(String),
    /// Another error of the backend of the store.
    #[error("{0}")]
    Generic(String),
}

impl From<TagError> for RuntimeError {
    fn from(error: TagError) -> Self {
        Self::user(Box::new(error))
    }
}

/// An error creating an [`Exception`](crate::Exception).
///
/// It converts into a [`RuntimeError`], which a host function can return it
/// as, and which gives it back with [`RuntimeError::downcast_ref`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ExceptionError {
    /// The tag or a value of the payload is of another
    /// [`Store`](crate::Store).
    #[error("cross-`Store` values are not supported")]
    DifferentStores,
    /// The payload does not have one value of the type of each parameter of
    /// the tag.
    #[error("the tag takes values of types {expected:?}, but the payload has types {found:?}")]
    PayloadMismatch {
        /// The types of the parameters of the tag.
        expected: Vec<Type>,
        /// The types of the values of the payload.
        found: Vec<Type>,
    },
    /// The backend of the store has no exceptions, or none of this payload.
    #[error("{0}")]
    Unsupported(String),
}

impl From<ExceptionError> for RuntimeError {
    fn from(error: ExceptionError) -> Self {
        Self::user(Box::new(error))
    }
}

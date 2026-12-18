//! Data types, functions and traits for `sys` runtime's `Instance` implementation.

use crate::{
    Extern, error::InstantiationError, exports::Exports, imports::Imports, module::Module,
    store::AsStoreMut,
};
use wasmer_vm::{StoreHandle, VMInstance};

#[derive(Clone, PartialEq, Eq)]
/// A WebAssembly `instance` in the `sys` runtime.
pub struct Instance {
    _handle: StoreHandle<VMInstance>,
}

impl From<wasmer_compiler::InstantiationError> for InstantiationError {
    fn from(other: wasmer_compiler::InstantiationError) -> Self {
        match other {
            wasmer_compiler::InstantiationError::Link(e) => Self::Link(e.into()),
            wasmer_compiler::InstantiationError::Start(e) => Self::Start(e.into()),
            wasmer_compiler::InstantiationError::CpuFeature(e) => Self::CpuFeature(e),
            wasmer_compiler::InstantiationError::DifferentCompilers { store, module } => {
                Self::DifferentCompilers { store, module }
            }
        }
    }
}

impl Instance {
    #[allow(clippy::result_large_err)]
    pub(crate) fn new(
        store: &mut impl AsStoreMut,
        module: &Module,
        imports: &Imports,
    ) -> Result<(Self, Exports), InstantiationError> {
        let externs = imports
            .imports_for_module(module)
            .map_err(InstantiationError::Link)?;
        let handle = module.as_sys().instantiate(store, &externs)?;
        let exports = Self::get_exports(store, module, &handle);
        let instance = Self { _handle: handle };

        Ok((instance, exports))
    }

    #[allow(clippy::result_large_err)]
    pub(crate) fn new_by_index(
        store: &mut impl AsStoreMut,
        module: &Module,
        externs: &[Extern],
    ) -> Result<(Self, Exports), InstantiationError> {
        let externs = externs.to_vec();
        let handle = module.as_sys().instantiate(store, &externs)?;
        let exports = Self::get_exports(store, module, &handle);
        let instance = Self { _handle: handle };

        Ok((instance, exports))
    }

    fn get_exports(
        store: &mut impl AsStoreMut,
        module: &Module,
        handle: &StoreHandle<VMInstance>,
    ) -> Exports {
        // Directly go through `Module::exports()` so that we don't create an intermediate `ExportType`
        // per export!
        module
            .as_sys()
            .info()
            .exports
            .iter()
            .map(|(name, index)| {
                let mut store_mut = store.as_store_mut();
                let objects = store_mut.objects_mut().as_sys_mut();
                let export = handle.get_mut(objects).lookup_by_declaration(*index);
                let extern_ = Extern::from_vm_extern(store, crate::vm::VMExtern::Sys(export));
                (name.clone(), extern_)
            })
            .collect::<Exports>()
    }
}

#[cfg(test)]
mod send_test {
    use super::*;

    // Only here to statically ensure that `Instance` is `Send`.
    // Will fail to compile otherwise.
    #[allow(dead_code)]
    fn instance_is_send(inst: Instance) {
        fn is_send(t: impl Send) {
            let _ = t;
        }

        is_send(inst);
    }
}

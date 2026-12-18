use js_sys::WebAssembly;

use wasmer_types::ExternType;

use crate::{
    AsStoreMut, BackendInstance, Exports, Extern, Function, Imports, InstantiationError, Module,
    js::{
        utils::{convert::AsJs, js_handle::JsHandle},
        vm::VMInstance,
    },
};

#[derive(Clone, PartialEq, Eq)]
/// A WebAssembly `instance` in `js`.
pub struct Instance {
    pub(crate) _handle: JsHandle<VMInstance>,
}

// Instance can't be Send in js because it doesn't support `structuredClone`
// https://developer.mozilla.org/en-US/docs/Web/API/structuredClone
// unsafe impl Send for Instance {}

impl Instance {
    pub(crate) fn new(
        mut store: &mut impl AsStoreMut,
        module: &Module,
        imports: &Imports,
    ) -> Result<(Self, Exports), InstantiationError> {
        let instance = module
            .as_js()
            .instantiate(&mut store, imports)
            .map_err(InstantiationError::Start)?;

        Self::from_module_and_instance(store, module, instance)
    }

    pub(crate) fn new_by_index(
        store: &mut impl AsStoreMut,
        module: &Module,
        externs: &[Extern],
    ) -> Result<(Self, Exports), InstantiationError> {
        let mut imports = Imports::new();
        for (import_ty, extern_ty) in module.imports().zip(externs.iter()) {
            let (module, name, _) = import_ty.into_parts();
            imports.define(module, name, extern_ty.clone());
        }
        Self::new(store, module, &imports)
    }

    /// Creates a Wasmer `Instance` from a Wasmer `Module` and a WebAssembly Instance
    pub(crate) fn from_module_and_instance(
        store: &mut impl AsStoreMut,
        module: &Module,
        instance: WebAssembly::Instance,
    ) -> Result<(Self, Exports), InstantiationError> {
        let js_module = module.as_js();
        let mut values = js_module.export_values(&instance).into_iter();
        let mut exports = Exports::new();
        js_module.for_each_export_type(&mut |name, extern_type| {
            let js_export = values.next().expect("a value for each export");
            let extern_ = match extern_type {
                ExternType::Function(function_type) => {
                    Function::from_export_jsvalue(&mut *store, function_type, &js_export).map(Extern::Function)
                }
                _ => Extern::from_jsvalue(&mut *store, extern_type, &js_export),
            }
            .map_err(wasm_bindgen::JsValue::from)
            .unwrap();
            exports.insert(name, extern_);
        });

        let instance = Self {
            _handle: JsHandle::new(instance),
        };

        Ok((instance, exports))
    }
}

impl crate::Instance {
    /// Consume [`self`] into [`crate::backend::js::instance::Instance`].
    pub fn into_js(self) -> crate::backend::js::instance::Instance {
        match self._inner {
            BackendInstance::Js(s) => s,
            _ => panic!("Not a `js` global!"),
        }
    }

    /// Convert a reference to [`self`] into a reference to [`crate::backend::js::instance::Instance`].
    pub fn as_js(&self) -> &crate::backend::js::instance::Instance {
        match self._inner {
            BackendInstance::Js(ref s) => s,
            _ => panic!("Not a `js` global!"),
        }
    }

    /// Convert a mutable reference to [`self`] into a mutable reference to [`crate::backend::js::instance::Instance`].
    pub fn as_js_mut(&mut self) -> &mut crate::backend::js::instance::Instance {
        match self._inner {
            BackendInstance::Js(ref mut s) => s,
            _ => panic!("Not a `js` global!"),
        }
    }
}

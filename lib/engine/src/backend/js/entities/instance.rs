use std::sync::Arc;

use js_sys::WebAssembly;

use wasmer_types::ExternType;

use crate::{
    AsStoreMut, BackendInstance, Exports, Extern, Function, Imports, InstantiationError, Module,
    exports::ExportSource,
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

/// The exported functions of an instance, made as they are looked up.
struct ExportedFunctions {
    exports: JsHandle<js_sys::Object>,
    module: Module,
}

// As for `VMFunction`: the handle checks that it is used on its own thread.
unsafe impl Send for ExportedFunctions {}
unsafe impl Sync for ExportedFunctions {}

impl ExportedFunctions {
    fn get(&self, name: &str) -> wasm_bindgen::JsValue {
        // Annotation is here to prevent spurious IDE warnings.
        #[allow(unused_unsafe)]
        unsafe {
            js_sys::Reflect::get(&self.exports, &name.into()).unwrap()
        }
    }
}

impl ExportSource for ExportedFunctions {
    fn make(&self, name: &str) -> Extern {
        let Some(ExternType::Function(function_type)) =
            self.module.as_js().parsed_export_type(name)
        else {
            unreachable!("only functions of a parsed type are made lazily");
        };
        Function::from_export_jsvalue(&function_type, &self.get(name))
            .map(Extern::Function)
            .map_err(wasm_bindgen::JsValue::from)
            .unwrap()
    }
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
            imports.define(import_ty.module(), import_ty.name(), extern_ty.clone());
        }
        Self::new(store, module, &imports)
    }

    /// Creates a Wasmer `Instance` from a Wasmer `Module` and a WebAssembly Instance
    pub(crate) fn from_module_and_instance(
        store: &mut impl AsStoreMut,
        module: &Module,
        instance: WebAssembly::Instance,
    ) -> Result<(Self, Exports), InstantiationError> {
        let functions = Arc::new(ExportedFunctions {
            exports: JsHandle::new(instance.exports()),
            module: module.clone(),
        });
        let extern_of = |store: &mut _, name: &str, extern_type: &ExternType| {
            let js_export = functions.get(name);
            match extern_type {
                ExternType::Function(function_type) => {
                    Function::from_export_jsvalue(function_type, &js_export).map(Extern::Function)
                }
                _ => Extern::from_jsvalue(store, extern_type, &js_export),
            }
            .map_err(wasm_bindgen::JsValue::from)
            .unwrap()
        };

        let js_module = module.as_js();
        let mut exports = Exports::lazy(module.exports().len(), functions.clone());
        match js_module.parsed_exports() {
            // A function is made when it is first looked up: a module can
            // export thousands of them, and few are ever used.
            Some(parsed) => {
                js_module.annotate_exported_functions(&functions.exports);
                for (name, is_function) in parsed {
                    if is_function {
                        exports.insert_lazy(name);
                    } else {
                        let extern_type = js_module.parsed_export_type(name).unwrap();
                        exports.insert(name, extern_of(&mut *store, name, &extern_type));
                    }
                }
            }
            None => {
                for export_type in module.exports() {
                    let name = export_type.name();
                    exports.insert(name, extern_of(&mut *store, name, export_type.ty()));
                }
            }
        }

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

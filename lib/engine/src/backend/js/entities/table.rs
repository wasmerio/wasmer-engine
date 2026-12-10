use crate::{
    AsStoreMut, AsStoreRef, BackendTable, RuntimeError, TableError, TypedFunction, Value,
    WasmTypeList,
    entities::table::{range_end, typed_element},
    js::vm::{VMFunction, VMTable},
    vm::{VMExtern, VMExternTable},
};
use wasm_bindgen::{JsCast, JsValue};
use wasmer_types::{FunctionType, TableType, Type};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub(crate) handle: VMTable,
}

// Table can't be Send in js because it doesn't support `structuredClone`
// https://developer.mozilla.org/en-US/docs/Web/API/structuredClone
// unsafe impl Send for Table {}

/// The error of an exception that JavaScript threw.
fn js_error(exception: JsValue) -> TableError {
    TableError::Generic(RuntimeError::from(exception).message())
}

fn set_table_item(table: &VMTable, item_index: u32, item: &JsValue) -> Result<(), TableError> {
    range_end(item_index, 1, table.table.length())?;
    table.table.set_raw(item_index, item).map_err(js_error)
}

fn get_table_item(store: &mut impl AsStoreMut, val: Value) -> Result<JsValue, TableError> {
    if !val.is_from_store(store) {
        return Err(TableError::DifferentStores);
    }
    match val {
        Value::FuncRef(Some(ref func)) => Ok(func.as_js().handle.function.clone().into_inner().into()),
        Value::FuncRef(None) | Value::ExternRef(None) => Ok(JsValue::null()),
        Value::ExternRef(Some(ref reference)) => match &reference.0 {
            crate::BackendExternRef::Js(reference) => Ok(reference.as_js_value()),
            #[allow(unreachable_patterns)]
            _ => Err(TableError::Unsupported(
                "cannot pass an externref across backends".to_owned(),
            )),
        },
        _ => unimplemented!("The {val:?} is not yet supported"),
    }
}

/// A function the engine gave no signature for, as `() -> ()`: what
/// [`Table::get`] always said of one. The signature is not written on the
/// JavaScript function, which every handle to it shares: a guess there would
/// read as the function's real signature from then on.
fn untyped_function(function: js_sys::Function) -> VMFunction {
    VMFunction {
        function: crate::js::utils::js_handle::JsHandle::new(function),
        ty: FunctionType::new(vec![], vec![]),
    }
}

/// Whether Wasmer knows the signature of `function`, which came out of a
/// table: it is written on its JavaScript function.
fn has_known_signature(function: &crate::Function) -> bool {
    VMFunction::type_from_js(&function.as_js().handle.function).is_some()
}

impl Table {
    pub fn new(
        store: &mut impl AsStoreMut,
        ty: TableType,
        init: Value,
    ) -> Result<Self, TableError> {
        let mut store = store;
        let descriptor = js_sys::Object::new();
        js_sys::Reflect::set(&descriptor, &"initial".into(), &ty.minimum().into())
            .map_err(js_error)?;
        if let Some(max) = ty.maximum() {
            js_sys::Reflect::set(&descriptor, &"maximum".into(), &max.into()).map_err(js_error)?;
        }
        let element = match ty.ty() {
            Type::FuncRef => "anyfunc",
            Type::ExternRef => "externref",
            other => {
                return Err(TableError::Unsupported(format!(
                    "{other:?} is not a valid JavaScript table element type"
                )));
            }
        };
        js_sys::Reflect::set(&descriptor, &"element".into(), &element.into()).map_err(js_error)?;

        let initial_value = get_table_item(&mut store, init)?;
        let js_table = js_sys::WebAssembly::Table::new_with_value(&descriptor, initial_value)
            .map_err(js_error)?;
        let table = VMTable::new(js_table, ty);

        Ok(Self { handle: table })
    }

    pub fn to_vm_extern(&self) -> VMExtern {
        VMExtern::Js(crate::js::vm::VMExtern::Table(self.handle.clone()))
    }

    pub fn ty(&self, _store: &impl AsStoreRef) -> TableType {
        self.handle.ty
    }

    pub fn get(&self, store: &mut impl AsStoreMut, index: u32) -> Option<Value> {
        let value = self.handle.table.get_raw(index).ok()?;
        if value.is_null() {
            return Some(match self.handle.ty.ty() {
                Type::FuncRef => Value::FuncRef(None),
                Type::ExternRef => Value::ExternRef(None),
                _ => return None,
            });
        }
        match self.handle.ty.ty() {
            Type::FuncRef => {
                let func = value.dyn_into::<js_sys::Function>().ok()?;
                let vm_function = match VMFunction::type_from_js(&func) {
                    Some(ty) => VMFunction::new(func, ty),
                    None => untyped_function(func),
                };
                let function = crate::Function::from_vm_extern(
                    store,
                    crate::vm::VMExternFunction::Js(vm_function),
                );
                Some(Value::FuncRef(Some(function)))
            }
            Type::ExternRef => Some(Value::ExternRef(Some(crate::ExternRef(
                crate::BackendExternRef::Js(
                    crate::backend::js::entities::external::ExternRef::from_js_value(store, value),
                ),
            )))),
            _ => None,
        }
    }

    /// Fails for a function that carries no signature, which [`Table::get`]
    /// gives as a `() -> ()` one: that guess is not checked against `Args`
    /// and `Rets`, or a function of any signature would pass as `() -> ()`.
    pub fn get_typed_function<Args, Rets>(
        &self,
        store: &mut impl AsStoreMut,
        index: u32,
    ) -> Result<TypedFunction<Args, Rets>, TableError>
    where
        Args: WasmTypeList,
        Rets: WasmTypeList,
    {
        let element = self.get(store, index);
        if let Some(Value::FuncRef(Some(function))) = &element
            && !has_known_signature(function)
        {
            return Err(TableError::Unsupported(format!(
                "the signature of the function at table index {index} is unknown"
            )));
        }
        typed_element(store, self.ty(store), self.size(store), index, element)
    }

    pub fn set(
        &self,
        store: &mut impl AsStoreMut,
        index: u32,
        val: Value,
    ) -> Result<(), TableError> {
        let item = get_table_item(store, val)?;
        set_table_item(&self.handle, index, &item)
    }

    pub fn size(&self, _store: &impl AsStoreRef) -> u32 {
        self.handle.table.length()
    }

    pub fn grow(
        &self,
        store: &mut impl AsStoreMut,
        delta: u32,
        init: Value,
    ) -> Result<u32, TableError> {
        let initial_value = get_table_item(store, init)?;
        let current = self.handle.table.length();
        // JavaScript throws a `RangeError` for a table that cannot grow, and
        // a `TypeError` for a value that the table cannot hold.
        self.handle
            .table
            .grow_with_value(delta, initial_value)
            .map_err(|exception| {
                if exception.is_instance_of::<js_sys::RangeError>() {
                    TableError::CouldNotGrow { current, delta }
                } else {
                    js_error(exception)
                }
            })
    }

    pub fn fill(
        &self,
        store: &mut impl AsStoreMut,
        dst_index: u32,
        val: Value,
        len: u32,
    ) -> Result<(), TableError> {
        let end = range_end(dst_index, len, self.size(store))?;
        let item = get_table_item(store, val)?;
        for index in dst_index..end {
            set_table_item(&self.handle, index, &item)?;
        }
        Ok(())
    }

    pub fn copy(
        _store: &mut impl AsStoreMut,
        _dst_table: &Self,
        _dst_index: u32,
        _src_table: &Self,
        _src_index: u32,
        _len: u32,
    ) -> Result<(), TableError> {
        unimplemented!("Table.copy is not natively supported in Javascript");
    }

    pub(crate) fn from_vm_extern(_store: &mut impl AsStoreMut, vm_extern: VMExternTable) -> Self {
        Self {
            handle: vm_extern.unwrap_js(),
        }
    }

    pub fn is_from_store(&self, _store: &impl AsStoreRef) -> bool {
        true
    }
}

impl crate::Table {
    /// Consume [`self`] into [`crate::backend::js::table::Table`].
    pub fn into_js(self) -> crate::backend::js::table::Table {
        match self.0 {
            BackendTable::Js(s) => s,
            _ => panic!("Not a `js` table!"),
        }
    }

    /// Convert a reference to [`self`] into a reference [`crate::backend::js::table::Table`].
    pub fn as_js(&self) -> &crate::backend::js::table::Table {
        match &self.0 {
            BackendTable::Js(s) => s,
            _ => panic!("Not a `js` table!"),
        }
    }

    /// Convert a mutable reference to [`self`] into a mutable reference [`crate::backend::js::table::Table`].
    pub fn as_js_mut(&mut self) -> &mut crate::backend::js::table::Table {
        match &mut self.0 {
            BackendTable::Js(s) => s,
            _ => panic!("Not a `js` table!"),
        }
    }
}

impl crate::BackendTable {
    /// Consume [`self`] into [`crate::backend::js::table::Table`].
    pub fn into_js(self) -> crate::backend::js::table::Table {
        match self {
            Self::Js(s) => s,
            _ => panic!("Not a `js` table!"),
        }
    }

    /// Convert a reference to [`self`] into a reference [`crate::backend::js::table::Table`].
    pub fn as_js(&self) -> &crate::backend::js::table::Table {
        match self {
            Self::Js(s) => s,
            _ => panic!("Not a `js` table!"),
        }
    }

    /// Convert a mutable reference to [`self`] into a mutable reference [`crate::backend::js::table::Table`].
    pub fn as_js_mut(&mut self) -> &mut crate::backend::js::table::Table {
        match self {
            Self::Js(s) => s,
            _ => panic!("Not a `js` table!"),
        }
    }
}

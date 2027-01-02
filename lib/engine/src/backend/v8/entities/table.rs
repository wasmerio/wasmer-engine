//! Data types, functions and traits for `v8` runtime's `Table` implementation.
use std::collections::BTreeMap;

use wasmer_types::{TableType, StoreId};

use crate::{
    AsStoreMut, AsStoreRef, BackendTable, Extern, TableError, TypedFunction, Value, WasmTypeList,
    entities::table::{range_end, typed_element},
    v8::{
        bindings::{self, *},
        utils::convert::{IntoCApiType, IntoCApiValue, IntoWasmerValue},
        vm::VMTable,
    },
    vm::{VMExtern, VMExternTable},
};

use super::{check_isolate, check_owner};

#[derive(Debug, Clone, PartialEq, Eq)]
/// A WebAssembly `table` in the `v8` runtime.
pub struct Table {
    pub(crate) handle: VMTable,
    /// The store it belongs to: V8 does not know.
    pub(crate) store_id: StoreId,
    /// The type it was made with. Its minimum is not the current size.
    declared: TableType,
}

unsafe impl Send for Table {}
unsafe impl Sync for Table {}

impl Table {
    pub(crate) fn type_to_v8(ty: TableType) -> *mut wasm_tabletype_t {
        let valtype = unsafe { wasm_valtype_new(ty.ty().into_ct()) };

        let limits = Box::into_raw(Box::new(wasm_limits_t {
            min: ty.minimum(),
            max: ty.maximum().unwrap_or(wasm_limits_max_default),
            shared: false,
        }));

        unsafe { wasm_tabletype_new(valtype, limits) }
    }

    pub fn new(
        store: &mut impl AsStoreMut,
        ty: TableType,
        init: Value,
    ) -> Result<Self, TableError> {
        check_isolate(store);
        if !init.is_from_store(store) {
            return Err(TableError::DifferentStores);
        }
        let store_mut = store.as_store_mut();
        let v8_store = store_mut.inner.store.as_v8();

        let engine = store_mut.engine();

        let wasm_tablety = Self::type_to_v8(ty);
        let init: wasm_val_t = init.into_cv();

        Ok(Self {
            handle: unsafe { wasm_table_new(v8_store.inner, wasm_tablety, init.of.ref_) },
            store_id: store_mut.inner.objects.id(),
            declared: ty,
        })
    }

    pub fn to_vm_extern(&self) -> VMExtern {
        VMExtern::V8(unsafe { wasm_table_as_extern(self.handle) })
    }

    pub fn ty(&self, store: &impl AsStoreRef) -> TableType {
        // The minimum of an existing table is its current size.
        TableType::new(
            self.declared.ty(),
            self.size(store),
            self.declared.maximum(),
        )
    }

    pub fn get(&self, store: &mut impl AsStoreMut, index: u32) -> Option<Value> {
        check_owner(store, self.store_id);
        let store_mut = store.as_store_mut();

        if index >= self.size(store) {
            return None;
        }

        unsafe {
            let ref_ = wasm_table_get(self.handle, index);

            if ref_.is_null() {
                return match self.declared.ty() {
                    wasmer_types::Type::ExternRef => Some(Value::ExceptionRef(None)),
                    wasmer_types::Type::FuncRef => Some(Value::FuncRef(None)),
                    ty => panic!("unsupported table type: {ty:?}"),
                };
            }

            let kind = match self.declared.ty() {
                wasmer_types::Type::ExternRef => wasm_valkind_enum_WASM_EXTERNREF,
                wasmer_types::Type::FuncRef => wasm_valkind_enum_WASM_FUNCREF,
                ty => panic!("unsupported table type: {ty:?}"),
            } as u8;

            let value = wasm_val_t {
                kind,
                of: bindings::wasm_val_t__bindgen_ty_1 { ref_ },
            };

            Some(value.into_wv(self.store_id))
        }
    }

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
        typed_element(store, self.ty(store), self.size(store), index, element)
    }

    pub fn set(
        &self,
        store: &mut impl AsStoreMut,
        index: u32,
        val: Value,
    ) -> Result<(), TableError> {
        check_owner(store, self.store_id);
        if !val.is_from_store(store) {
            return Err(TableError::DifferentStores);
        }
        range_end(index, 1, self.size(store))?;
        let store_mut = store.as_store_mut();

        unsafe {
            let init = match val {
                Value::ExternRef(None) | Value::FuncRef(None) => std::ptr::null_mut(),
                Value::FuncRef(Some(ref r)) => wasm_func_as_ref(r.as_v8().handle),
                _ => {
                    return Err(TableError::Unsupported(format!(
                        "Could not set table element due to unsupported value type: {val:?} "
                    )));
                }
            };

            if !wasm_table_set(self.handle, index, init) {
                return Err(TableError::Generic(format!(
                    "Could not set value {val:?} table at index {index}"
                )));
            }

            Ok(())
        }
    }

    pub fn size(&self, store: &impl AsStoreRef) -> u32 {
        check_owner(store, self.store_id);
        let store = store.as_store_ref();
        unsafe { wasm_table_size(self.handle) }
    }

    pub fn grow(
        &self,
        store: &mut impl AsStoreMut,
        delta: u32,
        init: Value,
    ) -> Result<u32, TableError> {
        check_owner(store, self.store_id);
        if !init.is_from_store(store) {
            return Err(TableError::DifferentStores);
        }
        let store_mut = store.as_store_mut();

        unsafe {
            let size = wasm_table_size(self.handle);
            let init = match init {
                Value::ExternRef(None) | Value::FuncRef(None) => std::ptr::null_mut(),
                Value::FuncRef(Some(r)) => wasm_func_as_ref(r.as_v8().handle),
                _ => {
                    return Err(TableError::Unsupported(format!(
                        "Could not grow table due to unsupported init value type: {init:?} "
                    )));
                }
            };
            if !wasm_table_grow(self.handle, delta, init) {
                return Err(TableError::CouldNotGrow {
                    current: size,
                    delta,
                });
            }

            Ok(size)
        }
    }

    pub fn fill(
        &self,
        store: &mut impl AsStoreMut,
        dst_index: u32,
        val: Value,
        len: u32,
    ) -> Result<(), TableError> {
        let end = range_end(dst_index, len, self.size(store))?;
        for index in dst_index..end {
            self.set(store, index, val.clone())?;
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
        Err(TableError::Unsupported(
            "Copying tables is currently not implemented".to_owned(),
        ))
    }

    pub(crate) fn from_vm_extern(store: &mut impl AsStoreMut, vm_extern: VMExternTable) -> Self {
        check_isolate(store);
        let store_mut = store.as_store_mut();
        let (handle, declared) = vm_extern.unwrap_v_8();

        Self {
            handle,
            store_id: store_mut.inner.objects.id(),
            declared,
        }
    }

    /// The distinct tables among `externs`, with their own types.
    pub(crate) fn types_of(externs: &[Extern]) -> BTreeMap<VMTable, TableType> {
        externs
            .iter()
            .filter_map(|extern_| match extern_ {
                Extern::Table(table) => Some(table.as_v8()),
                _ => None,
            })
            .map(|table| (table.handle, table.declared))
            .collect()
    }

    /// The table of `vm_extern`, which an instance exports as a `declared`
    /// table. An instance can export a table it imports, whose own type may
    /// be narrower than the one declared for the import.
    pub(crate) fn from_export(
        store: &mut impl AsStoreMut,
        vm_extern: VMExtern,
        declared: TableType,
        imports: &BTreeMap<VMTable, TableType>,
    ) -> crate::Table {
        let handle = unsafe { wasm_extern_as_table(vm_extern.unwrap_v_8()) };
        assert!(!handle.is_null(), "V8 exports something else than a table");
        let declared = imports
            .iter()
            .find(|(import, _)| unsafe { wasm_table_same(**import, handle) })
            .map_or(declared, |(_, own)| *own);

        crate::Table::from_vm_extern(store, VMExternTable::V8((handle, declared)))
    }

    pub fn is_from_store(&self, store: &impl AsStoreRef) -> bool {
        check_isolate(store);
        self.store_id == store.as_store_ref().objects().id()
    }
}

impl crate::Table {
    /// Consume [`self`] into [`crate::backend::v8::table::Table`].
    pub fn into_v8(self) -> crate::backend::v8::table::Table {
        match self.0 {
            BackendTable::V8(s) => s,
            _ => panic!("Not a `v8` table!"),
        }
    }

    /// Convert a reference to [`self`] into a reference [`crate::backend::v8::table::Table`].
    pub fn as_v8(&self) -> &crate::backend::v8::table::Table {
        match &self.0 {
            BackendTable::V8(s) => s,
            _ => panic!("Not a `v8` table!"),
        }
    }

    /// Convert a mutable reference to [`self`] into a mutable reference [`crate::backend::v8::table::Table`].
    pub fn as_v8_mut(&mut self) -> &mut crate::backend::v8::table::Table {
        match &mut self.0 {
            BackendTable::V8(s) => s,
            _ => panic!("Not a `v8` table!"),
        }
    }
}

impl crate::BackendTable {
    /// Consume [`self`] into [`crate::backend::v8::table::Table`].
    pub fn into_v8(self) -> crate::backend::v8::table::Table {
        match self {
            Self::V8(s) => s,
            _ => panic!("Not a `v8` table!"),
        }
    }

    /// Convert a reference to [`self`] into a reference [`crate::backend::v8::table::Table`].
    pub fn as_v8(&self) -> &crate::backend::v8::table::Table {
        match self {
            Self::V8(s) => s,
            _ => panic!("Not a `v8` table!"),
        }
    }

    /// Convert a mutable reference to [`self`] into a mutable reference [`crate::backend::v8::table::Table`].
    pub fn as_v8_mut(&mut self) -> &mut crate::backend::v8::table::Table {
        match self {
            Self::V8(s) => s,
            _ => panic!("Not a `v8` table!"),
        }
    }
}

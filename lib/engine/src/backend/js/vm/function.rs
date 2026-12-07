use std::{any::Any, collections::HashMap};

use crate::js::utils::js_handle::JsHandle;
use js_sys::{Array, Function as JsFunction, Object, Reflect, Symbol, WebAssembly};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasmer_types::{ExternType, FunctionType, RawValue, Type};

fn type_key() -> Symbol {
    Symbol::for_("wasmer.function-type")
}

fn encode_types(types: &[Type]) -> Array {
    Array::from_iter(types.iter().map(|ty| JsValue::from_f64(*ty as u8 as f64)))
}

fn decode_types(types: &Array) -> Option<Vec<Type>> {
    types
        .iter()
        .map(|value| match value.as_f64()? as u8 {
            value if value == Type::I32 as u8 => Some(Type::I32),
            value if value == Type::I64 as u8 => Some(Type::I64),
            value if value == Type::F32 as u8 => Some(Type::F32),
            value if value == Type::F64 as u8 => Some(Type::F64),
            value if value == Type::V128 as u8 => Some(Type::V128),
            value if value == Type::ExternRef as u8 => Some(Type::ExternRef),
            value if value == Type::FuncRef as u8 => Some(Type::FuncRef),
            value if value == Type::ExceptionRef as u8 => Some(Type::ExceptionRef),
            _ => None,
        })
        .collect()
}

// An instance can export thousands of functions: one call reads them all and
// writes their types on them, from names and encoded types kept for each
// module.
#[wasm_bindgen(inline_js = r#"
const plans = new WeakMap();
export function set_plan(module, names, types) {
  plans.set(module, { names, types });
}
export function forget_plan(module) {
  plans.delete(module);
}
export function export_values(module, exports, key) {
  const plan = plans.get(module);
  if (plan === undefined) return undefined;
  const { names, types } = plan;
  const values = new Array(names.length);
  for (let i = 0; i < names.length; i++) {
    const value = exports[names[i]];
    // As `Reflect.set`, which is slower: a function that cannot take its
    // type goes without, as with `annotate_type`.
    if (types[i] !== undefined) try { value[key] = types[i]; } catch {}
    values[i] = value;
  }
  return values;
}
"#)]
extern "C" {
    fn set_plan(module: &WebAssembly::Module, names: &Array, types: &Array);
    fn forget_plan(module: &WebAssembly::Module);
    fn export_values(module: &WebAssembly::Module, exports: &Object, key: &Symbol)
    -> Option<Array>;
}

/// The VM Function type
///
/// What a function keeps besides its type, it keeps on its JavaScript
/// object, which belongs to the worker that made it, rather than in the
/// handle, which any thread may clone and drop.
#[derive(Clone)]
pub struct VMFunction {
    pub(crate) function: JsHandle<JsFunction>,
    pub(crate) ty: FunctionType,
}

impl Eq for VMFunction {}

unsafe impl Send for VMFunction {}
unsafe impl Sync for VMFunction {}

impl VMFunction {
    pub(crate) fn new(function: JsFunction, ty: FunctionType) -> Self {
        Self::annotate_type(&function, &ty);
        Self {
            function: JsHandle::new(function),
            ty,
        }
    }

    /// `WebAssembly.promising(function)`, made by the first `call_async` and
    /// kept for the next ones (see `jspi::promising`).
    #[cfg(feature = "async")]
    pub(crate) fn promising(&self) -> Option<JsFunction> {
        crate::js::jspi::promising(&self.function)
    }

    pub(crate) fn annotate_type(function: &JsFunction, ty: &FunctionType) {
        let _ = Reflect::set(function, type_key().as_ref(), &Self::encode_type(ty));
    }

    fn encode_type(ty: &FunctionType) -> Array {
        Array::of2(
            &encode_types(ty.params()).into(),
            &encode_types(ty.results()).into(),
        )
    }

    /// The values that `exports`, the exports of an instance of `module`,
    /// has for the names given to [`Self::set_export_types`] for `module`, in
    /// order, with every function among them annotated with the type given
    /// for it. `None` if none were given for `module` on this thread.
    pub(crate) fn export_values(module: &WebAssembly::Module, exports: &Object) -> Option<Array> {
        export_values(module, exports, &type_key())
    }

    /// Keeps `exports`, the name and type of each export of `module` in
    /// order, for [`Self::export_values`]; functions of one type share one
    /// encoded type.
    pub(crate) fn set_export_types(
        module: &WebAssembly::Module,
        exports: impl FnOnce(&mut dyn FnMut(&str, &ExternType)),
    ) {
        let (names, types) = (Array::new(), Array::new());
        let mut encoded = HashMap::<FunctionType, Array>::new();
        exports(&mut |name, ty| {
            names.push(&name.into());
            types.push(&match ty {
                ExternType::Function(ty) => match encoded.get(ty) {
                    Some(array) => array.clone().into(),
                    None => {
                        let array = Self::encode_type(ty);
                        encoded.insert(ty.clone(), array.clone());
                        array.into()
                    }
                },
                _ => JsValue::UNDEFINED,
            });
        });
        set_plan(module, &names, &types);
    }

    /// Forgets what [`Self::set_export_types`] kept for `module`.
    pub(crate) fn forget_export_types(module: &WebAssembly::Module) {
        forget_plan(module);
    }

    /// A function that is already annotated with `ty`.
    pub(crate) fn annotated(function: JsFunction, ty: FunctionType) -> Self {
        Self {
            function: JsHandle::new(function),
            ty,
        }
    }

    pub(crate) fn type_from_js(function: &JsFunction) -> Option<FunctionType> {
        let encoded = Reflect::get(function, type_key().as_ref())
            .ok()?
            .dyn_into::<Array>()
            .ok()?;
        let params = encoded.get(0).dyn_into::<Array>().ok()?;
        let results = encoded.get(1).dyn_into::<Array>().ok()?;
        Some(FunctionType::new(
            decode_types(&params)?,
            decode_types(&results)?,
        ))
    }
}

impl PartialEq for VMFunction {
    fn eq(&self, other: &Self) -> bool {
        self.function == other.function
    }
}

impl std::fmt::Debug for VMFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VMFunction")
            .field("function", &self.function)
            .finish()
    }
}

/// Underlying FunctionEnvironment used by a `VMFunction`.
#[derive(Debug)]
pub struct VMFunctionEnvironment {
    pub(crate) contents: Box<dyn Any + Send + 'static>,
}

impl VMFunctionEnvironment {
    /// Wraps the given value to expose it to Wasm code as a function context.
    pub fn new(val: impl Any + Send + 'static) -> Self {
        Self {
            contents: Box::new(val),
        }
    }

    #[allow(clippy::should_implement_trait)]
    /// Returns a reference to the underlying value.
    pub fn as_ref(&self) -> &(dyn Any + Send + 'static) {
        &*self.contents
    }

    #[allow(clippy::should_implement_trait)]
    /// Returns a mutable reference to the underlying value.
    pub fn as_mut(&mut self) -> &mut (dyn Any + Send + 'static) {
        &mut *self.contents
    }}

#[repr(C)]
/// The type of function bodies in the `js` VM.
pub struct VMFunctionBody(u8);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
/// The type of function references in the `js` VM.
pub(crate) struct VMFuncRef;

impl VMFuncRef {
    /// Converts the `VMFuncRef` into a `RawValue`.
    pub fn into_raw(self) -> RawValue {
        unimplemented!();
    }

    /// Extracts a `VMFuncRef` from a `RawValue`.
    ///
    /// # Safety
    /// `raw.funcref` must be a valid pointer.
    pub unsafe fn from_raw(_raw: RawValue) -> Option<Self> {
        unimplemented!();
    }
}

/// The type of function callbacks in the `js` VM.
pub type VMFunctionCallback = *const VMFunctionBody;

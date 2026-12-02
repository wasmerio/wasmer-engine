use crate::backend::sys::engine::NativeEngineExt;
#[cfg(feature = "experimental-host-interrupt")]
use crate::backend::sys::vm::{Trap, TrapCode, interrupt_registry};
use crate::{
    CallWrapper, FromToNativeWasmType, NativeWasmTypeInto, RuntimeError, StoreContext,
    TypedFunction, WasmTypeList,
    entities::function::call_wrapper::call_wrapped,
    store::{AsStoreMut, AsStoreRef},
};
use std::mem::MaybeUninit;
use wasmer_types::{NativeWasmType, RawValue, Type};
use wasmer_vm::{VMCallerCheckedAnyfunc, VMContext, VMFunctionBody, VMFunctionKind};

/// Whether a value of type `ty` is passed and returned the same way by a
/// Wasm function as by an `extern "C"` Rust function taking or returning its
/// `NativeWasmType::Abi`.
///
/// Every compiler lays out Wasm signatures with the platform's C calling
/// convention, but `V128` (a `u128` to Rust, a vector register to Wasm) and
/// exception references are left out.
const fn is_native_abi_type(ty: Type) -> bool {
    matches!(
        ty,
        Type::I32 | Type::I64 | Type::F32 | Type::F64 | Type::ExternRef | Type::FuncRef
    )
}

/// Whether the target is one where every compiler is known to give Wasm
/// functions the C calling convention of the host. Windows is left out:
/// Singlepass does not support it, and the direct path has not been
/// exercised there.
const NATIVE_ABI_TARGET: bool = cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
    && !cfg!(target_os = "windows");

/// Whether results `Rets` come back from a Wasm function the way an
/// `extern "C"` function returning `Rets::CStruct` returns them: at most one
/// value, since Singlepass does not return several the C way.
#[inline(always)]
fn native_abi_rets<Rets: WasmTypeList>() -> bool {
    match Rets::wasm_types() {
        [] => true,
        [ty] => is_native_abi_type(*ty),
        _ => false,
    }
}

/// The entry of `anyfunc` if it can be called through its function pointer
/// as an `extern "C" fn(vmctx, args...) -> results`, instead of through its
/// call trampoline: a function with the static calling convention that takes
/// no hidden memory parameter (see LLVM's `enable_m0_pass_param`).
///
/// It reads only the fields it needs, rather than copying the record: a copy
/// stores it in pieces that the loads of its fields would then have to
/// reassemble, which the CPU does not forward from its store buffer.
///
/// # Safety
///
/// `anyfunc` must point to a live record.
#[inline(always)]
unsafe fn direct_entry(
    anyfunc: *const VMCallerCheckedAnyfunc,
    kind: VMFunctionKind,
) -> Option<(*const VMFunctionBody, *mut VMContext)> {
    let anyfunc = unsafe { &*anyfunc };
    let func_ptr = anyfunc.func_ptr;
    if kind != VMFunctionKind::Static || anyfunc.include_m0_param || func_ptr.is_null() {
        return None;
    }
    // Safety: the union holds the callee's context or host environment,
    // either of which is a pointer it takes first.
    Some((func_ptr, unsafe { anyfunc.vmctx.vmctx }))
}

/// Enters `anyfunc` once through its call trampoline, with the store
/// installed as the one executing on this thread. The trampoline reads the
/// arguments from `args_rets` and writes the results over them.
///
/// # Safety
///
/// `anyfunc` must point to a live record, and `args_rets` must hold its
/// arguments and have room for its results.
#[inline(always)]
unsafe fn enter_trampoline(
    store: &mut impl AsStoreMut,
    anyfunc: *const VMCallerCheckedAnyfunc,
    args_rets: *mut RawValue,
) -> Result<(), RuntimeError> {
    // Installed only while Wasm runs: a wrapper holds the store between
    // entries, so it must not be lendable then.
    let store_entry = unsafe { StoreContext::new(store.as_store_mut().inner as *mut _) };
    let _store_install_guard = unsafe { store_entry.install() };
    let storeref = store.as_store_ref();
    let config = storeref.engine().tunables().vmconfig();
    // Fields are read in place rather than from a copy (see `direct_entry`).
    let anyfunc = unsafe { &*anyfunc };
    unsafe {
        wasmer_vm::wasmer_call_trampoline(
            storeref.signal_handler(),
            config,
            anyfunc.vmctx,
            anyfunc.call_trampoline,
            anyfunc.func_ptr,
            args_rets.cast(),
        )
    }
    .map_err(RuntimeError::from)
}

macro_rules! impl_native_traits {
    (  $( $x:ident ),* ) => {
        #[allow(unused_parens, non_snake_case)]
        impl<$( $x , )* Rets> TypedFunction<( $( $x ),* ), Rets>
        where
            $( $x: FromToNativeWasmType, )*
            Rets: WasmTypeList,
        {
            /// Whether arguments and results of these types are passed the
            /// same way to a Wasm function as to an `extern "C"` function.
            const NATIVE_ABI_ARGS: bool = NATIVE_ABI_TARGET
                $( && is_native_abi_type(<$x::Native as NativeWasmType>::WASM_TYPE) )*;

            /// Call the typed func and return results.
            #[allow(clippy::too_many_arguments)]
            pub(crate) fn call_sys(&self, store: &mut impl AsStoreMut, $( $x: $x, )* ) -> Result<Rets, RuntimeError> {
                self.call_wrapped_sys(store, None, $( $x, )*)
            }

            /// Call the typed func through `wrapper` and return results.
            #[allow(unused_mut)]
            #[allow(clippy::too_many_arguments)]
            pub(crate) fn call_wrapped_sys(&self, store: &mut impl AsStoreMut, wrapper: Option<&mut dyn CallWrapper>, $( $x: $x, )* ) -> Result<Rets, RuntimeError> {
                let (anyfunc_ptr, kind) = {
                    let vm_function = self.func.as_sys()
                        .handle
                        .get(store.as_store_ref().objects().as_sys());
                    (vm_function.anyfunc.as_ptr().as_ptr().cast_const(), vm_function.kind)
                };
                // Ensure all parameters come from the same context.
                if $(!FromToNativeWasmType::is_from_store(&$x, store) ||)* false {
                    return Err(RuntimeError::new(
                        "cross-`Store` values are not supported",
                    ));
                }
                if $(!FromToNativeWasmType::is_funcref_usable(&$x, store) ||)* false {
                    return Err(crate::entities::function::dynamic_funcref_error());
                }
                if Self::NATIVE_ABI_ARGS && native_abi_rets::<Rets>()
                    && let Some((func_ptr, vmctx)) = unsafe { direct_entry(anyfunc_ptr, kind) }
                {
                    // Safety: `anyfunc` takes these arguments and returns
                    // these results, with the C calling convention.
                    $( let $x = $x.to_native().into_abi(store); )*
                    return unsafe { Self::call_direct_sys(store, wrapper, func_ptr, vmctx, $( $x, )*) };
                }
                // TODO: when `const fn` related features mature more, we can declare a single array
                // of the correct size here.
                let mut params_list = [ $( $x.to_native().into_raw(store) ),* ];
                let mut rets_list_array = Rets::empty_array();
                let rets_list: &mut [RawValue] = rets_list_array.as_mut();
                let using_rets_array;
                let args_rets: &mut [RawValue] = if params_list.len() > rets_list.len() {
                    using_rets_array = false;
                    params_list.as_mut()
                } else {
                    using_rets_array = true;
                    for (i, &arg) in params_list.iter().enumerate() {
                        rets_list[i] = arg;
                    }
                    rets_list.as_mut()
                };

                #[cfg(feature = "experimental-host-interrupt")]
                let interrupt_guard = match interrupt_registry::install(store.objects_mut().id()) {
                    Ok(x) => x,
                    Err(interrupt_registry::InstallError::AlreadyInterrupted) => {
                        return Err(Trap::lib(TrapCode::HostInterrupt).into());
                    }
                };

                // Without a wrapper, the entry is inlined here (see
                // `call_direct_sys`).
                let r = match wrapper {
                    None => unsafe { enter_trampoline(store, anyfunc_ptr, args_rets.as_mut_ptr()) },
                    Some(wrapper) => {
                        // The trampoline writes the results over the
                        // arguments, so a wrapper that enters again gets them
                        // restored first.
                        let original_args = args_rets.to_vec();
                        call_wrapped(store, Some(wrapper), |store| {
                            args_rets.copy_from_slice(&original_args);
                            unsafe { enter_trampoline(store, anyfunc_ptr, args_rets.as_mut_ptr()) }
                        })
                    }
                };

                #[cfg(feature = "experimental-host-interrupt")]
                drop(interrupt_guard);

                r?;

                let num_rets = rets_list.len();
                if !using_rets_array && num_rets > 0 {
                    let src_pointer = params_list.as_ptr();
                    let rets_list = &mut rets_list_array.as_mut()[0] as *mut RawValue;
                    unsafe {
                        // TODO: we can probably remove this copy by doing some clever `transmute`s.
                        // we know it's not overlapping because `using_rets_array` is false
                        std::ptr::copy_nonoverlapping(src_pointer,
                                                        rets_list,
                                                        num_rets);
                    }
                }
                Ok(unsafe { Rets::from_array(store, rets_list_array) })
            }

            /// Calls `func_ptr` with `vmctx`, as an `extern "C"` function,
            /// rather than through the call trampoline of its function: the
            /// arguments go straight into registers and the result comes
            /// straight back, without a round trip through an array of raw
            /// values.
            ///
            /// # Safety
            ///
            /// `func_ptr` and `vmctx` must be a direct entry (see
            /// `direct_entry`) whose signature is these arguments and
            /// `Rets`, all of which the C calling convention passes as Wasm
            /// does (see `NATIVE_ABI_ARGS` and `native_abi_rets`).
            #[allow(clippy::too_many_arguments)]
            #[inline(always)]
            unsafe fn call_direct_sys(
                store: &mut impl AsStoreMut,
                wrapper: Option<&mut dyn CallWrapper>,
                func_ptr: *const VMFunctionBody,
                vmctx: *mut VMContext,
                $( $x: <$x::Native as NativeWasmType>::Abi, )*
            ) -> Result<Rets, RuntimeError> {
                #[cfg(feature = "experimental-host-interrupt")]
                let interrupt_guard = match interrupt_registry::install(store.objects_mut().id()) {
                    Ok(x) => x,
                    Err(interrupt_registry::InstallError::AlreadyInterrupted) => {
                        return Err(Trap::lib(TrapCode::HostInterrupt).into());
                    }
                };

                // Safety: see the function's safety section.
                let body = unsafe {
                    std::mem::transmute::<
                        *const VMFunctionBody,
                        unsafe extern "C" fn(*mut VMContext, $( <$x::Native as NativeWasmType>::Abi, )*) -> Rets::CStruct,
                    >(func_ptr)
                };
                let mut results = MaybeUninit::<Rets::CStruct>::uninit();
                let results_ptr = results.as_mut_ptr();
                // The closure that runs on the Wasm stack is moved there in
                // one copy, so it holds the arguments by reference, and each
                // is loaded on its own, as it was stored.
                let args = ( $( $x, )* );
                let args = &args;

                // Without a wrapper, the entry is inlined here rather than
                // made through a closure that `call_wrapped` would keep out
                // of line, with a frame of its own.
                let r = match wrapper {
                    None => unsafe { Self::enter_direct(store, body, vmctx, args, results_ptr) },
                    Some(wrapper) => call_wrapped(store, Some(wrapper), |store| unsafe {
                        Self::enter_direct(store, body, vmctx, args, results_ptr)
                    }),
                };

                #[cfg(feature = "experimental-host-interrupt")]
                drop(interrupt_guard);

                r?;

                // Safety: the last entry returned, so it wrote the results.
                Ok(unsafe { Rets::from_c_struct(store, results.assume_init()) })
            }

            /// Enters `body` once, with the store installed as the one
            /// executing on this thread, writing its results to `results`.
            ///
            /// # Safety
            ///
            /// As for `call_direct_sys`, and `results` must be valid for
            /// writes.
            #[inline(always)]
            unsafe fn enter_direct(
                store: &mut impl AsStoreMut,
                body: unsafe extern "C" fn(*mut VMContext, $( <$x::Native as NativeWasmType>::Abi, )*) -> Rets::CStruct,
                vmctx: *mut VMContext,
                args: &( $( <$x::Native as NativeWasmType>::Abi, )* ),
                results: *mut Rets::CStruct,
            ) -> Result<(), RuntimeError> {
                // Installed only while Wasm runs: a wrapper holds the store
                // between entries, so it must not be lendable then.
                let store_entry =
                    unsafe { StoreContext::new(store.as_store_mut().inner as *mut _) };
                let _store_install_guard = unsafe { store_entry.install() };
                let storeref = store.as_store_ref();
                let config = storeref.engine().tunables().vmconfig();
                unsafe {
                    wasmer_vm::catch_traps(storeref.signal_handler(), config, move || {
                        #[allow(non_snake_case)]
                        let ( $( $x, )* ) = *args;
                        results.write(body(vmctx, $( $x, )*));
                    })
                }
                .map_err(RuntimeError::from)
            }

            /// See [`TypedFunction::call_raw`], which checks the number of
            /// arguments.
            pub(crate) unsafe fn call_raw_sys(&self, store: &mut impl AsStoreMut, mut params_list: Vec<RawValue> ) -> Result<Rets, RuntimeError> {
                let anyfunc_ptr = self.func.as_sys()
                    .handle
                    .get(store.as_store_ref().objects().as_sys())
                    .anyfunc
                    .as_ptr()
                    .as_ptr()
                    .cast_const();
                // TODO: when `const fn` related features mature more, we can declare a single array
                // of the correct size here.
                let mut rets_list_array = Rets::empty_array();
                let rets_list: &mut [RawValue] = rets_list_array.as_mut();
                let using_rets_array;
                let args_rets: &mut [RawValue] = if params_list.len() > rets_list.len() {
                    using_rets_array = false;
                    params_list.as_mut()
                } else {
                    using_rets_array = true;
                    for (i, &arg) in params_list.iter().enumerate() {
                        rets_list[i] = arg;
                    }
                    rets_list.as_mut()
                };

                #[cfg(feature = "experimental-host-interrupt")]
                let interrupt_guard = match interrupt_registry::install(store.objects_mut().id()) {
                    Ok(x) => x,
                    Err(interrupt_registry::InstallError::AlreadyInterrupted) => {
                        return Err(Trap::lib(TrapCode::HostInterrupt).into());
                    }
                };

                let r = unsafe { enter_trampoline(store, anyfunc_ptr, args_rets.as_mut_ptr()) };

                #[cfg(feature = "experimental-host-interrupt")]
                drop(interrupt_guard);

                r?;

                let num_rets = rets_list.len();
                if !using_rets_array && num_rets > 0 {
                    let src_pointer = params_list.as_ptr();
                    let rets_list = &mut rets_list_array.as_mut()[0] as *mut RawValue;
                    unsafe {
                        // TODO: we can probably remove this copy by doing some clever `transmute`s.
                        // we know it's not overlapping because `using_rets_array` is false
                        std::ptr::copy_nonoverlapping(src_pointer,
                                                        rets_list,
                                                        num_rets);
                    }
                }
                Ok(unsafe { Rets::from_array(store, rets_list_array) })
            }
        }
    };
}

impl_native_traits!();
impl_native_traits!(A1);
impl_native_traits!(A1, A2);
impl_native_traits!(A1, A2, A3);
impl_native_traits!(A1, A2, A3, A4);
impl_native_traits!(A1, A2, A3, A4, A5);
impl_native_traits!(A1, A2, A3, A4, A5, A6);
impl_native_traits!(A1, A2, A3, A4, A5, A6, A7);
impl_native_traits!(A1, A2, A3, A4, A5, A6, A7, A8);
impl_native_traits!(A1, A2, A3, A4, A5, A6, A7, A8, A9);
impl_native_traits!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10);
impl_native_traits!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11);
impl_native_traits!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12);
impl_native_traits!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13);
impl_native_traits!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14);
impl_native_traits!(
    A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15
);
impl_native_traits!(
    A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16
);
impl_native_traits!(
    A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16, A17
);
impl_native_traits!(
    A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16, A17, A18
);
impl_native_traits!(
    A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16, A17, A18, A19
);
impl_native_traits!(
    A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16, A17, A18, A19, A20
);

use crate::backend::sys::engine::NativeEngineExt;
#[cfg(feature = "experimental-host-interrupt")]
use crate::backend::sys::vm::{Trap, TrapCode, interrupt_registry};
use crate::{
    CallWrapper, FromToNativeWasmType, NativeWasmTypeInto, RuntimeError, StoreContext,
    TypedFunction, WasmTypeList,
    entities::function::call_wrapper::call_wrapped,
    store::{AsStoreMut, AsStoreRef},
};
use wasmer_types::RawValue;
use wasmer_vm::VMCallerCheckedAnyfunc;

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
    // Fields are read in place rather than from a copy: a copy stores the
    // record in pieces that the loads of its fields would then have to
    // reassemble, which the CPU does not forward from its store buffer.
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
            /// Call the typed func and return results.
            #[allow(clippy::too_many_arguments)]
            pub(crate) fn call_sys(&self, store: &mut impl AsStoreMut, $( $x: $x, )* ) -> Result<Rets, RuntimeError> {
                self.call_wrapped_sys(store, None, $( $x, )*)
            }

            /// Call the typed func through `wrapper` and return results.
            #[allow(unused_mut)]
            #[allow(clippy::too_many_arguments)]
            pub(crate) fn call_wrapped_sys(&self, store: &mut impl AsStoreMut, wrapper: Option<&mut dyn CallWrapper>, $( $x: $x, )* ) -> Result<Rets, RuntimeError> {
                let anyfunc_ptr = self.func.as_sys()
                    .handle
                    .get(store.as_store_ref().objects().as_sys())
                    .anyfunc
                    .as_ptr()
                    .as_ptr()
                    .cast_const();
                // Ensure all parameters come from the same context.
                if $(!FromToNativeWasmType::is_from_store(&$x, store) ||)* false {
                    return Err(RuntimeError::new(
                        "cross-`Store` values are not supported",
                    ));
                }
                if $(!FromToNativeWasmType::is_funcref_usable(&$x, store) ||)* false {
                    return Err(crate::entities::function::dynamic_funcref_error());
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

                // Without a wrapper, the entry is inlined here rather than
                // made through a closure that `call_wrapped` would keep out
                // of line, with a frame of its own.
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

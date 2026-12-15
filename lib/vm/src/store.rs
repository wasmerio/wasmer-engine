use crate::{
    TableElement, VMExceptionObj, VMExternObj, VMFunction, VMFunctionEnvironment, VMGlobal,
    VMInstance, VMMemory, VMTable, VMTag,
};
use core::slice::Iter;
use std::{
    any::Any, cell::UnsafeCell, fmt, marker::PhantomData, num::NonZeroUsize, ptr::NonNull,
    sync::Arc,
};
use wasmer_types::{CompilerKind, RawValue, StoreId};

/// Trait to represent an object managed by a context. This is implemented on
/// the VM types managed by the context.
pub trait StoreObject: Sized {
    /// List the objects in the store.
    fn list(ctx: &StoreObjects) -> &Vec<Self>;

    /// List the objects in the store, mutably.
    fn list_mut(ctx: &mut StoreObjects) -> &mut Vec<Self>;
}

macro_rules! impl_context_object {
    ($($field:ident => $ty:ty,)*) => {
        $(
            impl StoreObject for $ty {
                fn list(ctx: &StoreObjects) -> &Vec<Self> {
                    &ctx.$field
                }
                fn list_mut(ctx: &mut StoreObjects) -> &mut Vec<Self> {
                    &mut ctx.$field
                }
            }
        )*
    };
}

impl_context_object! {
    functions => VMFunction,
    tables => VMTable,
    globals => VMGlobal,
    instances => VMInstance,
    memories => VMMemory,
    extern_objs => VMExternObj,
    exceptions => VMExceptionObj,
    tags => VMTag,
    function_environments => VMFunctionEnvironment,
}

/// How many table elements the tables of a store may hold together, and how
/// many they hold.
#[derive(Debug, Clone, Copy)]
struct TableElementBudget {
    max: u32,
    used: u32,
}

impl Default for TableElementBudget {
    fn default() -> Self {
        Self {
            max: u32::MAX,
            used: 0,
        }
    }
}

/// Set of objects managed by a context.
#[derive(Debug, Default)]
pub struct StoreObjects {
    id: StoreId,
    table_elements: TableElementBudget,
    memories: Vec<VMMemory>,
    tables: Vec<VMTable>,
    globals: Vec<VMGlobal>,
    functions: Vec<VMFunction>,
    instances: Vec<VMInstance>,
    #[cfg(all(unix, not(feature = "baremetal")))]
    interrupts: crate::interrupt_registry::StoreInterrupts,
    extern_objs: Vec<VMExternObj>,
    exceptions: Vec<VMExceptionObj>,
    tags: Vec<VMTag>,
    function_environments: Vec<VMFunctionEnvironment>,
    /// The compiler of the modules instantiated in the store.
    compiler: Option<CompilerKind>,
    /// What the objects above point into without owning it, such as the code
    /// of the modules instantiated in the store. Declared last, so that it is
    /// dropped after them.
    keep_alive: Vec<Arc<dyn Any + Send + Sync>>,
}

impl StoreObjects {
    /// Create a new instance of [`Self`]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: StoreId,
        memories: Vec<VMMemory>,
        tables: Vec<VMTable>,
        globals: Vec<VMGlobal>,
        functions: Vec<VMFunction>,
        instances: Vec<VMInstance>,
        extern_objs: Vec<VMExternObj>,
        exceptions: Vec<VMExceptionObj>,
        tags: Vec<VMTag>,
        function_environments: Vec<VMFunctionEnvironment>,
    ) -> Self {
        Self {
            id,
            table_elements: Default::default(),
            memories,
            tables,
            globals,
            functions,
            instances,
            #[cfg(all(unix, not(feature = "baremetal")))]
            interrupts: Default::default(),
            extern_objs,
            function_environments,
            exceptions,
            tags,
            compiler: None,
            keep_alive: Vec::new(),
        }
    }

    /// Keeps `owner` alive as long as the store.
    ///
    /// The store's instances, tables and functions hold raw pointers into
    /// what `owner` owns, such as the native code of a module. Keeping the
    /// same owner again does nothing.
    pub fn keep_alive(&mut self, owner: Arc<dyn Any + Send + Sync>) {
        if !self
            .keep_alive
            .iter()
            .any(|kept| std::ptr::addr_eq(Arc::as_ptr(kept), Arc::as_ptr(&owner)))
        {
            self.keep_alive.push(owner);
        }
    }

    /// Records that the store runs code built by `compiler`.
    ///
    /// The first module instantiated in the store decides its compiler.
    /// Returns the compiler of the store if it is another one.
    pub fn use_compiler(&mut self, compiler: CompilerKind) -> Result<(), CompilerKind> {
        match *self.compiler.get_or_insert(compiler) {
            current if current == compiler => Ok(()),
            current => Err(current),
        }
    }

    /// The compiler of the modules instantiated in the store, if any.
    pub fn compiler(&self) -> Option<CompilerKind> {
        self.compiler
    }

    /// Returns the stable address read by compiled interrupt polls, allocating
    /// the poll page if needed, or null if the instance has no polls.
    pub fn interrupt_page_addr(&self, has_polls: bool) -> Result<*const u8, &str> {
        if !has_polls {
            return Ok(std::ptr::null());
        }
        #[cfg(all(unix, not(feature = "baremetal")))]
        {
            self.interrupts.page().as_ptr()
        }
        #[cfg(not(all(unix, not(feature = "baremetal"))))]
        {
            // Artifacts with polls can also run where interrupts are disabled.
            static READABLE_BYTE: u8 = 0;
            Ok(&raw const READABLE_BYTE)
        }
    }

    /// The interrupt state of this store.
    #[cfg(all(unix, not(feature = "baremetal")))]
    pub(crate) fn interrupts(&self) -> &crate::interrupt_registry::StoreInterrupts {
        &self.interrupts
    }

    /// A handle that can interrupt this store from any thread.
    #[cfg(all(unix, not(feature = "baremetal")))]
    pub fn interrupt_handle(&self) -> crate::interrupt_registry::InterruptHandle {
        self.interrupts.handle()
    }

    /// Returns the ID of this context.
    pub fn id(&self) -> StoreId {
        self.id
    }

    /// Sets the ID of this store
    pub fn set_id(&mut self, id: StoreId) {
        self.id = id;
    }

    /// Sets how many table elements all the tables of the store may hold
    /// together. Without a limit set, they may hold any number.
    pub fn set_max_table_elements(&mut self, max: u32) {
        self.table_elements.max = max;
    }

    /// Returns how many more table elements the tables of the store may hold.
    pub(crate) fn table_elements_room(&self) -> u32 {
        self.table_elements
            .max
            .saturating_sub(self.table_elements.used)
    }

    /// Charges `count` table elements to the store, for a table that is
    /// created or grown. Returns an error, charging nothing, if the store has
    /// no room for them.
    pub fn reserve_table_elements(&mut self, count: u32) -> Result<(), String> {
        let room = self.table_elements_room();
        if count > room {
            return Err(format!(
                "Table elements ({count}) exceed the room left in the store ({room})"
            ));
        }
        self.table_elements.used += count;
        Ok(())
    }

    /// Grows `table` by `delta` elements, within the room the store has for
    /// table elements.
    ///
    /// Returns the previous size of the table, or `None` if the table or the
    /// store has no room for `delta` more elements.
    pub fn grow_table(
        &mut self,
        table: InternalStoreHandle<VMTable>,
        delta: u32,
        init_value: TableElement,
    ) -> Option<u32> {
        self.reserve_table_elements(delta).ok()?;
        let result = table.get_mut(self).grow(delta, init_value);
        if result.is_none() {
            // The table could not grow: give back what was reserved for it.
            self.table_elements.used -= delta;
        }
        result
    }

    /// Returns a pair of mutable references from two handles.
    ///
    /// Panics if both handles point to the same object.
    pub fn get_2_mut<T: StoreObject>(
        &mut self,
        a: InternalStoreHandle<T>,
        b: InternalStoreHandle<T>,
    ) -> (&mut T, &mut T) {
        assert_ne!(a.index(), b.index());
        // Handles are 1-based, like `InternalStoreHandle::get`.
        let [a, b] = T::list_mut(self)
            .get_disjoint_mut([a.index() - 1, b.index() - 1])
            .expect("store handle out of range");
        (a, b)
    }

    /// Return an immutable iterator over all globals
    pub fn iter_globals(&self) -> Iter<'_, VMGlobal> {
        self.globals.iter()
    }

    /// Return an vector of all globals and converted to u128
    pub fn as_u128_globals(&self) -> Vec<u128> {
        self.iter_globals()
            .map(|v| unsafe { v.vmglobal().as_ref().val.u128() })
            .collect()
    }

    /// Set a global, at index idx. Will panic if idx is out of range
    /// Safety: the caller should check that the raw value is compatible
    /// with destination VMGlobal type
    pub fn set_global_unchecked(&self, idx: usize, val: u128) {
        assert!(idx < self.globals.len());
        unsafe {
            self.globals[idx].vmglobal().as_mut().val = RawValue::from(val);
        }
    }
}

/// Handle to an object managed by a context.
///
/// Internally this is just an integer index into a context. A reference to the
/// context must be passed in separately to access the actual object.
#[cfg_attr(feature = "artifact-size", derive(loupe::MemoryUsage))]
pub struct StoreHandle<T> {
    id: StoreId,
    internal: InternalStoreHandle<T>,
}

impl<T> Clone for StoreHandle<T> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            internal: self.internal,
        }
    }
}

impl<T> std::hash::Hash for StoreHandle<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
        self.internal.idx.hash(state);
    }
}

impl<T: StoreObject> fmt::Debug for StoreHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreHandle")
            .field("id", &self.id)
            .field("internal", &self.internal.index())
            .finish()
    }
}

impl<T: StoreObject> PartialEq for StoreHandle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.internal == other.internal
    }
}

impl<T: StoreObject> Eq for StoreHandle<T> {}

/// The panic of a [`StoreHandle`] used with another store's objects. Out of
/// line, and given the ids by value: an `assert_eq!` in place would take their
/// addresses, which keeps whatever holds the handle in memory on every lookup.
#[cold]
#[inline(never)]
#[track_caller]
fn wrong_context(handle: StoreId, ctx: StoreId) -> ! {
    panic!(
        "object used with the wrong context: the handle is of {handle:?}, the objects are {ctx:?}"
    )
}

impl<T: StoreObject> StoreHandle<T> {
    /// Moves the given object into a context and returns a handle to it.
    pub fn new(ctx: &mut StoreObjects, val: T) -> Self {
        Self {
            id: ctx.id,
            internal: InternalStoreHandle::new(ctx, val),
        }
    }

    /// Returns a reference to the object that this handle points to.
    #[inline]
    pub fn get<'a>(&self, ctx: &'a StoreObjects) -> &'a T {
        if self.id != ctx.id {
            wrong_context(self.id, ctx.id);
        }
        self.internal.get(ctx)
    }

    /// Returns a mutable reference to the object that this handle points to.
    #[inline]
    pub fn get_mut<'a>(&self, ctx: &'a mut StoreObjects) -> &'a mut T {
        if self.id != ctx.id {
            wrong_context(self.id, ctx.id);
        }
        self.internal.get_mut(ctx)
    }

    /// Returns the internal handle contains within this handle.
    pub fn internal_handle(&self) -> InternalStoreHandle<T> {
        self.internal
    }

    /// Returns the ID of the context associated with the handle.
    pub fn store_id(&self) -> StoreId {
        self.id
    }

    /// Overrides the store id with a new ID
    pub fn set_store_id(&mut self, id: StoreId) {
        self.id = id;
    }

    /// Constructs a `StoreHandle` from a `StoreId` and an `InternalStoreHandle`.
    ///
    /// # Safety
    /// Handling `InternalStoreHandle` values is unsafe because they do not track context ID.
    pub unsafe fn from_internal(id: StoreId, internal: InternalStoreHandle<T>) -> Self {
        Self { id, internal }
    }
}

/// Internal handle to an object owned by the current context.
///
/// Unlike `StoreHandle` this does not track the context ID: it is only
/// intended to be used within objects already owned by a context.
#[repr(transparent)]
pub struct InternalStoreHandle<T> {
    // Use a NonZero here to reduce the size of Option<InternalStoreHandle>.
    idx: NonZeroUsize,
    marker: PhantomData<fn() -> T>,
}

#[cfg(feature = "artifact-size")]
impl<T> loupe::MemoryUsage for InternalStoreHandle<T> {
    fn size_of_val(&self, _tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        std::mem::size_of_val(self)
    }
}

impl<T> Clone for InternalStoreHandle<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for InternalStoreHandle<T> {}

impl<T> fmt::Debug for InternalStoreHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InternalStoreHandle")
            .field("idx", &self.idx)
            .finish()
    }
}
impl<T> PartialEq for InternalStoreHandle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.idx == other.idx
    }
}
impl<T> Eq for InternalStoreHandle<T> {}

impl<T: StoreObject> InternalStoreHandle<T> {
    /// Moves the given object into a context and returns a handle to it.
    pub fn new(ctx: &mut StoreObjects, val: T) -> Self {
        let list = T::list_mut(ctx);
        let idx = NonZeroUsize::new(list.len() + 1).unwrap();
        list.push(val);
        Self {
            idx,
            marker: PhantomData,
        }
    }

    /// Returns a reference to the object that this handle points to.
    pub fn get<'a>(&self, ctx: &'a StoreObjects) -> &'a T {
        &T::list(ctx)[self.idx.get() - 1]
    }

    /// Returns a mutable reference to the object that this handle points to.
    pub fn get_mut<'a>(&self, ctx: &'a mut StoreObjects) -> &'a mut T {
        &mut T::list_mut(ctx)[self.idx.get() - 1]
    }

    pub(crate) fn index(&self) -> usize {
        self.idx.get()
    }

    pub(crate) fn from_index(idx: usize) -> Option<Self> {
        NonZeroUsize::new(idx).map(|idx| Self {
            idx,
            marker: PhantomData,
        })
    }
}

/// Data used by the generated code is generally located inline within the
/// `VMContext` for items defined in an instance. Host-defined objects are
/// allocated separately and owned directly by the context.
pub enum MaybeInstanceOwned<T> {
    /// The data is owned here.
    Host(Box<UnsafeCell<T>>),

    /// The data is stored inline in the `VMContext` of an instance.
    Instance(NonNull<T>),
}

impl<T> MaybeInstanceOwned<T> {
    /// Returns underlying pointer to the VM data.
    pub fn as_ptr(&self) -> NonNull<T> {
        match self {
            Self::Host(p) => unsafe { NonNull::new_unchecked(p.get()) },
            Self::Instance(p) => *p,
        }
    }
}

impl<T> std::fmt::Debug for MaybeInstanceOwned<T>
where
    T: std::fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(p) => {
                write!(f, "host(")?;
                p.as_ref().fmt(f)?;
                write!(f, ")")
            }
            Self::Instance(p) => {
                write!(f, "instance(")?;
                unsafe { p.as_ref().fmt(f)? };
                write!(f, ")")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "object used with the wrong context")]
    fn a_handle_used_with_other_objects_panics() {
        let mut ours = StoreObjects::default();
        let theirs = StoreObjects::default();
        let handle = StoreHandle::new(&mut ours, VMFunctionEnvironment::new(1u8));
        handle.get(&theirs);
    }
}

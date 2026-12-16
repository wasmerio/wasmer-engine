//! Function names indexed by the module's existing function indices.

use crate::{
    FunctionIndex, SerializeError,
    entity::{ArchivedPrimaryMap, PrimaryMap},
    metadata::PayloadSource,
};
use bytes::Bytes;
use rkyv::{
    Archive, Deserialize, Place, Serialize,
    rancor::{Error, Fallible, Source},
    ser::{Allocator, Writer},
    vec::{ArchivedVec, VecResolver},
    with::{AsString, Map, With},
};
use std::sync::{Arc, LazyLock};
use yoke::Yoke;

type Names = PrimaryMap<FunctionIndex, Option<String>>;
type ArchivedNames = ArchivedPrimaryMap<FunctionIndex, Option<String>>;

/// Immutable function names. Each present slot is indexed directly, including imports.
#[derive(Clone)]
pub struct FunctionNames(pub(crate) Yoke<&'static ArchivedNames, Arc<Bytes>>);

impl FunctionNames {
    /// Freeze a function-indexed table. An absent slot differs from an empty name.
    pub fn from_map(names: Names) -> Result<Self, SerializeError> {
        if names.is_empty() {
            return Ok(Self::default());
        }
        Self::freeze(&names).map_err(|e| SerializeError::Generic(e.to_string()))
    }

    fn freeze(names: &Names) -> Result<Self, Error> {
        let bytes = Bytes::from_owner(rkyv::to_bytes::<Error>(names)?);
        Yoke::try_attach_to_cart(Arc::new(bytes), |bytes| {
            rkyv::access::<ArchivedNames, Error>(bytes)
        })
        .map(Self)
    }

    /// Borrow a name without allocating or walking a tree.
    pub fn get(&self, index: FunctionIndex) -> Option<&str> {
        self.0.get().get(index)?.as_deref()
    }

    /// Visit named functions in index order, skipping anonymous slots.
    pub fn iter(&self) -> impl Iterator<Item = (FunctionIndex, &str)> {
        self.0
            .get()
            .iter()
            .filter_map(|(i, name)| Some((i, name.as_deref()?)))
    }

    /// Count named functions by scanning the slots, skipping anonymous ones.
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    /// Whether all functions are anonymous.
    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }
}

impl Default for FunctionNames {
    fn default() -> Self {
        static EMPTY: LazyLock<FunctionNames> =
            LazyLock::new(|| FunctionNames::freeze(&Names::new()).expect("valid empty name table"));
        EMPTY.clone()
    }
}

impl PartialEq for FunctionNames {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(*self.0.get(), *other.0.get()) || self.iter().eq(other.iter())
    }
}
impl Eq for FunctionNames {}

impl std::fmt::Debug for FunctionNames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

#[cfg(feature = "enable-serde")]
impl serde::Serialize for FunctionNames {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.get().values().map(|slot| slot.as_deref()))
    }
}

#[cfg(feature = "enable-serde")]
impl<'de> serde::Deserialize<'de> for FunctionNames {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let slots: Vec<Option<String>> = serde::Deserialize::deserialize(de)?;
        Self::from_map(slots.into_iter().collect()).map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for FunctionNames {
    fn size_of_val(&self, tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        let mut size = size_of::<Self>();
        if tracker.track(std::ptr::from_ref(*self.0.get()).cast()) {
            size += size_of::<ArchivedNames>() + size_of_val(self.0.get().values().as_slice());
            // Short strings are already included in the slot size.
            size += self
                .iter()
                .map(|(_, name)| name.len())
                .filter(|&len| len > rkyv::string::repr::INLINE_CAPACITY)
                .sum::<usize>();
        }
        size
    }
}

impl Archive for FunctionNames {
    type Archived = ArchivedNames;
    type Resolver = VecResolver;

    fn resolve(&self, resolver: VecResolver, out: Place<ArchivedNames>) {
        rkyv::munge::munge!(let ArchivedPrimaryMap { elems, .. } = out);
        ArchivedVec::resolve_from_len(self.0.get().values().len(), resolver, elems);
    }
}

impl<S: Fallible + Allocator + Writer + ?Sized> Serialize<S> for FunctionNames
where
    S::Error: Source,
{
    fn serialize(&self, serializer: &mut S) -> Result<VecResolver, S::Error> {
        // Preserve holes and borrow the strings while writing the vector.
        let slots: Vec<_> = self.0.get().values().map(|name| name.as_deref()).collect();
        With::<_, Map<Map<AsString>>>::cast(&slots).serialize(serializer)
    }
}

impl<D: Fallible + PayloadSource + ?Sized> Deserialize<FunctionNames, D> for ArchivedNames
where
    D::Error: Source,
{
    fn deserialize(&self, deserializer: &mut D) -> Result<FunctionNames, D::Error> {
        if self.values().len() == 0 {
            return Ok(FunctionNames::default());
        }
        if let Some(mapped) = deserializer.mapping()
            && std::ptr::eq(self, *mapped.names.0.get())
        {
            return Ok(mapped.names.clone());
        }
        let names: Names = self.deserialize(deserializer)?;
        FunctionNames::freeze(&names).map_err(D::Error::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_use_the_primary_map_layout_and_preserve_holes() {
        let names: Names = [
            None,
            Some("long_function_name_λ".into()),
            None,
            Some(String::new()),
        ]
        .into_iter()
        .collect();
        let compiled = FunctionNames::from_map(names.clone()).unwrap();
        let encoded = rkyv::to_bytes::<Error>(&compiled).unwrap();
        assert_eq!(
            encoded.as_slice(),
            rkyv::to_bytes::<Error>(&names).unwrap().as_slice()
        );
        let owned = rkyv::from_bytes::<FunctionNames, Error>(&encoded).unwrap();
        drop(encoded);
        let first = FunctionIndex::from_u32(1);
        assert_eq!(compiled, owned);
        assert_eq!(owned.len(), 2);
        assert_eq!(owned.get(FunctionIndex::from_u32(0)), None);
        assert_eq!(owned.get(FunctionIndex::from_u32(2)), None);
        assert_eq!(owned.get(FunctionIndex::from_u32(3)), Some(""));
        assert_eq!(owned.get(FunctionIndex::from_u32(99)), None);
        let cloned = owned.clone();
        assert_eq!(
            cloned.get(first).unwrap().as_ptr(),
            owned.get(first).unwrap().as_ptr()
        );
        drop(owned);
        assert_eq!(cloned.get(first), Some("long_function_name_λ"));
    }

    #[test]
    fn anonymous_modules_share_the_empty_table() {
        let empty = FunctionNames::from_map(Names::new()).unwrap();
        assert!(empty.is_empty());
        let encoded = rkyv::to_bytes::<Error>(&empty).unwrap();
        let decoded = rkyv::from_bytes::<FunctionNames, Error>(&encoded).unwrap();
        assert!(std::ptr::eq(*empty.0.get(), *decoded.0.get()));
    }
}

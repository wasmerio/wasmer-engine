//! Immutable function names in the native artifact's indexed representation.

use crate::{
    FunctionIndex, SerializeError, indexes::ArchivedFunctionIndex, metadata::PayloadSource,
};
use rkyv::{
    Archive, Deserialize, Place, Serialize,
    collections::btree_map::{ArchivedBTreeMap, BTreeMapResolver},
    rancor::{Error, Fallible, Source},
    ser::{Allocator, Writer},
    string::ArchivedString,
    with::{AsString, Identity, MapKV, With},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
};
use yoke::{Yoke, erased::ErasedArcCart};

type ArchivedNames = ArchivedBTreeMap<ArchivedFunctionIndex, ArchivedString>;

/// An immutable index of function names. Clones share the table and its strings.
#[derive(Clone)]
pub struct FunctionNames(Yoke<&'static ArchivedNames, ErasedArcCart>);

impl FunctionNames {
    /// Freeze a name map after translating the module's name section.
    pub fn from_map(names: BTreeMap<FunctionIndex, String>) -> Result<Self, SerializeError> {
        if names.is_empty() {
            return Ok(Self::default());
        }
        rkyv::to_bytes::<Error>(&names)
            .and_then(Self::from_bytes)
            .map_err(|e| SerializeError::Generic(e.to_string()))
    }

    fn from_bytes(bytes: rkyv::util::AlignedVec) -> Result<Self, Error> {
        let names =
            Yoke::<&'static ArchivedNames, _>::try_attach_to_cart(Arc::new(bytes), |bytes| {
                rkyv::access::<ArchivedNames, Error>(bytes)
            })?;
        Ok(Self(names.erase_arc_cart()))
    }

    pub(crate) fn from_module(
        module: Yoke<&'static rkyv::Archived<crate::ModuleInfo>, Arc<bytes::Bytes>>,
    ) -> Self {
        Self(
            module
                .map_project(|module, _| &module.function_names)
                .erase_arc_cart(),
        )
    }

    fn table(&self) -> &ArchivedNames {
        self.0.get()
    }

    /// Borrow a name by function index.
    pub fn get(&self, index: FunctionIndex) -> Option<&str> {
        self.table()
            .get(&ArchivedFunctionIndex::from(index))
            .map(ArchivedString::as_str)
    }

    /// Number of named functions.
    pub fn len(&self) -> usize {
        self.table().len()
    }

    /// Whether all functions are anonymous.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Visit named functions in ascending index order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (FunctionIndex, &str)> {
        entries(self.table())
    }
}

fn entries(names: &ArchivedNames) -> impl ExactSizeIterator<Item = (FunctionIndex, &str)> {
    names
        .iter()
        .map(|(index, name)| (FunctionIndex::from(index), name.as_str()))
}

impl Default for FunctionNames {
    fn default() -> Self {
        static EMPTY: LazyLock<FunctionNames> = LazyLock::new(|| {
            let empty = BTreeMap::<FunctionIndex, String>::new();
            rkyv::to_bytes::<Error>(&empty)
                .and_then(FunctionNames::from_bytes)
                .expect("valid empty name table")
        });
        EMPTY.clone()
    }
}

impl PartialEq for FunctionNames {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.table(), other.table()) || self.iter().eq(other.iter())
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
        serializer.collect_map(self.iter())
    }
}

#[cfg(feature = "enable-serde")]
impl<'de> serde::Deserialize<'de> for FunctionNames {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::from_map(serde::Deserialize::deserialize(deserializer)?)
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for FunctionNames {
    fn size_of_val(&self, tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        let mut size = std::mem::size_of_val(self);
        if tracker.track(std::ptr::from_ref(self.table()).cast()) {
            // The backing bytes may cover the entire artifact. Count only the name payload.
            size += size_of::<ArchivedNames>()
                + self
                    .iter()
                    .map(|(_, name)| size_of::<FunctionIndex>() + name.len())
                    .sum::<usize>();
        }
        size
    }
}

// Preserve the BTreeMap<FunctionIndex, String> layout without cloning strings.
type BorrowedNames<'a> = With<BTreeMap<FunctionIndex, &'a str>, MapKV<Identity, AsString>>;

impl Archive for FunctionNames {
    type Archived = ArchivedNames;
    type Resolver = BTreeMapResolver;

    fn resolve(&self, resolver: Self::Resolver, out: Place<Self::Archived>) {
        ArchivedNames::resolve_from_len(self.len(), resolver, out);
    }
}

impl<S: Fallible + Allocator + Writer + ?Sized> Serialize<S> for FunctionNames
where
    S::Error: Source,
{
    fn serialize(&self, serializer: &mut S) -> Result<Self::Resolver, S::Error> {
        BorrowedNames::cast(&self.iter().collect()).serialize(serializer)
    }
}

impl<D: Fallible + PayloadSource + ?Sized> Deserialize<FunctionNames, D> for ArchivedNames
where
    D::Error: Source,
{
    fn deserialize(&self, deserializer: &mut D) -> Result<FunctionNames, D::Error> {
        if self.is_empty() {
            return Ok(FunctionNames::default());
        }
        if let Some(mapped) = deserializer.mapping()
            && std::ptr::eq(self, mapped.names.table())
        {
            return Ok(mapped.names.clone());
        }
        // Borrowed input can disappear immediately after deserialization.
        let names = entries(self).collect();
        rkyv::to_bytes::<Error>(BorrowedNames::cast(&names))
            .and_then(FunctionNames::from_bytes)
            .map_err(D::Error::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[test]
    fn immutable_names_preserve_the_original_archive_layout() {
        let mut names = (0..64)
            .map(|i| (FunctionIndex::from_u32(3 * i), format!("name_{i}")))
            .collect::<BTreeMap<_, _>>();
        let first = FunctionIndex::from_u32(0);
        names.insert(first, "long_function_name_λ".into());
        let compiled = FunctionNames::from_map(names.clone()).unwrap();
        let bytes = Bytes::from(rkyv::to_bytes::<Error>(&names).unwrap().into_vec());
        let range = bytes.as_ptr_range();
        let owned = rkyv::from_bytes::<FunctionNames, Error>(&bytes).unwrap();
        drop(bytes);
        assert_eq!(compiled, owned);
        assert!(!range.contains(&owned.get(first).unwrap().as_ptr()));
        assert_eq!(owned.len(), names.len());
        assert!(owned.iter().eq(names.iter().map(|(k, v)| (*k, v.as_str()))));
        let cloned = owned.clone();
        assert_eq!(
            cloned.get(first).unwrap().as_ptr(),
            owned.get(first).unwrap().as_ptr()
        );
        drop(owned);
        for (index, name) in &names {
            assert_eq!(cloned.get(*index), Some(name.as_str()));
        }
        assert_eq!(cloned.get(FunctionIndex::from_u32(1)), None);
        let encoded = rkyv::to_bytes::<Error>(&cloned).unwrap();
        let old = rkyv::from_bytes::<BTreeMap<FunctionIndex, String>, Error>(&encoded).unwrap();
        assert_eq!(old, names);
    }

    #[test]
    fn anonymous_modules_share_the_empty_table() {
        let empty = FunctionNames::from_map(BTreeMap::new()).unwrap();
        assert!(empty.is_empty());
        assert_eq!(empty.iter().next(), None);
        assert_eq!(empty.get(FunctionIndex::from_u32(0)), None);
        let encoded = rkyv::to_bytes::<Error>(&empty).unwrap();
        let decoded = rkyv::from_bytes::<FunctionNames, Error>(&encoded).unwrap();
        assert!(std::ptr::eq(empty.table(), decoded.table()));
    }
}

//! Function names in native artifacts are already indexed by function number.

use crate::{FunctionIndex, indexes::ArchivedFunctionIndex, metadata::PayloadSource};
use bytes::Bytes;
use rkyv::{
    Archive, Deserialize, Place, Serialize,
    collections::btree_map::{ArchivedBTreeMap, BTreeMapResolver},
    rancor::{Fallible, Source},
    ser::{Allocator, Writer},
    string::ArchivedString,
};
use std::{
    collections::HashMap,
    ops::{ControlFlow, Deref, DerefMut},
    sync::{Arc, OnceLock},
};

type Names = HashMap<FunctionIndex, String>;
type ArchivedNames = ArchivedBTreeMap<ArchivedFunctionIndex, ArchivedString>;
type NameTable<'a> = &'a ArchivedNames;

self_cell::self_cell! {
    struct MappedNames {
        owner: Bytes,
        #[covariant]
        dependent: NameTable,
    }
}

/// Function names held in memory or looked up directly in a mapped artifact.
/// Use [`Self::lookup`] for individual names. Accessing the underlying hash map
/// (for example, to edit it) materializes all names once.
#[derive(Clone, Default)]
#[cfg_attr(
    feature = "enable-serde",
    derive(serde::Deserialize),
    serde(from = "Names")
)]
pub struct FunctionNames {
    owned: OnceLock<Names>,
    mapped: Option<Arc<MappedNames>>,
}

impl FunctionNames {
    /// Borrow one name without allocating strings for other functions.
    pub fn lookup(&self, index: FunctionIndex) -> Option<&str> {
        if let Some(owned) = self.owned.get() {
            return owned.get(&index).map(String::as_str);
        }
        let names = self.mapped.as_ref()?.borrow_dependent();
        names
            .get(&ArchivedFunctionIndex::from(index))
            .map(ArchivedString::as_str)
    }

    /// Number of named functions.
    pub fn len(&self) -> usize {
        self.owned.get().map_or_else(
            || {
                self.mapped
                    .as_ref()
                    .map_or(0, |m| m.borrow_dependent().len())
            },
            Names::len,
        )
    }

    /// Whether all functions are anonymous.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl From<Names> for FunctionNames {
    fn from(names: Names) -> Self {
        Self {
            owned: names.into(),
            mapped: None,
        }
    }
}

fn collect_names(names: &ArchivedNames) -> Names {
    let mut result = Names::with_capacity(names.len());
    names.visit::<()>(|key, value| {
        result.insert(FunctionIndex::from(key), value.as_str().to_owned());
        ControlFlow::Continue(())
    });
    result
}

impl Deref for FunctionNames {
    type Target = Names;

    fn deref(&self) -> &Names {
        self.owned.get_or_init(|| {
            self.mapped
                .as_ref()
                .map_or_else(Names::new, |m| collect_names(m.borrow_dependent()))
        })
    }
}

impl DerefMut for FunctionNames {
    fn deref_mut(&mut self) -> &mut Names {
        let _ = Self::deref(self);
        self.mapped = None;
        self.owned.get_mut().expect("initialized by Deref")
    }
}

impl PartialEq for FunctionNames {
    fn eq(&self, other: &Self) -> bool {
        self.deref() == other.deref()
    }
}

impl Eq for FunctionNames {}

impl std::fmt::Debug for FunctionNames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.deref().fmt(f)
    }
}

#[cfg(feature = "enable-serde")]
impl serde::Serialize for FunctionNames {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(self.deref(), serializer)
    }
}

#[cfg(feature = "artifact-size")]
impl loupe::MemoryUsage for FunctionNames {
    fn size_of_val(&self, tracker: &mut dyn loupe::MemoryUsageTracker) -> usize {
        std::mem::size_of_val(self)
            + self.owned.get().map_or(0, |map| {
                map.size_of_val(tracker) - std::mem::size_of_val(map)
            })
    }
}

// Keep the artifact layout of BTreeMap<FunctionIndex, String>.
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
        let mut entries: Vec<_> = self.iter().collect();
        entries.sort_unstable_by_key(|(index, _)| **index);
        ArchivedNames::serialize_from_ordered_iter::<_, _, _, FunctionIndex, String, _>(
            entries.into_iter(),
            serializer,
        )
    }
}

impl<D: Fallible + PayloadSource + ?Sized> Deserialize<FunctionNames, D> for ArchivedNames {
    fn deserialize(&self, deserializer: &mut D) -> Result<FunctionNames, D::Error> {
        if self.is_empty() {
            return Ok(FunctionNames::default());
        }
        // The archive owner must also cover out-of-line strings and tree
        // nodes before the root. Bind a checked view to that exact owner.
        if let Some(bytes) = deserializer.archive()
            && let Some(pos) =
                (std::ptr::from_ref(self) as usize).checked_sub(bytes.as_ptr() as usize)
            && pos < bytes.len()
            && let Ok(table) = MappedNames::try_new(bytes.clone(), |owner| {
                rkyv::api::high::access_pos::<ArchivedNames, rkyv::rancor::Error>(owner, pos)
            })
        {
            return Ok(FunctionNames {
                owned: OnceLock::new(),
                mapped: Some(Arc::new(table)),
            });
        }
        Ok(collect_names(self).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MappedDeserializer;
    use rkyv::rancor::Error;
    use std::collections::BTreeMap;

    #[test]
    fn mapped_name_lookup_preserves_the_original_archive_layout() {
        let names = (0..64)
            .map(|i| (FunctionIndex::from_u32(3 * i), format!("name_{i}")))
            .collect::<BTreeMap<_, _>>();
        let bytes = Bytes::from(rkyv::to_bytes::<Error>(&names).unwrap().into_vec());
        let archived = rkyv::access::<ArchivedNames, Error>(&bytes).unwrap();
        let mut deserializer = MappedDeserializer::new(bytes.clone());
        let mapped =
            rkyv::api::deserialize_using::<FunctionNames, _, Error>(archived, &mut deserializer)
                .unwrap();
        drop(deserializer);
        drop(bytes);

        assert_eq!(mapped.len(), names.len());
        for (index, name) in &names {
            assert_eq!(mapped.lookup(*index), Some(name.as_str()));
        }
        assert_eq!(mapped.lookup(FunctionIndex::from_u32(1)), None);
        assert!(mapped.owned.get().is_none());

        let mut edited = mapped.clone();
        let first = FunctionIndex::from_u32(0);
        edited.insert(first, "changed".to_owned());
        assert_eq!(edited.lookup(first), Some("changed"));
        assert_eq!(mapped.lookup(first), Some("name_0"));

        let encoded = rkyv::to_bytes::<Error>(&mapped).unwrap();
        let old = rkyv::from_bytes::<BTreeMap<FunctionIndex, String>, Error>(&encoded).unwrap();
        assert_eq!(old, names);
    }
}

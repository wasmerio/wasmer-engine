//! Serialization of compilation metadata embedded in native artifacts.

use crate::types::initializers::{DataInitializers, MappedModule};
use crate::types::module::{ArchivedCompileModuleInfo, CompileModuleInfo};
use bytes::Bytes;
use std::sync::Arc;
use wasmer_types::{DeserializeError, SerializeError};

impl CompileModuleInfo {
    /// Serialize compilation metadata into bytes.
    pub fn serialize(&self) -> Result<Vec<u8>, SerializeError> {
        rkyv::to_bytes::<rkyv::rancor::Error>(self)
            .map(|v| v.into_vec())
            .map_err(|e| SerializeError::Generic(e.to_string()))
    }

    /// Deserialize compilation metadata without validating the archive.
    ///
    /// # Safety
    /// The bytes must contain a valid archive of `CompileModuleInfo`.
    pub unsafe fn deserialize_unchecked(metadata_slice: &[u8]) -> Result<Self, DeserializeError> {
        unsafe {
            let archived = Self::archive_from_slice(metadata_slice)?;
            Self::deserialize_from_archive(archived)
        }
    }

    /// Deserialize compilation metadata, validating the archive first.
    pub fn deserialize(metadata_slice: &[u8]) -> Result<Self, DeserializeError> {
        let archived = Self::archive_from_slice_checked(metadata_slice)?;
        Self::deserialize_from_archive(archived)
    }

    /// Validate the metadata before sharing any of its payloads with the module.
    pub(crate) fn deserialize_mapped(bytes: Bytes) -> Result<Self, DeserializeError> {
        use rkyv::{
            Deserialize,
            rancor::{Error, Strategy},
        };
        // Validate once, binding all relative pointers to the immutable mapping.
        let mapping = Arc::new(MappedModule::try_new(bytes, |owner| {
            Self::archive_from_slice_checked(owner)
        })?);
        let archived = mapping.borrow_dependent();
        let mut deserializer =
            wasmer_types::MappedDeserializer::new(mapping.borrow_owner().clone());
        let de = Strategy::<_, Error>::wrap(&mut deserializer);
        // Decode all other fields with a single pool, as in the derived deserializer.
        let mut decode = || -> Result<Self, Error> {
            Ok(Self {
                features: archived.features.deserialize(de)?,
                module: archived.module.deserialize(de)?,
                memory_styles: archived.memory_styles.deserialize(de)?,
                table_styles: archived.table_styles.deserialize(de)?,
                function_max_stack_usage: archived.function_max_stack_usage.deserialize(de)?,
                data_initializers: if archived.data_initializers.is_empty() {
                    DataInitializers::default()
                } else {
                    DataInitializers::from_mapping(mapping.clone())
                },
                cpu_features: archived.cpu_features.deserialize(de)?,
                host_interrupts: archived.host_interrupts.deserialize(de)?,
            })
        };
        decode()
            .map(Self::with_segment_count)
            .map_err(|e| DeserializeError::CorruptedBinary(e.to_string()))
    }

    /// Access archived compilation metadata without validation.
    ///
    /// # Safety
    /// The bytes must contain a valid archive of `CompileModuleInfo`.
    pub unsafe fn archive_from_slice(
        metadata_slice: &[u8],
    ) -> Result<&ArchivedCompileModuleInfo, DeserializeError> {
        unsafe { Ok(rkyv::access_unchecked(metadata_slice)) }
    }

    /// Access archived compilation metadata after validating it.
    pub fn archive_from_slice_checked(
        metadata_slice: &[u8],
    ) -> Result<&ArchivedCompileModuleInfo, DeserializeError> {
        rkyv::access::<_, rkyv::rancor::Error>(metadata_slice)
            .map_err(|e| DeserializeError::CorruptedBinary(e.to_string()))
    }

    /// Deserialize compilation metadata from an archive.
    pub fn deserialize_from_archive(
        archived: &ArchivedCompileModuleInfo,
    ) -> Result<Self, DeserializeError> {
        let info: Self = rkyv::deserialize::<_, rkyv::rancor::Error>(archived)
            .map_err(|e| DeserializeError::CorruptedBinary(e.to_string()))?;
        Ok(info.with_segment_count())
    }

    fn with_segment_count(mut self) -> Self {
        // The archive holds the segments themselves, not their number.
        Arc::make_mut(&mut self.module).num_active_data_segments = self.data_initializers.len();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmer_types::{
        DataIndex, DataInitializerLocation, InitExpr, InitExprOp, MemoryIndex, ModuleInfo,
        OwnedDataInitializer, entity::EntityRef,
    };

    #[test]
    fn mapped_payloads_share_the_validated_archive() {
        let mut module = ModuleInfo::default();
        let custom = module
            .custom_sections_data
            .push(Bytes::from_static(b"custom"));
        let named = wasmer_types::FunctionIndex::new(8);
        module
            .function_names
            .insert(named, "long_function_name".into());
        let passive = DataIndex::new(1);
        module
            .passive_data
            .insert(passive, Bytes::from_static(b"passive"));
        module.num_active_data_segments = 1;
        let original = CompileModuleInfo {
            module: Arc::new(module),
            features: Default::default(),
            memory_styles: Default::default(),
            table_styles: Default::default(),
            function_max_stack_usage: Default::default(),
            data_initializers: vec![OwnedDataInitializer {
                location: DataInitializerLocation {
                    memory_index: MemoryIndex::new(0),
                    offset_expr: InitExpr::new([InitExprOp::I32Const(0)]),
                },
                data: Bytes::from_static(b"active"),
            }]
            .into_boxed_slice()
            .into(),
            cpu_features: 0,
            host_interrupts: false,
        };

        let bytes = Bytes::from(original.serialize().unwrap());
        let mapped = CompileModuleInfo::deserialize_mapped(bytes.clone()).unwrap();
        let range = bytes.as_ptr_range();
        let owned = CompileModuleInfo::deserialize(&bytes).unwrap();
        assert!(!range.contains(&owned.module.custom_sections_data[custom].as_ptr()));
        assert!(!range.contains(&owned.module.passive_data[&passive].as_ptr()));
        assert!(!range.contains(&owned.data_initializers[0].data.as_ptr()));
        assert_eq!(owned, original);

        let name = mapped.module.function_names.lookup(named).unwrap();
        assert_eq!(name, "long_function_name");
        assert!(range.contains(&name.as_ptr()));
        assert_eq!(mapped.module.num_active_data_segments, 1);
        let segments = mapped.data_initializers.archived().unwrap();
        assert!(range.contains(&segments.as_ptr().cast()));
        assert!(range.contains(&segments[0].data.as_ptr()));
        let mut edited = mapped.clone();
        edited.data_initializers[0].data = Bytes::from_static(b"changed");
        assert!(edited.data_initializers.archived().is_none());
        let round_trip = CompileModuleInfo::deserialize(&edited.serialize().unwrap()).unwrap();
        assert_eq!(round_trip.data_initializers[0].data.as_ref(), b"changed");
        assert_eq!(segments[0].data.get(), b"active");
        assert!(range.contains(&mapped.data_initializers[0].data.as_ptr()));
        assert!(range.contains(&mapped.module.custom_sections_data[custom].as_ptr()));
        assert!(range.contains(&mapped.module.passive_data[&passive].as_ptr()));
        drop(bytes);
        assert_eq!(mapped.module.get_function_name(named), "long_function_name");
        assert_eq!(mapped, original);
        assert_eq!(
            CompileModuleInfo::deserialize(&mapped.serialize().unwrap()).unwrap(),
            original
        );
    }

    #[test]
    fn passive_slices_with_the_same_start_keep_their_lengths() {
        let mut module = ModuleInfo::default();
        let bytes = Bytes::from_static(b"prefix and suffix");
        module
            .passive_data
            .insert(DataIndex::new(0), bytes.slice(..6));
        module.passive_data.insert(DataIndex::new(1), bytes);
        module.passive_data.insert(DataIndex::new(2), Bytes::new());

        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&module).unwrap();
        let decoded = rkyv::from_bytes::<ModuleInfo, rkyv::rancor::Error>(&encoded).unwrap();
        assert_eq!(decoded.passive_data, module.passive_data);
    }

    #[test]
    fn mapped_metadata_requires_a_valid_archive() {
        assert!(matches!(
            CompileModuleInfo::deserialize_mapped(Bytes::from_static(b"invalid")),
            Err(DeserializeError::CorruptedBinary(_))
        ));
    }
}

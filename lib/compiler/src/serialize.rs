//! Serialization of compilation metadata embedded in native artifacts.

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
        // Keep an aligned copy alive for names and byte slices.
        let mut bytes = rkyv::util::AlignedVec::<16>::with_capacity(metadata_slice.len());
        bytes.extend_from_slice(metadata_slice);
        Self::deserialize_mapped(Bytes::from_owner(bytes))
    }

    /// Validate the metadata before sharing any of its payloads with the module.
    pub(crate) fn deserialize_mapped(bytes: Bytes) -> Result<Self, DeserializeError> {
        use yoke::Yoke;

        // The name table and payload slices share the checked archive.
        let archive = Yoke::<&'static ArchivedCompileModuleInfo, _>::try_attach_to_cart(
            Arc::new(bytes),
            |bytes| Self::archive_from_slice_checked(bytes),
        )?;
        let mut deserializer = wasmer_types::MappedDeserializer::new(
            archive.map_project_cloned(|m, _| m.module.get()),
        );
        rkyv::api::deserialize_using::<Self, _, rkyv::rancor::Error>(
            *archive.get(),
            &mut deserializer,
        )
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
    use crate::types::initializers::DataInitializers;
    use wasmer_types::{
        DataIndex, DataInitializer, DataOffset, InitExpr, InitExprOp, MemoryIndex, ModuleInfo,
        entity::EntityRef,
    };

    #[test]
    fn mapped_payloads_share_the_validated_archive() {
        let mut module = ModuleInfo::default();
        let custom = module
            .custom_sections_data
            .push(Bytes::from_static(b"custom"));
        let named = wasmer_types::FunctionIndex::new(1);
        module.function_names = wasmer_types::FunctionNames::from_map(
            [None, Some("long_function_name".into())]
                .into_iter()
                .collect(),
        )
        .unwrap();
        let passive = DataIndex::new(1);
        module
            .passive_data
            .insert(passive, Bytes::from_static(b"passive"));
        module.num_active_data_segments = 1;
        let memory_index = MemoryIndex::from_u32(0x0102_0304);
        let original = CompileModuleInfo {
            module: Arc::new(module),
            features: Default::default(),
            memory_styles: Default::default(),
            table_styles: Default::default(),
            function_max_stack_usage: Default::default(),
            data_initializers: DataInitializers::new(
                Box::new([DataInitializer {
                    memory_index,
                    offset: DataOffset::Constant(0),
                    length: 6,
                }]),
                Bytes::from_static(b"active"),
            )
            .unwrap(),
            cpu_features: 0,
            host_interrupts: false,
        };

        let bytes = Bytes::from(original.serialize().unwrap());
        let mapped = CompileModuleInfo::deserialize_mapped(bytes.clone()).unwrap();
        let range = bytes.as_ptr_range();
        let owned = CompileModuleInfo::deserialize(&bytes).unwrap();
        assert!(!range.contains(&owned.module.custom_sections_data[custom].as_ptr()));
        assert!(!range.contains(&owned.module.passive_data[&passive].as_ptr()));
        assert!(!range.contains(&owned.data_initializers.iter().next().unwrap().1.as_ptr()));
        assert_eq!(owned, original);
        let archive = CompileModuleInfo::archive_from_slice_checked(&bytes).unwrap();
        assert_eq!(
            CompileModuleInfo::deserialize_from_archive(archive).unwrap(),
            original
        );

        let name = mapped.module.function_names.get(named).unwrap();
        assert_eq!(name, "long_function_name");
        let names = mapped.module.function_names.clone();
        assert_eq!(names.get(named).unwrap().as_ptr(), name.as_ptr());
        assert!(!range.contains(&owned.module.function_names.get(named).unwrap().as_ptr()));
        assert!(range.contains(&name.as_ptr()));
        assert_eq!(mapped.module.num_active_data_segments, 1);
        let segments = mapped.data_initializers.clone();
        let (segment, payload) = segments.iter().next().unwrap();
        assert_eq!(segment.memory_index, memory_index);
        assert!(range.contains(&payload.as_ptr()));
        assert_eq!(
            mapped.data_initializers.iter().next().unwrap().1.as_ptr(),
            payload.as_ptr()
        );
        assert!(range.contains(&mapped.module.custom_sections_data[custom].as_ptr()));
        assert!(range.contains(&mapped.module.passive_data[&passive].as_ptr()));
        drop(bytes);
        assert_eq!(mapped.module.get_function_name(named), "long_function_name");
        assert_eq!(mapped, original);
        assert_eq!(
            CompileModuleInfo::deserialize(&mapped.serialize().unwrap()).unwrap(),
            original
        );
        drop(mapped);
        assert_eq!(segments.iter().next().unwrap().1, b"active");
        assert_eq!(owned.data_initializers, segments);
        assert_eq!(names.get(named), Some("long_function_name"));
    }

    #[test]
    fn data_offsets_round_trip() {
        use rkyv::rancor::Error;
        use wasmer_types::GlobalIndex;
        let offset = DataOffset::Expression(InitExpr::new([
            InitExprOp::GlobalGetI32(GlobalIndex::from_u32(3)),
            InitExprOp::I32Const(7),
            InitExprOp::I32Add,
        ]));
        let descriptors = [5, 0, 4].map(|length| DataInitializer {
            memory_index: MemoryIndex::from_u32(2),
            offset: offset.clone(),
            length,
        });
        let owned =
            DataInitializers::new(Box::new(descriptors), Bytes::from_static(b"firstlast")).unwrap();
        let original = rkyv::to_bytes::<Error>(&owned).unwrap();
        let decoded = rkyv::from_bytes::<DataInitializers, Error>(&original).unwrap();
        drop(original);
        assert_eq!(decoded, owned);
        assert_eq!(
            decoded.iter().map(|(_, data)| data).collect::<Vec<_>>(),
            [b"first".as_slice(), b"", b"last"]
        );
        assert_eq!(decoded.iter().nth(2).unwrap().1, b"last");

        let empty = DataInitializers::default();
        let encoded = rkyv::to_bytes::<Error>(&empty).unwrap();
        assert!(
            rkyv::from_bytes::<DataInitializers, Error>(&encoded)
                .unwrap()
                .is_empty()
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

use addr2line::gimli::{Dwarf, EndianArcSlice, LittleEndian, SectionId};
use crossbeam_channel::{Receiver, Sender, unbounded};
use indexmap::IndexSet;
use itertools::Itertools;
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Arc,
};
use wasmer_types::{LocalFunctionIndex, ModuleInfo, entity::PrimaryMap};

use crate::{
    DebugInfoLevel, FunctionBodyData, FunctionBucket, ModuleTranslationState,
    WASM_LARGE_FUNCTION_THRESHOLD, build_function_buckets,
    wasmparser::{BinaryReader, FunctionBody},
};

/// Index of an interned source file name in a [`WasmSourceMap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId(u32);

/// Index of an interned source directory in a [`WasmSourceMap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DirectoryId(u32);

/// An original source position associated with a Wasm operator.
#[derive(Clone, Copy, Debug)]
pub struct SourceLocation {
    /// Source file name.
    pub file: FileId,
    /// Directory containing the source file.
    pub directory: DirectoryId,
    /// One-based source line number.
    pub line: u32,
    /// Source column number.
    pub column: u32,
}

/// Source locations recovered from an input Wasm module's DWARF sections.
///
/// Wasm DWARF addresses are relative to the beginning of the code-section
/// payload, whereas [`FunctionBodyData`] offsets are relative to the complete
/// module. This map performs that translation once before parallel codegen.
#[derive(Default)]
pub struct WasmSourceMap {
    locations: BTreeMap<u64, SourceLocation>,
    files: IndexSet<String>,
    directories: IndexSet<String>,
}

/// Source locations, files, and directories collected from a single bucket of
/// functions.
#[derive(Default)]
struct WasmSourceMapChunk {
    locations: Vec<(u64, SourceLocation)>,
    files: IndexSet<String>,
    directories: IndexSet<String>,
}

type Reader = EndianArcSlice<LittleEndian>;
type Context = addr2line::Context<Reader>;

/// Maximum number of worker threads building source map chunks. Each worker
/// owns one `addr2line` context: building one is expensive, and it caches
/// lazily parsed line programs, so it is reused across all pulled buckets.
///
/// The limit is kept low because the parent thread merges every chunk by
/// inserting its entries into the `locations` `BTreeMap` one at a time. With
/// more workers, chunks would arrive faster than the parent can insert them.
const MAX_WORKERS: usize = 4;

fn source_map_worker(
    sections: &HashMap<SectionId, Arc<[u8]>>,
    code_base: u64,
    bucket_rx: Receiver<&FunctionBucket<'_>>,
    chunk_tx: &Sender<Result<WasmSourceMapChunk, String>>,
) -> Result<(), String> {
    let empty: Arc<[u8]> = Arc::from(&[][..]);
    let dwarf = Dwarf::<Reader>::load(|id: SectionId| {
        let data = sections.get(&id).unwrap_or(&empty).clone();
        Ok::<_, addr2line::gimli::Error>(Reader::new(data, LittleEndian))
    })
    .map_err(|err| format!("cannot parse DWARF file: {err}"))?;
    let context = Context::from_dwarf(dwarf)
        .map_err(|err| format!("cannot construct addr2line Context: {err}"))?;

    while let Ok(bucket) = bucket_rx.recv() {
        let chunk = WasmSourceMapChunk::new(&context, code_base, bucket)?;
        chunk_tx
            .send(Ok(chunk))
            .map_err(|err| format!("cannot send source map chunk: {err}"))?;
    }
    Ok(())
}

impl WasmSourceMapChunk {
    fn new(context: &Context, code_base: u64, bucket: &FunctionBucket<'_>) -> Result<Self, String> {
        let mut chunk = Self::default();
        for (_, input) in bucket.functions.iter() {
            let body = FunctionBody::new(BinaryReader::new(input.data, input.module_offset));
            let Ok(mut operators) = body.get_operators_reader() else {
                continue;
            };
            while !operators.eof() {
                let offset = operators.original_position();
                if operators.read().is_err() {
                    return Err("Wasm parsing error".to_string());
                }
                let address = offset.checked_sub(code_base).ok_or_else(|| {
                    format!(
                        "Wasm operator offset {offset} precedes code section offset {code_base}"
                    )
                })?;
                let Ok(Some(location)) = context.find_location(address) else {
                    continue;
                };
                let (Some(file), Some(line)) = (location.file, location.line) else {
                    continue;
                };
                let path = PathBuf::from(file);
                let directory = path
                    .parent()
                    .and_then(|p| p.to_str().map(|p| p.to_string()))
                    .unwrap_or_default();
                let filename = path
                    .file_name()
                    .and_then(|p| p.to_str().map(|p| p.to_string()))
                    .unwrap_or_default();
                chunk.locations.push((
                    offset,
                    SourceLocation {
                        file: FileId(chunk.files.insert_full(filename).0 as u32),
                        directory: DirectoryId(chunk.directories.insert_full(directory).0 as u32),
                        line,
                        column: location.column.unwrap_or(0),
                    },
                ));
            }
        }

        Ok(chunk)
    }
}

impl WasmSourceMap {
    /// Build a source map if the debug info level requires one; otherwise
    /// return an empty map.
    pub fn for_debug_info_level(
        level: DebugInfoLevel,
        pool: &rayon::ThreadPool,
        module: &ModuleInfo,
        translation: &ModuleTranslationState,
        functions: &PrimaryMap<LocalFunctionIndex, FunctionBodyData<'_>>,
    ) -> Result<Self, String> {
        match level {
            DebugInfoLevel::Source => Self::new(pool, module, translation, functions),
            DebugInfoLevel::Wasm => Ok(Self::default()),
        }
    }

    /// Build a source map for all local function operators in a module.
    fn new(
        pool: &rayon::ThreadPool,
        module: &ModuleInfo,
        translation: &ModuleTranslationState,
        functions: &PrimaryMap<LocalFunctionIndex, FunctionBodyData<'_>>,
    ) -> Result<Self, String> {
        let Some(code_base) = translation.code_section_offset() else {
            // We must support a Wasm modules without code section.
            return Ok(Self::default());
        };

        // Load the DWARF sections once; chunks share them cheaply via `Arc`.
        let mut sections = HashMap::new();
        Dwarf::<()>::load(|id: SectionId| {
            if let Some(data) = module.custom_sections(id.name()).next() {
                sections.insert(id, Arc::<[u8]>::from(data));
            }
            Ok::<_, ()>(())
        })
        .expect("infallible section loading");

        // Split functions (sorted by size) into buckets processed by workers.
        let buckets = build_function_buckets(functions, WASM_LARGE_FUNCTION_THRESHOLD / 4);

        let (bucket_tx, bucket_rx) = unbounded::<&FunctionBucket<'_>>();
        for bucket in buckets.iter() {
            bucket_tx.send(bucket).expect("bucket receiver is alive");
        }
        drop(bucket_tx);

        let available_threads = if pool.current_thread_index().is_some() {
            pool.current_num_threads().saturating_sub(1)
        } else {
            pool.current_num_threads()
        };
        let worker_count = MAX_WORKERS.min(available_threads).min(buckets.len());

        let (chunk_tx, chunk_rx) = unbounded::<Result<WasmSourceMapChunk, String>>();
        let sections = &sections;

        let mut locations = BTreeMap::new();
        let mut files = IndexSet::new();
        let mut directories = IndexSet::new();
        pool.in_place_scope(|scope| -> Result<(), String> {
            if worker_count == 0 {
                // No spare thread in the pool: process everything inline.
                source_map_worker(sections, code_base, bucket_rx, &chunk_tx)?;
            } else {
                for _ in 0..worker_count {
                    let (bucket_rx, chunk_tx) = (bucket_rx.clone(), chunk_tx.clone());
                    scope.spawn(move |_| {
                        // Forward the worker error to the consumer.
                        if let Err(err) =
                            source_map_worker(sections, code_base, bucket_rx, &chunk_tx)
                        {
                            let _ = chunk_tx.send(Err(err));
                        }
                    });
                }
                drop((bucket_rx, chunk_tx));
            }

            // Merge the chunks as they arrive and remap the chunk-local file
            // and directory IDs. Moving `chunk_rx` in makes an early return
            // drop it, which stops the workers.
            let chunk_rx = chunk_rx;
            for _ in 0..buckets.len() {
                let chunk = chunk_rx
                    .recv()
                    .map_err(|_| "source map worker terminated unexpectedly".to_string())??;
                let file_ids = chunk
                    .files
                    .into_iter()
                    .map(|file| files.insert_full(file).0 as u32)
                    .collect_vec();
                let directory_ids = chunk
                    .directories
                    .into_iter()
                    .map(|directory| directories.insert_full(directory).0 as u32)
                    .collect_vec();
                for (offset, location) in chunk.locations {
                    locations.insert(
                        offset,
                        SourceLocation {
                            file: FileId(file_ids[location.file.0 as usize]),
                            directory: DirectoryId(directory_ids[location.directory.0 as usize]),
                            ..location
                        },
                    );
                }
            }
            Ok(())
        })?;

        Ok(Self {
            locations,
            files,
            directories,
        })
    }

    /// Return the file name for an interned [`FileId`].
    pub fn file(&self, id: FileId) -> &str {
        &self.files[id.0 as usize]
    }

    /// Return the directory for an interned [`DirectoryId`].
    pub fn directory(&self, id: DirectoryId) -> &str {
        &self.directories[id.0 as usize]
    }

    /// Return the source location for a module-relative Wasm offset.
    pub fn get(&self, wasm_offset: u64) -> Option<&SourceLocation> {
        self.locations.get(&wasm_offset)
    }

    /// Return the first mapped source location in a function body.
    pub fn first_in_function(&self, body: &FunctionBodyData<'_>) -> Option<&SourceLocation> {
        self.locations
            .range(body.module_offset..body.module_offset.saturating_add(body.data.len() as u64))
            .next()
            .map(|(_, location)| location)
    }
}

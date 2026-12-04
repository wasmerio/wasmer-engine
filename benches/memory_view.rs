//! Micro-bench for copies between host buffers and guest memory through
//! `MemoryView::read` and `MemoryView::write`.
//!
//! Run from the repository root:
//!
//! ```shell
//! cargo bench --locked -p wasmer-workspace --features cranelift --bench memory_view
//! ```
//!
//!   * `frame` copies 3.7 MB (a 1280x720 RGBA frame) at an unaligned offset,
//!     moving through a 128 MiB memory so that the guest side is out of cache.
//!     `frame/memcpy-read` and `frame/memcpy-write` do the same copies with a
//!     plain `memcpy`, as a baseline for `read` and `write`;
//!     `frame/memcpy-read-aligned` and `frame/memcpy-write-aligned` do them
//!     with both the guest and host side page-aligned.
//!   * `small/<len>` copies a few bytes to a few KiB at an unaligned offset,
//!     in cache, which is what most host functions do.

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use wasmer_engine::{Memory, MemoryType, Store};

const PAGES: u32 = 2048; // 128 MiB
const FRAME: usize = 1280 * 720 * 4;
const SMALL: [usize; 5] = [8, 24, 64, 256, 4096];

fn memory_view(c: &mut Criterion) {
    let mut store = Store::default();
    let memory = Memory::new(&mut store, MemoryType::new(PAGES, Some(PAGES), true)).unwrap();
    let view = memory.view(&store);
    let size = view.data_size() as usize;
    // Start frames a page past each other, at an unaligned offset.
    let stride = FRAME + 4096;
    let frames = (size - 3) / stride;
    let aligned_offset = |i: usize| (i % frames) * stride;
    let offset = |i: usize| (aligned_offset(i) + 3) as u64;

    let mut group = c.benchmark_group("memory_view/frame");
    group.throughput(Throughput::Bytes(FRAME as u64));
    let mut buffer = vec![0u8; FRAME + 1];
    // A page-aligned host buffer for the aligned baselines.
    let mut aligned_storage = vec![0u8; FRAME + 4096];
    let start = aligned_storage.as_ptr().align_offset(4096);
    let aligned_buffer = &mut aligned_storage[start..start + FRAME];
    let mut i = 0;
    group.bench_function("read", |b| {
        b.iter(|| {
            i += 1;
            view.read(offset(i), &mut buffer[1..]).unwrap();
            black_box(&mut buffer);
        })
    });
    group.bench_function("write", |b| {
        b.iter(|| {
            i += 1;
            view.write(offset(i), black_box(&buffer[1..])).unwrap();
        })
    });
    let data = view.data_ptr();
    group.bench_function("memcpy-read", |b| {
        b.iter(|| {
            i += 1;
            // SAFETY: the frame is within the memory and doesn't overlap the buffer.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.add(offset(i) as usize),
                    buffer[1..].as_mut_ptr(),
                    FRAME,
                );
            }
            black_box(&mut buffer);
        })
    });
    group.bench_function("memcpy-write", |b| {
        b.iter(|| {
            i += 1;
            // SAFETY: the frame is within the memory and doesn't overlap the buffer.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    black_box(&buffer[1..]).as_ptr(),
                    data.add(offset(i) as usize),
                    FRAME,
                );
            }
        })
    });
    group.bench_function("memcpy-read-aligned", |b| {
        b.iter(|| {
            i += 1;
            // SAFETY: the frame is within the memory and doesn't overlap the buffer.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.add(aligned_offset(i)),
                    aligned_buffer.as_mut_ptr(),
                    FRAME,
                );
            }
            black_box(&mut *aligned_buffer);
        })
    });
    group.bench_function("memcpy-write-aligned", |b| {
        b.iter(|| {
            i += 1;
            // SAFETY: the frame is within the memory and doesn't overlap the buffer.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    black_box(&*aligned_buffer).as_ptr(),
                    data.add(aligned_offset(i)),
                    FRAME,
                );
            }
        })
    });
    group.finish();

    let mut group = c.benchmark_group("memory_view/small");
    let mut buffer = vec![0u8; 4097];
    for len in SMALL {
        group.throughput(Throughput::Bytes(len as u64));
        group.bench_function(format!("read/{len}"), |b| {
            b.iter(|| {
                view.read(black_box(3), &mut buffer[1..1 + black_box(len)])
                    .unwrap();
                black_box(&mut buffer);
            })
        });
        group.bench_function(format!("write/{len}"), |b| {
            b.iter(|| {
                view.write(black_box(3), black_box(&buffer[1..1 + len]))
                    .unwrap();
            })
        });
    }
    group.finish();
}

criterion_group!(benches, memory_view);
criterion_main!(benches);

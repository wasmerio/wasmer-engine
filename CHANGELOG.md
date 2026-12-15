# Changelog

## [8.0.0-alpha.4](https://github.com/wasmerio/wasmer-engine/compare/v8.0.0-alpha.3...v8.0.0-alpha.4) (2026-12-15)


### Features

* proper error message: Table (exnref) ([#173](https://github.com/wasmerio/wasmer-engine/issues/173)) ([a0a2245](https://github.com/wasmerio/wasmer-engine/commit/a0a22454207ad5d3a8fc12da5b37a831097b8b00))


### Bug Fixes

* **Memory+LLVM:** fix size type used for large Dynamic memory ([#176](https://github.com/wasmerio/wasmer-engine/issues/176)) ([f3b9998](https://github.com/wasmerio/wasmer-engine/commit/f3b9998e7e07b625dc386cec1800396b9613191b))

## [8.0.0-alpha.3](https://github.com/wasmerio/wasmer-engine/compare/v8.0.0-alpha.2...v8.0.0-alpha.3) (2026-12-15)


### ⚠ BREAKING CHANGES

* reject modules built by different compilers in one Store ([#183](https://github.com/wasmerio/wasmer-engine/issues/183))

### Features

* **Compiler:** add debug_info_level option ([#189](https://github.com/wasmerio/wasmer-engine/issues/189)) ([38df90d](https://github.com/wasmerio/wasmer-engine/commit/38df90d1d5d403eb7c6c04c5ebde8fbc0c4a83bd))
* **compiler:** link libwild only with the compiler feature ([b3f7d26](https://github.com/wasmerio/wasmer-engine/commit/b3f7d26748d46472b407c3b154ccaa6825c9ddec))
* **compiler:** link libwild only with the compiler feature ([d9bd004](https://github.com/wasmerio/wasmer-engine/commit/d9bd004f5b1c3e42895fa325d3c863166f11e438))
* reject modules built by different compilers in one Store ([#183](https://github.com/wasmerio/wasmer-engine/issues/183)) ([125c36e](https://github.com/wasmerio/wasmer-engine/commit/125c36efbc2e44cd68f939b05984f36638dd4192))
* **Table:** move budget limit into Store ([#177](https://github.com/wasmerio/wasmer-engine/issues/177)) ([c7910ff](https://github.com/wasmerio/wasmer-engine/commit/c7910ff41940b352e8afb31486d787aacc770d6a))


### Bug Fixes

* **engine:** keep mmap artifact loads file backed ([b145a8b](https://github.com/wasmerio/wasmer-engine/commit/b145a8bf68bd635969d899df7138469ad0c6bc88))
* **engine:** keep mmap artifact loads file backed ([8fb59ba](https://github.com/wasmerio/wasmer-engine/commit/8fb59ba32336cff82e451a2bb505b3b3dfe69a53))
* **libcalls:** properly mark unsafe entry-points ([05e250b](https://github.com/wasmerio/wasmer-engine/commit/05e250b40d0e18b90cadf80eaf23bb3aec27aaf0))
* **libcalls:** properly mark unsafe entry-points ([616a1b2](https://github.com/wasmerio/wasmer-engine/commit/616a1b2f1341581000d6bed62b7d8a06f1363479))
* **LLVM:** ignore imported items for TBAA tags ([6d3575c](https://github.com/wasmerio/wasmer-engine/commit/6d3575c664a3b13bb6356f2449576ce70246c8fc))
* **LLVM:** ignore imported items for TBAA types ([1dd0451](https://github.com/wasmerio/wasmer-engine/commit/1dd045196e92f61db7ff251a299b2d2f1712ebec))
* **RawValue:** make union private ([#187](https://github.com/wasmerio/wasmer-engine/issues/187)) ([214b161](https://github.com/wasmerio/wasmer-engine/commit/214b161d90b32b438f9cd1aff86aaa7009472d4a))
* **Table+LLVM:** assume readonly Tables only if not exported ([#160](https://github.com/wasmerio/wasmer-engine/issues/160)) ([283419e](https://github.com/wasmerio/wasmer-engine/commit/283419e9232d7c7d043b4744cb0a6885e9f29586))


### Performance Improvements

* **WasmSourceMap:** build in parallel with lower mem footprint ([5cfae54](https://github.com/wasmerio/wasmer-engine/commit/5cfae54d4f4ff1d7d216a5114d4bfbdecdfeacbb))
* **WasmSourceMap:** build in parallel with lower mem footprint ([ba6ded0](https://github.com/wasmerio/wasmer-engine/commit/ba6ded037670ee78382a202b4527dcad07a8512b))

## [8.0.0-alpha.2](https://github.com/wasmerio/wasmer-engine/compare/v8.0.0-alpha.1...v8.0.0-alpha.2) (2026-12-11)


### ⚠ BREAKING CHANGES

* drop deprecated API points ([#166](https://github.com/wasmerio/wasmer-engine/issues/166))

### Features

* drop deprecated API points ([#166](https://github.com/wasmerio/wasmer-engine/issues/166)) ([9b6b870](https://github.com/wasmerio/wasmer-engine/commit/9b6b8702a63b534101c4fa416a3c2e29c9f91b6b))

## 8.0.0-alpha.1 - 10/12/2026

## Added

  - [#164](https://github.com/wasmerio/wasmer-engine/pull/164) feat(API)!: Sanitize the API - add typed entity errors, Table::fill and MemoryTypeBuilder
  - [#140](https://github.com/wasmerio/wasmer-engine/pull/140) feat(c-api): add a sound shared memory extension to the wasm-c-api
  - [#15](https://github.com/wasmerio/wasmer-engine/pull/15) feat(c-api): add engine-independent extension hooks
  - [#14](https://github.com/wasmerio/wasmer-engine/pull/14) feat(c-api): add the engine-only C API crates
  - [#75](https://github.com/wasmerio/wasmer-engine/pull/75) feat(api): add AsyncEnv::try_with, which fails where a shared store is busy
  - [#62](https://github.com/wasmerio/wasmer-engine/pull/62) feat(compiler): add `Artifact::size`
  - [#70](https://github.com/wasmerio/wasmer-engine/pull/70) feat(api): add the JS APIs a browser embedder needs
  - [#12](https://github.com/wasmerio/wasmer-engine/pull/12) chore: address clippy warnings

## Changed

  - [#163](https://github.com/wasmerio/wasmer-engine/pull/163) feat(API)!: take numbers of pages, make memory and table types private with accessors, and keep read-only tables in TableStyle
  - [#162](https://github.com/wasmerio/wasmer-engine/pull/162) feat(js): return a ready async import at once, and say when a guest cannot suspend
  - [#156](https://github.com/wasmerio/wasmer-engine/pull/156) chore: convert legacy README.md to test descriptions
  - [#154](https://github.com/wasmerio/wasmer-engine/pull/154) feat(Singlepass): improve register allocation API
  - [#149](https://github.com/wasmerio/wasmer-engine/pull/149) perf(compiler): register `.eh_frame` with libunwind as one section
  - [#131](https://github.com/wasmerio/wasmer-engine/pull/131) feat: wasm-based interrupt handling
  - [#150](https://github.com/wasmerio/wasmer-engine/pull/150) deps: cargo update (RUSTSEC-2026-0649)
  - [#126](https://github.com/wasmerio/wasmer-engine/pull/126) feat(Cranelift): support tail-call WA extension
  - [#148](https://github.com/wasmerio/wasmer-engine/pull/148) perf(js): read and type an instance's exports in one call
  - [#146](https://github.com/wasmerio/wasmer-engine/pull/146) perf(Artifact::deserialize_file): use mmap instead of extra copy
  - [#142](https://github.com/wasmerio/wasmer-engine/pull/142) perf(engine): make large MemoryView copies 2-2.5x faster
  - [#136](https://github.com/wasmerio/wasmer-engine/pull/136) chore: update comment about relaxed trunc SIMD operations
  - [#134](https://github.com/wasmerio/wasmer-engine/pull/134) perf(runtime): inline the typed-call entry and share the store-context thread-local
  - [#135](https://github.com/wasmerio/wasmer-engine/pull/135) perf(runtime): resume nested entries out of line
  - [#133](https://github.com/wasmerio/wasmer-engine/pull/133) Singlepass: use internally SystemV/AppleAarch64 calling conventions
  - [#125](https://github.com/wasmerio/wasmer-engine/pull/125) feat!(Memory): drop reset functionality
  - [#128](https://github.com/wasmerio/wasmer-engine/pull/128) feat(LLVM+AArch64): use direct SIMD instructions for some ops
  - [#72](https://github.com/wasmerio/wasmer-engine/pull/72) docs(api): document and test owning-thread execution on SharedStore
  - [#68](https://github.com/wasmerio/wasmer-engine/pull/68) feat(c-api): let an embedder raise the log level of its own targets
  - [#65](https://github.com/wasmerio/wasmer-engine/pull/65) test(api): rethrow a guest exception through a dynamic async import
  - [#64](https://github.com/wasmerio/wasmer-engine/pull/64) feat(api): compare `SharedStore` handles with `ptr_eq`
  - [#66](https://github.com/wasmerio/wasmer-engine/pull/66) feat(api): build the V8 backend from a prebuilt directory
  - [#60](https://github.com/wasmerio/wasmer-engine/pull/60) chore: merge main into refactor/native-async-single-stack
  - [#26](https://github.com/wasmerio/wasmer-engine/pull/26) perf(api): make typed calls and imports cheaper on the native backend
  - [#25](https://github.com/wasmerio/wasmer-engine/pull/25) perf(api): make a typed `call_async` allocation-free on the native backend
  - [#18](https://github.com/wasmerio/wasmer-engine/pull/18) feat(api)!: replace async calls with a borrow-based contract
  - [#76](https://github.com/wasmerio/wasmer-engine/pull/76) feat(c-api): let an extension share a store and take over its calls
  - [#22](https://github.com/wasmerio/wasmer-engine/pull/22) perf(api): make async calls and async imports cheaper on the native backend
  - [#101](https://github.com/wasmerio/wasmer-engine/pull/101) refactor(api)!: make VMExternRef crate-private
  - [#112](https://github.com/wasmerio/wasmer-engine/pull/112) perf(compiler)!: validate and compile modules outside the engine lock
  - [#106](https://github.com/wasmerio/wasmer-engine/pull/106) perf(js): erase the closure type of async and dynamic host functions
  - [#117](https://github.com/wasmerio/wasmer-engine/pull/117) test(async): pin yields, interrupts, panics and nesting for async imports
  - [#118](https://github.com/wasmerio/wasmer-engine/pull/118) feat(engine): describe global initializers and active data in ModuleInfo on every backend
  - [#114](https://github.com/wasmerio/wasmer-engine/pull/114) refactor!: rename the `wasmer` crate to `wasmer-engine`
  - [#1](https://github.com/wasmerio/wasmer-engine/pull/1) `dev` branch testing
  - [#9](https://github.com/wasmerio/wasmer-engine/pull/9) chore: simplify Cargo.toml and update dependencies
  - [#10](https://github.com/wasmerio/wasmer-engine/pull/10) deps(cranelift): bump to 0.138
  - [#28](https://github.com/wasmerio/wasmer-engine/pull/28) refactor(Cranelift): refactor EH-related section emission
  - [#95](https://github.com/wasmerio/wasmer-engine/pull/95) chore: include test-case for an issue
  - [#109](https://github.com/wasmerio/wasmer-engine/pull/109) chore(LLVM): simplify assigning names to expression/values
  - [#110](https://github.com/wasmerio/wasmer-engine/pull/110) drop(UserCompilerOptimizations): remove unused API
  - [#124](https://github.com/wasmerio/wasmer-engine/pull/124) tests: move 2 tests to a sub-module
  - [#116](https://github.com/wasmerio/wasmer-engine/pull/116) feat!: drop AssemblyComment in Singlepass
  - [#34](https://github.com/wasmerio/wasmer-engine/pull/34) perf: start a `call_async` on a kept coroutine, and keep its values in place
  - [#27](https://github.com/wasmerio/wasmer-engine/pull/27) chore: clean up deny.toml from RUSTSEC-2024-0449
  - [#11](https://github.com/wasmerio/wasmer-engine/pull/11) feat: make Exports as Arc<Exports> (#7121)
  - [#4](https://github.com/wasmerio/wasmer-engine/pull/4) feat!: drop legacy Artifact format
  - [#8](https://github.com/wasmerio/wasmer-engine/pull/8) deps: update tests/wast/spec
  - [#6](https://github.com/wasmerio/wasmer-engine/pull/6) deps: use official LLVM releases
  - [#7](https://github.com/wasmerio/wasmer-engine/pull/7) deps(Wasmtime): update RUSTSEC-2026-0572

## Fixed

  - [#129](https://github.com/wasmerio/wasmer-engine/pull/129) fix(API): tighten the Pages API
  - [#158](https://github.com/wasmerio/wasmer-engine/pull/158) fix(js): stop counting a suspended guest as running
  - [#152](https://github.com/wasmerio/wasmer-engine/pull/152) fix(Singlepass+AArch64): restore FPCR register correctly
  - [#132](https://github.com/wasmerio/wasmer-engine/pull/132) fix(engine): unmap the native code of dropped modules
  - [#147](https://github.com/wasmerio/wasmer-engine/pull/147) fix(engine): keep a custom LinearMemory through as_shared and copy
  - [#141](https://github.com/wasmerio/wasmer-engine/pull/141) fix(vm): let a shared memory a module defines outlive its store
  - [#145](https://github.com/wasmerio/wasmer-engine/pull/145) fix(WasmSlice::read_to_bytes): correctly set the output buffer length
  - [#127](https://github.com/wasmerio/wasmer-engine/pull/127) fix(LLVM+perf): speed up v128.bitselect
  - [#17](https://github.com/wasmerio/wasmer-engine/pull/17) fix(ci): exclude wasmer-c-api from workspace docs
  - [#71](https://github.com/wasmerio/wasmer-engine/pull/71) fix(js): throw a sync host function's error as a trap
  - [#63](https://github.com/wasmerio/wasmer-engine/pull/63) fix(compiler): cover middlewares in the engine's deterministic id
  - [#61](https://github.com/wasmerio/wasmer-engine/pull/61) fix(c-api): keep `wasmer_module_set_name` as a stub
  - [#21](https://github.com/wasmerio/wasmer-engine/pull/21) fix(api): harden async calls across backends
  - [#80](https://github.com/wasmerio/wasmer-engine/pull/80) fix(api): refuse a reference of another store that a host function returns
  - [#73](https://github.com/wasmerio/wasmer-engine/pull/73) fix(c-api): track borrows of the store, and refuse cross-store values
  - [#79](https://github.com/wasmerio/wasmer-engine/pull/79) fix(api)!: make Global::new and new_mut return a Result
  - [#100](https://github.com/wasmerio/wasmer-engine/pull/100) fix(v8): update V8 to 15.9.111.2 and read the target OS in build.rs
  - [#103](https://github.com/wasmerio/wasmer-engine/pull/103) API review fixes: soundness, panics behind Result, hygiene, features and docs
  - [#102](https://github.com/wasmerio/wasmer-engine/pull/102) fix(api): refuse a shared-store task polled while the JS backend holds the store
  - [#111](https://github.com/wasmerio/wasmer-engine/pull/111) fix(Singlepass): include requires_features for validation purpose
  - [#35](https://github.com/wasmerio/wasmer-engine/pull/35) fix: simplify and fix libgcc's __register_frame API usage
  - [#29](https://github.com/wasmerio/wasmer-engine/pull/29) fix(Cranelift): emit EH info for dynamic trampolines
  - [#107](https://github.com/wasmerio/wasmer-engine/pull/107) fix: use blake3 (8B) as type signature hash
  - [#113](https://github.com/wasmerio/wasmer-engine/pull/113) backport: security fixes applied in Wasmer repository
  - [#119](https://github.com/wasmerio/wasmer-engine/pull/119) fix(LLVM): relaxed SIMD and include forgotten SPEC test
  - [#115](https://github.com/wasmerio/wasmer-engine/pull/115) fix: missing rename of type

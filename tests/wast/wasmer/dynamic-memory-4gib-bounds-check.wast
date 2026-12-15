;; A 4 GiB (65536 pages) memory must not have its `current_length`
;; truncated to 32 bits by the dynamic-memory bounds check, which made
;; every access trap (LLVM loaded the `usize` length as i32).
(module
  (memory 65536 65536)
  (func (export "store") (param i32 i32)
    (i32.store (local.get 0) (local.get 1)))
  (func (export "load") (param i32) (result i32)
    (i32.load (local.get 0))))

(assert_return (invoke "store" (i32.const 0) (i32.const 42)))
(assert_return (invoke "load" (i32.const 0)) (i32.const 42))
(assert_return (invoke "store" (i32.const 0x12345678) (i32.const 43)))
(assert_return (invoke "load" (i32.const 0x12345678)) (i32.const 43))
(assert_return (invoke "store" (i32.const -4) (i32.const 44)))
(assert_return (invoke "load" (i32.const -4)) (i32.const 44))
(assert_trap (invoke "load" (i32.const -3)) "out of bounds memory access")

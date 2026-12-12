;; memory.atomic.wait32/64 on a non-shared memory must trap

(module
  (memory 1)
  (func (export "wait32") (param i32 i32) (result i32)
    (memory.atomic.wait32 (local.get 0) (local.get 1) (i64.const 0)))
  (func (export "wait64") (param i32 i64) (result i32)
    (memory.atomic.wait64 (local.get 0) (local.get 1) (i64.const 0)))
  (func (export "notify") (result i32)
    (memory.atomic.notify (i32.const 0) (i32.const 1))))

(assert_trap (invoke "wait32" (i32.const 0) (i32.const 1)) "expected shared memory")
(assert_trap (invoke "wait32" (i32.const 0) (i32.const 0)) "expected shared memory")
(assert_trap (invoke "wait64" (i32.const 0) (i64.const 1)) "expected shared memory")
(assert_trap (invoke "wait64" (i32.const 0) (i64.const 0)) "expected shared memory")
(assert_trap (invoke "wait32" (i32.const 1) (i32.const 0)) "unaligned atomic")
(assert_trap (invoke "wait64" (i32.const 65536) (i64.const 0)) "out of bounds memory access")
;; notify on non-shared memory is fine and wakes nobody.
(assert_return (invoke "notify") (i32.const 0))

;; Same for an imported non-shared memory.
(module $M (memory (export "mem") 1))
(register "M" $M)
(module
  (import "M" "mem" (memory 1))
  (func (export "wait32") (param i32) (result i32)
    (memory.atomic.wait32 (i32.const 0) (local.get 0) (i64.const 0)))
  (func (export "wait64") (param i64) (result i32)
    (memory.atomic.wait64 (i32.const 0) (local.get 0) (i64.const 0))))

(assert_trap (invoke "wait32" (i32.const 1)) "expected shared memory")
(assert_trap (invoke "wait32" (i32.const 0)) "expected shared memory")
(assert_trap (invoke "wait64" (i64.const 1)) "expected shared memory")
(assert_trap (invoke "wait64" (i64.const 0)) "expected shared memory")

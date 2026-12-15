;; The same linear memory imported twice (memory 0 and memory 1 alias).
;; The LLVM backend used to tag accesses to each memory index with a distinct
;; TBAA type ("memory 0" vs "memory 1"), so it assumed they never alias and
;; forwarded/reordered loads across stores to the other index. Only visible
;; with dynamic memories (static memory accesses are volatile).

(module $M (memory (export "m") 1))
(register "M" $M)
(module
  (import "M" "m" (memory $a 1))
  (import "M" "m" (memory $b 1))
  (func (export "f") (param i32) (result i32)
    (i32.store $a (local.get 0) (i32.const 1))
    (i32.store $b (local.get 0) (i32.const 2))
    (i32.load $a (local.get 0)))
  (func (export "g") (param i32) (result i32)
    (local i32)
    (i32.store $a (local.get 0) (i32.const 5))
    (local.set 1 (i32.load $a (local.get 0)))
    (i32.store $b (local.get 0) (i32.const 6))
    (i32.add (local.get 1) (i32.load $a (local.get 0)))))
(assert_return (invoke "f" (i32.const 0)) (i32.const 2))
(assert_return (invoke "g" (i32.const 8)) (i32.const 11))

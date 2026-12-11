;; The same mutable global imported twice under two indices. The LLVM backend
;; used to tag each global index with its own TBAA type ("global N"), so a
;; store through $b was assumed not to clobber $a and the old value was
;; forwarded.

(module $M (global (export "g") (mut i32) (i32.const 0)))
(register "M" $M)
(module
  (import "M" "g" (global $a (mut i32)))
  (import "M" "g" (global $b (mut i32)))
  (func (export "f") (result i32)
    (global.set $a (i32.const 1))
    (global.set $b (i32.const 2))
    (global.get $a)))
(assert_return (invoke "f") (i32.const 2))

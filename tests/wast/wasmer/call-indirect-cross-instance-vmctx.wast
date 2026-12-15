;; `call_indirect` must use the callee VMContext stored in the funcref, never the caller's.
(module $A
  (type $t (func (result i32)))
  (memory 1)
  (data (i32.const 0) "\aa\aa\aa\aa")
  (table (export "tab") 2 2 funcref)
  (elem (i32.const 1) $a)
  (func $a (result i32) (i32.const 1))
  (func (export "call") (result i32) (call_indirect (type $t) (i32.const 1))))
(register "A" $A)

(module $B
  (type $t (func (result i32)))
  (import "A" "tab" (table 2 2 funcref))
  (memory 1)
  (data (i32.const 0) "\bb\bb\bb\bb")
  (elem (i32.const 1) $b)
  (func $b (result i32) (i32.load (i32.const 0))))


(assert_return (invoke $A "call") (i32.const 0xbbbbbbbb))

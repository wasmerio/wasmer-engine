;; Tables of `exnref` elements are not supported yet.

(assert_invalid
  (module (table 1 exnref))
  "tables of exnref elements are not supported yet")

(assert_invalid
  (module
    (table 1 exnref)
    (func (export "f")
      (local exnref)
      (local.set 0 (table.get 0 (i32.const 0)))))
  "tables of exnref elements are not supported yet")

;; All the tables of a store share one limit of 1000000 elements, of which the
;; table of the spectest module holds 10.

(module $owner
  (table $table (export "table") 100000 10000000 funcref)

  (func (export "grow") (param $delta i32) (result i32)
    (table.grow $table (ref.null func) (local.get $delta)))

  (func (export "size") (result i32)
    (table.size $table))
)
(register "owner" $owner)

(module $importer
  (import "owner" "table" (table $table 100000 funcref))

  (func (export "grow") (param $delta i32) (result i32)
    (table.grow $table (ref.null func) (local.get $delta)))
)

;; Growing the imported table is charged to the store.
(assert_return (invoke $importer "grow" (i32.const 800000)) (i32.const 100000))
(assert_return (invoke $importer "grow" (i32.const 100000)) (i32.const -1))
(assert_return (invoke $owner "size") (i32.const 900000))

;; The owner has only the room the importer left.
(assert_return (invoke $owner "grow" (i32.const 99991)) (i32.const -1))
(assert_return (invoke $owner "grow" (i32.const 99990)) (i32.const 900000))
(assert_return (invoke $importer "grow" (i32.const 1)) (i32.const -1))
(assert_return (invoke $owner "size") (i32.const 999990))

;; As has a module instantiated later.
(assert_unlinkable
  (module (table 1 funcref))
  "Insufficient resources: Total table (1) is larger than the room left in the store (0)!"
)
(module (table 0 funcref))

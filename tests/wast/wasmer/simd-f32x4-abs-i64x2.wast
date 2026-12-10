;; LLVM miscompiles f32x4.abs -> i64x2.abs -> f64x2.extract_lane, will be fixed in LLVM 24.1:
;; https://github.com/llvm/llvm-project/pull/227457

(module
  (func (export "k") (result i64)
    (i64.reinterpret_f64 (f64x2.extract_lane 1
      (i64x2.abs (f32x4.abs (v128.const i64x2 0 -5)))))))

(assert_return (invoke "k") (i64.const 0x7fffffff7ffffffb))

;; Second shape found by fuzzing: f32x4.abs -> i64x2.neg -> v128.xor with a runtime value.
(module
  (func (export "h2") (param v128) (result v128)
    (v128.xor
      (i64x2.neg (f32x4.abs (v128.const i32x4 0x8b289639 0x499fac45 0x8b61b5ef 0x1c6b95f1)))
      (local.get 0))))
;; expected = neg64(abs32(c)) ^ 0x0102...10
(assert_return (invoke "h2" (v128.const i64x2 0x090a0b0c0d0e0f10 0x0102030405060708))
               (v128.const i64x2 0xbf6a58b6f9d966d7 0xe296690af1984d19))

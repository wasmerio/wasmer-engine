;; Valid module; LLVM compilation never finishes, will be fixed in LLVM 24.1:
;; https://github.com/llvm/llvm-project/pull/246346

(module
  (type (;0;) (func (result v128)))
  (memory (;0;) 8 12)
  (global (;0;) (mut i64) i64.const 0)
  (global (;1;) (mut i32) i32.const 0)
  (global (;2;) (mut v128) v128.const i32x4 0x00000000 0x00000000 0x00000000 0x00000000)
  (global (;3;) (mut i64) i64.const 0)
  (global (;4;) (mut i32) i32.const 100)
  (func (;0;) (type 0) (result v128)
    (local i32 f32 f32 v128 v128 v128 f64)
    global.get 4
    if ;; label = @1
    end
    global.get 4
    global.set 4
    f32.const 0x1.fffffep-64 (;=0.00000000000000000010842021;)
    f32.const nan (;=NaN;)
    local.get 2
    local.get 2
    f32.eq
    select
    i64.trunc_sat_f32_u
    loop ;; label = @1
      global.get 4
      if ;; label = @2
      end
      global.get 4
      i32.const 1
      i32.sub
      global.set 4
      f32.const 0x1p-63 (;=0.00000000000000000010842022;)
      f64.promote_f32
      f32.demote_f64
      f32x4.splat
      i32.const -16384
      v128.load16_splat offset=92237
      f64.const -0x1.3e8669d56d434p+251 (;=-4502280431046899000000000000000000000000000000000000000000000000000000000000;)
      block ;; label = @2
        block (result i32) ;; label = @3
          ref.null func
          call 0
          v128.const i32x4 0x7fc00000 0x7fc00000 0x7fc00000 0x7fc00000
          local.get 3
          v128.bitselect
          i64x2.extract_lane 1
          f64.convert_i64_s
          i64.const -16777216
          i32.const -559644032
          v128.load64_splat offset=100621 align=2
          v128.const i32x4 0x7fc00000 0x7fc00000 0x7fc00000 0x7fc00000
          local.get 4
          local.get 4
          f32x4.eq
          v128.bitselect
          call 0
          v128.xor
          i64x2.neg
          v128.const i32x4 0x49fdfbe9 0x322bc4c1 0xdf34a9fd 0x4beb98a9
          f32x4.max
          v128.const i32x4 0x7fc00000 0x7fc00000 0x7fc00000 0x7fc00000
          local.get 5
          v128.bitselect
          i16x8.all_true
          i64.load32_u offset=715658 align=2
          i64.ne
          i64.load16_s offset=446493 align=1
          f64.reinterpret_i64
          i64.reinterpret_f64
          global.get 0
          i64.xor
          global.set 0
          i64.reinterpret_f64
          global.get 0
          i64.xor
          global.set 0
          drop
          i32.const -1911592202
        end
        global.get 1
        i32.xor
        global.set 1
      end
      i64.reinterpret_f64
      global.set 0
      global.get 2
      v128.xor
      global.set 2
      global.set 2
    end
    global.set 3
    v128.const i32x4 0xa2a3250b 0x72584576 0x0184033b 0x64e599f1
  )
)

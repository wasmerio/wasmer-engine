#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Rust does not support weak imports on stable. A weak reference lets the final
// link select the unwinder, including in static executables without dlsym.
// Do not define a fallback symbol or force an unwinder library into the link.
extern void __unw_add_dynamic_fde(void*) __attribute__((weak));

// Older versions of libunwind do not have these two.
extern void __unw_add_dynamic_eh_frame_section(uintptr_t)
    __attribute__((weak));
extern void __unw_remove_dynamic_eh_frame_section(uintptr_t)
    __attribute__((weak));

__attribute__((visibility("hidden"))) bool wasmer_using_libunwind(void) {
  return __unw_add_dynamic_fde != NULL;
}

// Whether the linked libunwind can register a whole `.eh_frame` section.
__attribute__((visibility("hidden"))) bool
wasmer_libunwind_has_eh_frame_op(void) {
  return __unw_add_dynamic_eh_frame_section != NULL &&
         __unw_remove_dynamic_eh_frame_section != NULL;
}

// Registers a whole zero-terminated `.eh_frame` section with libunwind.
// Only when `wasmer_libunwind_has_eh_frame_op` returns true.
__attribute__((visibility("hidden"))) void
wasmer_libunwind_add_eh_frame_section(const void* eh_frame) {
  __unw_add_dynamic_eh_frame_section((uintptr_t)eh_frame);
}

// Only for a section that `wasmer_libunwind_add_eh_frame_section` registered.
__attribute__((visibility("hidden"))) void
wasmer_libunwind_remove_eh_frame_section(const void* eh_frame) {
  __unw_remove_dynamic_eh_frame_section((uintptr_t)eh_frame);
}

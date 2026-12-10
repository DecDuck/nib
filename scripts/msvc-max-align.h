/* Forced include for bindgen on Windows (see win-cargo.cmd): MSVC's C headers
   have no max_align_t, which the mupdf crate asserts against. MSVC's own C++
   <cstddef> defines it as double. */
typedef double max_align_t;

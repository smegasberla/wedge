// Scalar floating point and FP/SIMD loads and stores.
// GNU `as` for aarch64 is the reference for every line here.
.text
  fadd s0,s1,s2
  fadd d0,d1,d2
  fsub s0,s1,s2
  fmul d0,d1,d2
  fdiv s0,s1,s2
  fmax d0,d1,d2
  fmin s0,s1,s2
  fabs s0,s1
  fneg d0,d1
  fsqrt s0,s1
  fsqrt d0,d1
  fmov s0,s1
  fmov d0,d1
  fmov w0,s1
  fmov s0,w1
  fmov x0,d1
  fmov d0,x1
  fcmp s0,s1
  fcmp d0,d1
  fcvt d0,s1
  fcvt s0,d1
  scvtf s0,w1
  scvtf d0,x1
  ucvtf s0,w1
  ucvtf d0,x1
  fcvtzs w0,s1
  fcvtzs x0,d1
  fcvtzu w0,s1
  fcvtzu x0,d1
  ldr s0, [x1]
  str s0, [x2, #4]
  ldr d0, [x3, #8]
  str d0, [x4, #16]
  ldr q0, [x5, #32]
  str q0, [sp, #48]

// Offsets the scaled form cannot hold fall back to LDUR/STUR, exactly as GNU
// `as` does: negative, unaligned, and beyond the 12-bit scaled range.
  ldr s8, [x22, #-44]
  str d0, [x1, #-208]
  ldr s0, [x1, #6]

// Floating-point immediates: `#0.0` is the only constant `fcmp` accepts.
  fcmp s0, #0.0
  fcmpe d3, #0.0

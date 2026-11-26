// Advanced SIMD vector arithmetic: every arrangement, including the ones GNU
// `as` rejects (they are omitted here).
.text
  add v0.8b, v1.8b, v2.8b
  add v0.16b, v1.16b, v2.16b
  add v0.4h, v1.4h, v2.4h
  add v0.8h, v1.8h, v2.8h
  add v0.2s, v1.2s, v2.2s
  add v0.4s, v1.4s, v2.4s
  add v0.2d, v1.2d, v2.2d
  sub v0.8b, v1.8b, v2.8b
  sub v0.16b, v1.16b, v2.16b
  sub v0.4h, v1.4h, v2.4h
  sub v0.8h, v1.8h, v2.8h
  sub v0.2s, v1.2s, v2.2s
  sub v0.4s, v1.4s, v2.4s
  sub v0.2d, v1.2d, v2.2d
  mul v0.8b, v1.8b, v2.8b
  mul v0.16b, v1.16b, v2.16b
  mul v0.4h, v1.4h, v2.4h
  mul v0.8h, v1.8h, v2.8h
  mul v0.2s, v1.2s, v2.2s
  mul v0.4s, v1.4s, v2.4s
  and v0.8b, v1.8b, v2.8b
  and v0.16b, v1.16b, v2.16b
  orr v0.8b, v1.8b, v2.8b
  orr v0.16b, v1.16b, v2.16b
  eor v0.8b, v1.8b, v2.8b
  eor v0.16b, v1.16b, v2.16b
  fadd v0.2s, v1.2s, v2.2s
  fadd v0.4s, v1.4s, v2.4s
  fadd v0.2d, v1.2d, v2.2d
  fsub v0.2s, v1.2s, v2.2s
  fsub v0.4s, v1.4s, v2.4s
  fsub v0.2d, v1.2d, v2.2d
  fmul v0.2s, v1.2s, v2.2s
  fmul v0.4s, v1.4s, v2.4s
  fmul v0.2d, v1.2d, v2.2d
  fdiv v0.2s, v1.2s, v2.2s
  fdiv v0.4s, v1.4s, v2.4s
  fdiv v0.2d, v1.2d, v2.2d
  fmax v0.2s, v1.2s, v2.2s
  fmax v0.4s, v1.4s, v2.4s
  fmax v0.2d, v1.2d, v2.2d
  fmin v0.2s, v1.2s, v2.2s
  fmin v0.4s, v1.4s, v2.4s
  fmin v0.2d, v1.2d, v2.2d
  fabs v0.2s, v1.2s
  fabs v0.4s, v1.4s
  fabs v0.2d, v1.2d
  fneg v0.2s, v1.2s
  fneg v0.4s, v1.4s
  fneg v0.2d, v1.2d
  fadd v31.4s, v30.4s, v29.4s
  add v8.16b, v9.16b, v10.16b
  fcmp s0, #0.0
  fcmp d3, #0.0
  fcmpe s1, #0.0
  fcmp s0, #0

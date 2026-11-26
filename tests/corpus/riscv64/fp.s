# F and D extension: every one of these must assemble to exactly the bytes
# GNU `as -march=rv64gc` emits.
.text
  fadd.s fa0,fa1,fa2
  fadd.d fa0,fa1,fa2
  fsub.s fa0,fa1,fa2
  fmul.d fa0,fa1,fa2
  fdiv.s fa0,fa1,fa2
  fsqrt.d fa0,fa1
  fadd.s fa0,fa1,fa2,rne
  fadd.d fa0,fa1,fa2,rtz
  fsgnj.s fa0,fa1,fa2
  fsgnjn.d fa0,fa1,fa2
  fsgnjx.s fa0,fa1,fa2
  fmin.d fa0,fa1,fa2
  fmax.s fa0,fa1,fa2
  feq.s a0,fa1,fa2
  flt.d a0,fa1,fa2
  fle.s a0,fa1,fa2
  fcvt.w.s a0,fa1
  fcvt.wu.d a0,fa1
  fcvt.l.s a0,fa1
  fcvt.lu.d a0,fa1
  fcvt.s.d fa0,fa1
  fcvt.d.s fa0,fa1
  fmv.x.w a0,fa1
  fmv.x.d a0,fa1
  fmv.w.x fa0,a1
  fmv.d.x fa0,a1
  fclass.s a0,fa1
  fclass.d a0,fa1
  fmadd.s fa0,fa1,fa2,fa3
  fmsub.d fa0,fa1,fa2,fa3
  fnmadd.s fa0,fa1,fa2,fa3
  fnmsub.d fa0,fa1,fa2,fa3
  fmv.s fa0,fa1
  fabs.d fa0,fa1
  fneg.s fa0,fa1
  flw fa0,4(a1)
  fld fa0,8(a1)
  fsw fa0,4(sp)
  fsd fa0,8(a1)
  fld fa0,0(a1)
  fsd fa0,0(sp)

# ABI register names and the compressed FP loads/stores (`c.fld`/`c.fsd`).
  fadd.d ft0, fa1, fa2
  fadd.d ft1, fa1, fa2
  fadd.d ft7, fa1, fa2
  fadd.d ft8, fa1, fa2
  fadd.d ft11, fa1, fa2
  fadd.d fs0, fa1, fa2
  fadd.d fs1, fa1, fa2
  fadd.d fs2, fa1, fa2
  fadd.d fs11, fa1, fa2
  fadd.d fa0, fa1, fa2
  fadd.d fa7, fa1, fa2
  fsd ft0, 8(a0)
  fld ft0, 0(a0)
  fsd fs0, 8(a0)
  fld fs2, 0(a1)
  fsd fa0, 8(a0)
  fld fa0, 0(a0)
  fsd fa5, 16(a2)
  fld fa7, 248(a3)
  fsd fa0, 0(sp)
  fld fa0, 8(sp)
  flw fa0, 4(a0)
  fsw fa0, 4(a0)

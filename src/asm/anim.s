# animation math. four floats at a time with AVX; no AVX2 or FMA.

.section .rodata
.balign 32
.macro CONST4 name, value
\name:
    .double \value, \value, \value, \value
.endm
CONST4 .Lexp_min, -700.0
CONST4 .Llog2e, 1.4426950408889634
CONST4 .Lln2_hi, 6.93147180369123816490e-01
CONST4 .Lln2_lo, 1.90821492927058770002e-10
CONST4 .Lone4, 1.0
CONST4 .Lexp_c2, 0.5
CONST4 .Lexp_c3, 1.6666666666666666e-01
CONST4 .Lexp_c4, 4.1666666666666664e-02
CONST4 .Lexp_c5, 8.3333333333333332e-03
CONST4 .Lexp_c6, 1.3888888888888889e-03
CONST4 .Lexp_c7, 1.9841269841269841e-04
CONST4 .Lexp_c8, 2.4801587301587302e-05
CONST4 .Lexp_c9, 2.7557319223985893e-06
CONST4 .Lexp_c10, 2.7557319223985888e-07
CONST4 .Lexp_c11, 2.5052108385441720e-08
.Lexp_bias:
    .long 1023, 1023, 1023, 1023
.Lminus_10_ln2:
    .double -6.931471805599453
.text

# ymm0 = e^ymm0, input <= 0. clobbers ymm1-ymm4
#   e^x = 2^n * e^r, |r| <= ln2/2; e^r is a degree-11 series.
.p2align 4
.Lexp4:
    vmaxpd ymm0, ymm0, ymmword ptr [rip + .Lexp_min]
    vmulpd ymm1, ymm0, ymmword ptr [rip + .Llog2e]
    vroundpd ymm1, ymm1, 8                              # n: en yakin
    vmulpd ymm2, ymm1, ymmword ptr [rip + .Lln2_hi]
    vsubpd ymm0, ymm0, ymm2
    vmulpd ymm2, ymm1, ymmword ptr [rip + .Lln2_lo]
    vsubpd ymm0, ymm0, ymm2                             # r
    vmulpd ymm2, ymm0, ymmword ptr [rip + .Lexp_c11]
    .irp c, 10, 9, 8, 7, 6, 5, 4, 3, 2
    vaddpd ymm2, ymm2, ymmword ptr [rip + .Lexp_c\c]
    vmulpd ymm2, ymm2, ymm0
    .endr
    vaddpd ymm2, ymm2, ymmword ptr [rip + .Lone4]
    vmulpd ymm2, ymm2, ymm0
    vaddpd ymm2, ymm2, ymmword ptr [rip + .Lone4]
    #   2^n: n + 1023 in the exponent field
    vcvtpd2dq xmm1, ymm1
    vpaddd xmm1, xmm1, xmmword ptr [rip + .Lexp_bias]
    vpxor xmm3, xmm3, xmm3
    vpunpckhdq xmm4, xmm1, xmm3
    vpunpckldq xmm1, xmm1, xmm3
    vpsllq xmm1, xmm1, 52
    vpsllq xmm4, xmm4, 52
    vinsertf128 ymm1, ymm1, xmm4, 1
    vmulpd ymm0, ymm2, ymm1
    ret

# adds the same field of all four springs into one register (the r8-r11 springs show it).
.macro SPRING4 out, outx, field
    vmovsd \outx, qword ptr [r8 + \field]
    vmovhpd \outx, \outx, qword ptr [r9 + \field]
    vmovsd xmm15, qword ptr [r10 + \field]
    vmovhpd xmm15, xmm15, qword ptr [r11 + \field]
    vinsertf128 \out, \out, xmm15, 1
.endm

# void zp_springs_eval(const Spring *s, size_t n, f64 now, f64 *pos, f64 *vel)
#   x(t) = to + (D + Ct) e^-wt,  C = v0 + wD,  D = from - to
#   v(t) = (v0 - wCt) e^-wt
FUNC zp_springs_eval
    test rsi, rsi
    jz .Lsp_ret
    vmovddup xmm14, xmm0
    vinsertf128 ymm14, ymm14, xmm14, 1
.Lsp_next:
    mov r8, rdi
    mov r9, rdi
    mov r10, rdi
    mov r11, rdi
    cmp rsi, 4
    jb .Lsp_eval                    # artanlar tek tek: dort kopyasi hesaplanir
    lea r9, [rdi + {SPRING_SIZE}]
    lea r10, [rdi + 2*{SPRING_SIZE}]
    lea r11, [rdi + 3*{SPRING_SIZE}]
.Lsp_eval:
    SPRING4 ymm5, xmm5, {SPRING_FROM}
    SPRING4 ymm6, xmm6, {SPRING_TO}
    SPRING4 ymm7, xmm7, {SPRING_VELOCITY}
    SPRING4 ymm8, xmm8, {SPRING_OMEGA}
    SPRING4 ymm9, xmm9, {SPRING_START}
    vsubpd ymm9, ymm14, ymm9
    vxorpd ymm10, ymm10, ymm10
    vmaxpd ymm9, ymm9, ymm10        # t; gelecekte baslayan yay bekler
    vsubpd ymm5, ymm5, ymm6         # D
    vmulpd ymm11, ymm8, ymm5
    vaddpd ymm11, ymm11, ymm7       # C
    vmulpd ymm11, ymm11, ymm9       # Ct
    vmulpd ymm0, ymm8, ymm9
    vsubpd ymm0, ymm10, ymm0        # -wt
    call .Lexp4
    vaddpd ymm5, ymm5, ymm11
    vmulpd ymm5, ymm5, ymm0
    vaddpd ymm5, ymm5, ymm6         # x
    vmulpd ymm11, ymm11, ymm8
    vsubpd ymm7, ymm7, ymm11
    vmulpd ymm7, ymm7, ymm0         # v
    cmp rsi, 4
    jb .Lsp_single
    vmovupd ymmword ptr [rdx], ymm5
    vmovupd ymmword ptr [rcx], ymm7
    add rdi, 4*{SPRING_SIZE}
    add rdx, 32
    add rcx, 32
    sub rsi, 4
    jnz .Lsp_next
    jmp .Lsp_done
.Lsp_single:
    vmovsd qword ptr [rdx], xmm5
    vmovsd qword ptr [rcx], xmm7
    add rdi, {SPRING_SIZE}
    add rdx, 8
    add rcx, 8
    dec rsi
    jnz .Lsp_next
.Lsp_done:
    vzeroupper
.Lsp_ret:
    ret
END zp_springs_eval

# clamps p to 0..1.
.macro CLAMP01
    vxorpd xmm1, xmm1, xmm1
    vmaxsd xmm0, xmm0, xmm1
    vminsd xmm0, xmm0, qword ptr [rip + .Lone]
.endm

# f64 zp_ease_out_expo(f64 p): 1 - 2^-10p, the ends are exactly 0 and 1
FUNC zp_ease_out_expo
    CLAMP01
    vucomisd xmm0, qword ptr [rip + .Lone]
    je .Lexpo_ret
    vmulsd xmm0, xmm0, qword ptr [rip + .Lminus_10_ln2]
    vmovddup xmm0, xmm0
    vinsertf128 ymm0, ymm0, xmm0, 1
    call .Lexp4
    vzeroupper
    vmovsd xmm1, qword ptr [rip + .Lone]
    vsubsd xmm0, xmm1, xmm0
.Lexpo_ret:
    ret
END zp_ease_out_expo

# f64 zp_ease_out_quad(f64 p): 1 - (1-p)^2
FUNC zp_ease_out_quad
    CLAMP01
    vmovsd xmm1, qword ptr [rip + .Lone]
    vsubsd xmm0, xmm1, xmm0
    vmulsd xmm0, xmm0, xmm0
    vsubsd xmm0, xmm1, xmm0
    ret
END zp_ease_out_quad

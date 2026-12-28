# rectangle operations and row copying.
# rect in memory is x1 y1 x2 y2 (i32); fits in one XMM.

.text

# \rect non-empty means \r64 = -1 (x2 > x1 and y2 > y1).
.macro RECT_NONEMPTY r64, tmp, rect
    vpshufd \tmp, \rect, 0xEE
    vpcmpgtd \tmp, \tmp, \rect
    vmovq \r64, \tmp
.endm

# void zp_rect_union(Rect *out, const Rect *a, const Rect *b)
FUNC zp_rect_union
    vmovdqu xmm0, xmmword ptr [rsi]
    vmovdqu xmm1, xmmword ptr [rdx]
    RECT_NONEMPTY rax, xmm2, xmm0
    RECT_NONEMPTY rcx, xmm3, xmm1
    cmp rax, -1
    jne 2f
    cmp rcx, -1
    jne 3f                      # only a is filled
    vpminsd xmm2, xmm0, xmm1
    vpmaxsd xmm3, xmm0, xmm1
    vpblendw xmm0, xmm2, xmm3, 0xF0
    jmp 3f
2:  vpxor xmm0, xmm0, xmm0
    cmp rcx, -1
    jne 3f                      # both are empty
    vmovdqa xmm0, xmm1
3:  vmovdqu xmmword ptr [rdi], xmm0
    ret
END zp_rect_union

# u32 zp_rect_intersect(Rect *out, const Rect *a, const Rect *b)
FUNC zp_rect_intersect
    vmovdqu xmm0, xmmword ptr [rsi]
    vmovdqu xmm1, xmmword ptr [rdx]
    vpmaxsd xmm2, xmm0, xmm1
    vpminsd xmm3, xmm0, xmm1
    vpblendw xmm0, xmm2, xmm3, 0xF0
    RECT_NONEMPTY rcx, xmm2, xmm0
    mov eax, 1
    cmp rcx, -1
    je 2f
    xor eax, eax
    vpxor xmm0, xmm0, xmm0
2:  vmovdqu xmmword ptr [rdi], xmm0
    ret
END zp_rect_intersect

# void zp_copy_rows(u8 *dst, const u8 *src, size_t dst_stride,
#                   size_t src_stride, size_t row_bytes, size_t rows)
# tails are copied with overlapping loads; nothing is written past the row.
FUNC zp_copy_rows
    test r9, r9
    jz 90f
    test r8, r8
    jz 90f
    cmp r8, 256
    jae 50f
    cmp r8, 32
    jae 40f
    cmp r8, 16
    jae 30f
    cmp r8, 8
    jae 20f
    cmp r8, 4
    jae 15f

    # 1..3 bytes: first, middle, last
    mov r11, r8
    shr r11, 1
12: movzx eax, byte ptr [rsi]
    mov byte ptr [rdi], al
    movzx eax, byte ptr [rsi + r11]
    mov byte ptr [rdi + r11], al
    movzx eax, byte ptr [rsi + r8 - 1]
    mov byte ptr [rdi + r8 - 1], al
    add rdi, rdx
    add rsi, rcx
    dec r9
    jnz 12b
    ret

15: mov eax, dword ptr [rsi]
    mov r10d, dword ptr [rsi + r8 - 4]
    mov dword ptr [rdi], eax
    mov dword ptr [rdi + r8 - 4], r10d
    add rdi, rdx
    add rsi, rcx
    dec r9
    jnz 15b
    ret

20: mov rax, qword ptr [rsi]
    mov r10, qword ptr [rsi + r8 - 8]
    mov qword ptr [rdi], rax
    mov qword ptr [rdi + r8 - 8], r10
    add rdi, rdx
    add rsi, rcx
    dec r9
    jnz 20b
    ret

30: vmovdqu xmm0, xmmword ptr [rsi]
    vmovdqu xmm1, xmmword ptr [rsi + r8 - 16]
    vmovdqu xmmword ptr [rdi], xmm0
    vmovdqu xmmword ptr [rdi + r8 - 16], xmm1
    add rdi, rdx
    add rsi, rcx
    dec r9
    jnz 30b
    ret

    # 32..255 bytes
40: lea r10, [r8 - 32]          # place of the last full load
41: xor eax, eax
42: vmovups ymm0, ymmword ptr [rsi + rax]
    vmovups ymmword ptr [rdi + rax], ymm0
    add rax, 32
    cmp rax, r10
    jb 42b
    vmovups ymm0, ymmword ptr [rsi + r10]
    vmovups ymmword ptr [rdi + r10], ymm0
    add rdi, rdx
    add rsi, rcx
    dec r9
    jnz 41b
    vzeroupper
    ret

    # 256 bytes and up: ERMS on Ivy Bridge
50: mov r10, rcx
    sub rdx, r8                 # rep movsb sonrasi atlanacak bosluk
    sub r10, r8
51: mov rcx, r8
    rep movsb
    add rdi, rdx
    add rsi, r10
    dec r9
    jnz 51b
90: ret
END zp_copy_rows

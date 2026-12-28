# fits the popup on screen. the rules are xdg_positioner's; the two axes are independent.

.section .rodata
# anchor and gravity: (x, y) direction. order: none, top, bottom, left, right, top-left, bottom-left, top-right, bottom-right
.Lpp_dirs:
    .byte 0, 0,  0, -1,  0, 1,  -1, 0,  1, 0,  -1, -1,  -1, 1,  1, -1,  1, 1
.text

# computed place: rsi anchor direction, rdi gravity direction -> rax. clobbers rdx.
#   rbx size   rcx size of the anchor rectangle   r8 start of the rectangle + slide
.Lpp_at:
    lea rax, [rsi + 1]
    imul rax, rcx
    sar rax, 1
    add rax, r8
    mov edx, 1
    sub rdx, rdi
    imul rdx, rbx
    sar rdx, 1
    sub rax, rdx
    ret

# if the rbx-sized range starting at \p doesn't fit inside [r9, r10), jumps to \no. clobbers rdx.
.macro PP_FITS p, no
    cmp \p, r9
    jl \no
    lea rdx, [\p + rbx]
    cmp rdx, r10
    jg \no
.endm

# void zp_popup_place(const Positioner *p, const Rect *bounds, i32 out[4])
#   rbp axis (0 x, 1 y)   r12 correction bits   r11 place
FUNC zp_popup_place
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov r14, rdi
    mov r13, rsi
    mov r15, rdx
    mov r12d, dword ptr [rdi + {PP_ADJUST}]
    xor ebp, ebp
.Lpp_axis:
    movsxd rbx, dword ptr [r14 + rbp*4 + {PP_SIZE}]
    movsxd rcx, dword ptr [r14 + rbp*4 + {PP_RECT} + 8]
    movsxd r8, dword ptr [r14 + rbp*4 + {PP_RECT}]
    movsxd rax, dword ptr [r14 + rbp*4 + {PP_OFFSET}]
    add r8, rax
    movsxd r9, dword ptr [r13 + rbp*4]
    movsxd r10, dword ptr [r13 + rbp*4 + 8]
    lea rdx, [rip + .Lpp_dirs]
    add rdx, rbp
    mov eax, dword ptr [r14 + {PP_ANCHOR}]
    movsx rsi, byte ptr [rdx + rax*2]
    mov eax, dword ptr [r14 + {PP_GRAVITY}]
    movsx rdi, byte ptr [rdx + rax*2]
    call .Lpp_at
    mov r11, rax
    PP_FITS r11, .Lpp_flip
    jmp .Lpp_store
.Lpp_flip:
    test r12d, 4
    jz .Lpp_slide
    neg rsi
    neg rdi
    call .Lpp_at
    PP_FITS rax, .Lpp_slide         # flipped, it does not fit either: the old place stays
    mov r11, rax
    jmp .Lpp_store
.Lpp_slide:
    test r12d, 1
    jz .Lpp_resize
    mov rax, r10
    sub rax, rbx
    cmp r11, rax
    cmovg r11, rax
    cmp r11, r9                     # buyuk popup'in basi gorunur
    cmovl r11, r9
    PP_FITS r11, .Lpp_resize
    jmp .Lpp_store
.Lpp_resize:
    test r12d, 16
    jz .Lpp_store
    lea rdx, [r11 + rbx]            # son
    cmp rdx, r10
    cmovg rdx, r10
    cmp r11, r9
    cmovl r11, r9
    lea rax, [r10 - 1]              # even if fully outside, one pixel stays
    cmp r11, rax
    cmovg r11, rax
    lea rax, [r11 + 1]
    cmp rdx, rax
    cmovl rdx, rax
    mov rbx, rdx
    sub rbx, r11
.Lpp_store:
    # client numbers can overflow 32 bits.
    mov eax, 0x40000000
    cmp r11, rax
    cmovg r11, rax
    neg rax
    cmp r11, rax
    cmovl r11, rax
    mov dword ptr [r15 + rbp*4], r11d
    mov dword ptr [r15 + rbp*4 + 8], ebx
    shr r12d, 1                     # y bitleri x'inkilerin yanindadir
    inc ebp
    cmp ebp, 2
    jb .Lpp_axis
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
END zp_popup_place

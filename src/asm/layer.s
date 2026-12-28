# positions of surfaces anchored to screen edges (wlr-layer-shell). the axes are independent.
#   anchor bits: 1 top, 2 bottom, 4 left, 8 right. margin: top, right, bottom, left.

.section .rodata
# per axis (x, y): anchor bit of the near and far edge; byte offsets in the margin array.
.Llp_near:      .long 4, 1
.Llp_far:       .long 8, 2
.Llp_m_near:    .long 12, 0
.Llp_m_far:     .long 4, 8
# anchor -> anchor bit of the edge it reserves space from; 0 reserves nothing.
.Llp_edge:
    .byte 0, 1, 2, 0, 4, 0, 0, 4, 8, 0, 0, 8, 0, 1, 2, 0
.text

# void zp_layer_place(const LayerRules *r, i32 out_w, i32 out_h, Rect *work, i32 rect[4])
#   rdi rules   rcx work   r8 rect   rbx axis
#   r9 start of area   r10 end   r11 near margin   r12 far margin   r13 size
FUNC zp_layer_place
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    sub rsp, 16
    mov dword ptr [rsp], esi            # screen: starts from 0
    mov dword ptr [rsp + 4], edx
    lea r14, [rip + .Llp_near]
    mov ebp, dword ptr [rdi + {LR_ANCHOR}]
    xor ebx, ebx
.Llp_axis:
    cmp dword ptr [rdi + {LR_ZONE}], 0
    jl .Llp_output
    movsxd r9, dword ptr [rcx + rbx*4]
    movsxd r10, dword ptr [rcx + rbx*4 + 8]
    jmp .Llp_area
.Llp_output:
    xor r9d, r9d
    movsxd r10, dword ptr [rsp + rbx*4]
.Llp_area:
    mov eax, dword ptr [r14 + rbx*4 + 16]       # .Llp_m_near
    movsxd r11, dword ptr [rdi + rax + {LR_MARGIN}]
    mov eax, dword ptr [r14 + rbx*4 + 24]       # .Llp_m_far
    movsxd r12, dword ptr [rdi + rax + {LR_MARGIN}]
    mov r13d, dword ptr [rdi + rbx*4 + {LR_SIZE}]
    mov eax, dword ptr [r14 + rbx*4]
    or eax, dword ptr [r14 + rbx*4 + 8]         # .Llp_far
    mov edx, ebp
    and edx, eax                                # edges attached on this axis
    cmp edx, eax
    jne .Llp_one_side
    test r13d, r13d
    jnz .Llp_center
    # attached to both edges with no size: splits the area evenly.
    lea rax, [r9 + r11]
    sub r10, rax
    sub r10, r12
    mov r13d, 1
    cmp r10, r13
    cmovg r13, r10
    jmp .Llp_store
.Llp_one_side:
    test r13d, r13d
    jnz .Llp_sized
    mov r13d, 1                                 # Rust counts this as an error; still defined
.Llp_sized:
    test edx, edx
    jz .Llp_center
    test edx, dword ptr [r14 + rbx*4]
    jz .Llp_at_far
    lea rax, [r9 + r11]
    jmp .Llp_store
.Llp_at_far:
    mov rax, r10
    sub rax, r12
    sub rax, r13
    jmp .Llp_store
.Llp_center:
    mov rax, r10
    sub rax, r9
    sub rax, r13
    sar rax, 1
    add rax, r9
.Llp_store:
    mov edx, 0x40000000                         # istemcinin sayilari tasabilir
    cmp rax, rdx
    cmovg rax, rdx
    cmp r13, rdx
    cmovg r13, rdx
    neg rdx
    cmp rax, rdx
    cmovl rax, rdx
    mov dword ptr [r8 + rbx*4], eax
    mov dword ptr [r8 + rbx*4 + 8], r13d
    inc ebx
    cmp ebx, 2
    jb .Llp_axis

    # the reserved space.
    movsxd rax, dword ptr [rdi + {LR_ZONE}]
    test rax, rax
    jle .Llp_ret
    and ebp, 15
    lea rdx, [rip + .Llp_edge]
    movzx edx, byte ptr [rdx + rbp]
    test edx, edx
    jz .Llp_ret
    xor ebx, ebx
    test edx, 3                                 # ust ya da alt: y ekseni
    setnz bl
    movsxd r9, dword ptr [rcx + rbx*4]
    movsxd r10, dword ptr [rcx + rbx*4 + 8]
    lea r15, [r9 + 1]                           # the area keeps at least one pixel
    lea r13, [r10 - 1]
    test edx, dword ptr [r14 + rbx*4]
    jz .Llp_reserve_far
    mov esi, dword ptr [r14 + rbx*4 + 16]
    movsxd rsi, dword ptr [rdi + rsi + {LR_MARGIN}]
    add rax, rsi
    jle .Llp_ret                                # a negative margin reset the place
    add rax, r9
    cmp rax, r13
    cmovg rax, r13
    cmp rax, r9
    cmovl rax, r9
    mov dword ptr [rcx + rbx*4], eax
    jmp .Llp_ret
.Llp_reserve_far:
    mov esi, dword ptr [r14 + rbx*4 + 24]
    movsxd rsi, dword ptr [rdi + rsi + {LR_MARGIN}]
    add rax, rsi
    jle .Llp_ret
    neg rax
    add rax, r10
    cmp rax, r15
    cmovl rax, r15
    cmp rax, r10
    cmovg rax, r10
    mov dword ptr [rcx + rbx*4 + 8], eax
.Llp_ret:
    add rsp, 16
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
END zp_layer_place

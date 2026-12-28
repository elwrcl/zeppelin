# rules for scrolling columns. positions are f64, in logical pixels.
#
# local routines always keep rdi = Workspace* and rsi = Area*; clobbered registers are listed.

.section .rodata
.balign 32
.Labs_mask:
    .quad 0x7fffffffffffffff, 0x7fffffffffffffff
.Lsign_mask:
    .quad 0x8000000000000000, 0x8000000000000000
.Lone:
    .double 1.0
.Lhalf:
    .double 0.5
.Ltwo:
    .double 2.0
.text

# xmm0 = eax. the width of the column. clobbers: r8, r9, xmm1, xmm2
.p2align 4
.Lws_width:
    mov r8d, eax
    imul r8, r8, {COL_SIZE}
    add r8, rdi
    mov r9d, dword ptr [r8 + {COL_MODE}]
    cmp r9d, {MODE_FULLSCREEN}
    je .Lwidth_full
    vmovsd xmm1, qword ptr [rsi + {A_W}]
    vsubsd xmm1, xmm1, qword ptr [rsi + {A_GAPS}]   # W - g
    vmovsd xmm2, qword ptr [r8 + {COL_VALUE}]
    cmp r9d, {MODE_MAXIMIZED}
    je .Lwidth_max
    vmovapd xmm0, xmm2
    cmp dword ptr [r8 + {COL_KIND}], {WIDTH_FIXED}
    je .Lwidth_clamp
    jmp .Lwidth_share
.Lwidth_max:
    vmovsd xmm2, qword ptr [rip + .Lone]
.Lwidth_share:
    vmulsd xmm0, xmm1, xmm2
    vsubsd xmm0, xmm0, qword ptr [rsi + {A_GAPS}]
.Lwidth_clamp:
    vmovsd xmm2, qword ptr [r8 + {COL_MAX}]
    vxorpd xmm1, xmm1, xmm1
    vucomisd xmm2, xmm1
    jbe .Lwidth_min                 # 0: sinirsiz
    vminsd xmm0, xmm0, xmm2
.Lwidth_min:
    vmaxsd xmm0, xmm0, qword ptr [r8 + {COL_MIN}]
    vroundsd xmm0, xmm0, xmm0, 9    # asagi
    vmaxsd xmm0, xmm0, qword ptr [rip + .Lone]
    ret
.Lwidth_full:
    vmovsd xmm0, qword ptr [rsi + {A_OUT_W}]
    ret

# xmm0 = eax. the column's x: the widths and gaps of the columns to its left.
# clobbers: rax, rcx, r8, r9, xmm1-xmm3
.p2align 4
.Lws_x:
    mov ecx, eax
    xor eax, eax
    vxorpd xmm3, xmm3, xmm3
.Lx_next:
    cmp eax, ecx
    jae .Lx_done
    call .Lws_width
    vaddsd xmm3, xmm3, xmm0
    vaddsd xmm3, xmm3, qword ptr [rsi + {A_GAPS}]
    inc eax
    jmp .Lx_next
.Lx_done:
    vmovapd xmm0, xmm3
    ret

# xmm0 = the view's left edge. clobbers: same as .Lws_x
.p2align 4
.Lws_view:
    mov eax, dword ptr [rdi + {WS_ACTIVE}]
    call .Lws_x
    vaddsd xmm0, xmm0, qword ptr [rdi + {WS_OFFSET}]
    ret

# xmm0 = view when xmm0 holds it: the offset needed to show column r10d;
# xmm7 = the column's x. clobbers: rax, rcx, r8, r9, xmm1-xmm7
.p2align 4
.Lws_fit:
    vaddsd xmm6, xmm0, qword ptr [rsi + {A_X}]      # v
    mov eax, r10d
    call .Lws_x
    vmovapd xmm7, xmm0                              # x
    mov eax, r10d
    call .Lws_width                                 # w; r9d = mode
    vxorpd xmm5, xmm5, xmm5
    cmp r9d, {MODE_FULLSCREEN}
    je .Lfit_ret
    vmovsd xmm1, qword ptr [rsi + {A_W}]            # W
    vucomisd xmm1, xmm0
    jbe .Lfit_area                                  # W <= w: sola yasla
    vsubsd xmm2, xmm1, xmm0
    vmulsd xmm2, xmm2, qword ptr [rip + .Lhalf]
    vminsd xmm2, xmm2, qword ptr [rsi + {A_GAPS}]   # pay
    vsubsd xmm3, xmm7, xmm2                         # sol
    vaddsd xmm4, xmm7, xmm0
    vaddsd xmm4, xmm4, xmm2                         # sag
    vaddsd xmm5, xmm6, xmm1                         # v + W
    vucomisd xmm6, xmm3
    ja .Lfit_move
    vucomisd xmm4, xmm5
    ja .Lfit_move
    vsubsd xmm5, xmm6, xmm7                         # zaten gorunuyor
    jmp .Lfit_area
.Lfit_move:
    vsubsd xmm3, xmm6, xmm3
    vandpd xmm3, xmm3, xmmword ptr [rip + .Labs_mask]
    vsubsd xmm4, xmm5, xmm4
    vandpd xmm4, xmm4, xmmword ptr [rip + .Labs_mask]
    vucomisd xmm3, xmm4
    ja .Lfit_right
    vxorpd xmm5, xmm2, xmmword ptr [rip + .Lsign_mask]
    jmp .Lfit_area
.Lfit_right:
    vsubsd xmm5, xmm1, xmm2
    vsubsd xmm5, xmm5, xmm0
    vxorpd xmm5, xmm5, xmmword ptr [rip + .Lsign_mask]
.Lfit_area:
    vsubsd xmm5, xmm5, qword ptr [rsi + {A_X}]
.Lfit_ret:
    vmovapd xmm0, xmm5
    ret

# makes r10d effective when the view is in xmm0.
.p2align 4
.Lws_activate:
    call .Lws_fit
    vmovsd qword ptr [rdi + {WS_OFFSET}], xmm0
    mov dword ptr [rdi + {WS_ACTIVE}], r10d
    mov dword ptr [rdi + {WS_HAS_PREV}], 0
    mov dword ptr [rdi + {WS_HAS_RESTORE}], 0
    ret

# void zp_ws_focus(Workspace *ws, const Area *a, u32 index)
FUNC zp_ws_focus
    cmp edx, dword ptr [rdi + {WS_N}]
    jae .Lfocus_ret
    cmp edx, dword ptr [rdi + {WS_ACTIVE}]
    je .Lfocus_ret
    mov r10d, edx
    call .Lws_view
    jmp .Lws_activate
.Lfocus_ret:
    ret
END zp_ws_focus

# void zp_ws_refit(Workspace *ws, const Area *a)
FUNC zp_ws_refit
    cmp dword ptr [rdi + {WS_N}], 0
    je .Lrefit_ret
    call .Lws_view
    mov r10d, dword ptr [rdi + {WS_ACTIVE}]
    call .Lws_fit
    vmovsd qword ptr [rdi + {WS_OFFSET}], xmm0
.Lrefit_ret:
    ret
END zp_ws_refit

# f64 zp_ws_scroll_needed(const Workspace *ws, const Area *a, u32 index)
FUNC zp_ws_scroll_needed
    mov r10d, edx
    call .Lws_view
    sub rsp, 8
    vmovsd qword ptr [rsp], xmm0
    call .Lws_fit
    vaddsd xmm0, xmm0, xmm7
    vsubsd xmm0, xmm0, qword ptr [rsp]
    vandpd xmm0, xmm0, xmmword ptr [rip + .Labs_mask]
    add rsp, 8
    ret
END zp_ws_scroll_needed

# opens/closes the column's place: moves column r9d from rdx -> rcx (they may overlap).
# rdx source index, rcx target index, r9 count. clobbers: rax, rcx, rdx, r9, ymm0, xmm1
.p2align 4
.Lws_shift:
    test r9, r9
    jz .Lshift_ret
    cmp rcx, rdx
    jb .Lshift_down
    # to the left: start from the end
    lea rdx, [rdx + r9 - 1]
    lea rcx, [rcx + r9 - 1]
    mov rax, -{COL_SIZE}
    jmp .Lshift_go
.Lshift_down:
    mov rax, {COL_SIZE}
.Lshift_go:
    imul rdx, rdx, {COL_SIZE}
    imul rcx, rcx, {COL_SIZE}
    add rdx, rdi
    add rcx, rdi
.Lshift_next:
    vmovups ymm0, ymmword ptr [rdx]
    vmovsd xmm1, qword ptr [rdx + 32]
    vmovups ymmword ptr [rcx], ymm0
    vmovsd qword ptr [rcx + 32], xmm1
    add rdx, rax
    add rcx, rax
    dec r9
    jnz .Lshift_next
    vzeroupper
.Lshift_ret:
    ret

# i32 zp_ws_insert(Workspace *ws, const Area *a, const Column *c)
#   the new column's index; -1 if there's no room.
FUNC zp_ws_insert
    push rbx
    push r12
    sub rsp, 8
    mov rbx, rdx
    mov r12d, dword ptr [rdi + {WS_N}]
    mov eax, -1
    cmp r12d, {MAX_COLUMNS}
    jae .Linsert_ret
    xor r10d, r10d
    test r12d, r12d
    jz .Linsert_store
    mov r10d, dword ptr [rdi + {WS_ACTIVE}]
    inc r10d
    mov edx, r10d
    lea ecx, [r10 + 1]
    mov r9d, r12d
    sub r9d, r10d
    call .Lws_shift
.Linsert_store:
    mov eax, r10d
    imul rax, rax, {COL_SIZE}
    vmovups ymm0, ymmword ptr [rbx]
    vmovsd xmm1, qword ptr [rbx + 32]
    vmovups ymmword ptr [rdi + rax], ymm0
    vmovsd qword ptr [rdi + rax + 32], xmm1
    vzeroupper
    inc dword ptr [rdi + {WS_N}]
    vmovsd xmm0, qword ptr [rdi + {WS_OFFSET}]
    vmovsd qword ptr [rsp], xmm0
    test r12d, r12d
    jnz .Linsert_scroll
    # empty area: the earlier scroll leaves no trace.
    vxorpd xmm0, xmm0, xmm0
    call .Lws_activate
    jmp .Linsert_done
.Linsert_scroll:
    call .Lws_view
    call .Lws_activate
    vmovsd xmm0, qword ptr [rsp]
    vmovsd qword ptr [rdi + {WS_PREV}], xmm0
    mov dword ptr [rdi + {WS_HAS_PREV}], 1
.Linsert_done:
    mov eax, r10d
.Linsert_ret:
    add rsp, 8
    pop r12
    pop rbx
    ret
END zp_ws_insert

# void zp_ws_remove(Workspace *ws, const Area *a, u32 index)
FUNC zp_ws_remove
    push rbx
    mov ebx, edx
    mov r9d, dword ptr [rdi + {WS_N}]
    cmp ebx, r9d
    jae .Lremove_done
    mov eax, dword ptr [rdi + {WS_ACTIVE}]
    lea ecx, [rbx + 1]
    cmp ecx, eax
    jne .Lremove_not_opener
    mov dword ptr [rdi + {WS_HAS_PREV}], 0          # the window to return to is gone
.Lremove_not_opener:
    cmp ebx, eax
    jne .Lremove_shift
    mov dword ptr [rdi + {WS_HAS_RESTORE}], 0
.Lremove_shift:
    lea edx, [rbx + 1]
    mov ecx, ebx
    sub r9d, edx
    call .Lws_shift
    dec dword ptr [rdi + {WS_N}]
    jnz .Lremove_active
    vxorpd xmm0, xmm0, xmm0
    vmovsd qword ptr [rdi + {WS_OFFSET}], xmm0
    mov dword ptr [rdi + {WS_ACTIVE}], 0
    mov dword ptr [rdi + {WS_HAS_PREV}], 0
    mov dword ptr [rdi + {WS_HAS_RESTORE}], 0
    jmp .Lremove_done
.Lremove_active:
    mov eax, dword ptr [rdi + {WS_ACTIVE}]
    cmp ebx, eax
    ja .Lremove_done
    je .Lremove_was_active
    dec dword ptr [rdi + {WS_ACTIVE}]
    mov dword ptr [rdi + {WS_HAS_PREV}], 0
    jmp .Lremove_done
.Lremove_was_active:
    cmp dword ptr [rdi + {WS_HAS_PREV}], 0
    je .Lremove_neighbour
    test ebx, ebx
    jz .Lremove_neighbour
    # it was opened from the left: go back to it and the old view.
    dec dword ptr [rdi + {WS_ACTIVE}]
    vmovsd xmm0, qword ptr [rdi + {WS_PREV}]
    vmovsd qword ptr [rdi + {WS_OFFSET}], xmm0
    mov dword ptr [rdi + {WS_HAS_PREV}], 0
    pop rbx
    jmp zp_ws_refit
.Lremove_neighbour:
    # the one on the right already took its place; if the right is empty, go to the one at the end.
    cmp ebx, dword ptr [rdi + {WS_N}]
    jb .Lremove_done
    lea edx, [rbx - 1]
    pop rbx
    jmp zp_ws_focus
.Lremove_done:
    pop rbx
    ret
END zp_ws_remove

# void zp_ws_move(Workspace *ws, const Area *a, u32 to)
FUNC zp_ws_move
    push rbx
    push r12
    sub rsp, 56                     # view, then Column
    mov ebx, edx
    mov r12d, dword ptr [rdi + {WS_ACTIVE}]
    cmp ebx, dword ptr [rdi + {WS_N}]
    jae .Lmove_ret
    cmp ebx, r12d
    je .Lmove_ret
    call .Lws_view
    vmovsd qword ptr [rsp], xmm0
    imul r8, r12, {COL_SIZE}
    vmovups ymm0, ymmword ptr [rdi + r8]
    vmovsd xmm1, qword ptr [rdi + r8 + 32]
    vmovups ymmword ptr [rsp + 8], ymm0
    vmovsd qword ptr [rsp + 40], xmm1
    vzeroupper
    # the ones in between shift by one.
    cmp ebx, r12d
    jb .Lmove_left
    lea edx, [r12 + 1]
    mov ecx, r12d
    mov r9d, ebx
    sub r9d, r12d
    jmp .Lmove_shift
.Lmove_left:
    mov edx, ebx
    lea ecx, [rbx + 1]
    mov r9d, r12d
    sub r9d, ebx
.Lmove_shift:
    call .Lws_shift
    imul r8, rbx, {COL_SIZE}
    vmovups ymm0, ymmword ptr [rsp + 8]
    vmovsd xmm1, qword ptr [rsp + 40]
    vmovups ymmword ptr [rdi + r8], ymm0
    vmovsd qword ptr [rdi + r8 + 32], xmm1
    vzeroupper
    mov r10d, ebx
    vmovsd xmm0, qword ptr [rsp]
    call .Lws_activate
.Lmove_ret:
    add rsp, 56
    pop r12
    pop rbx
    ret
END zp_ws_move

# void zp_ws_set_mode(Workspace *ws, const Area *a, u32 index, u32 mode)
FUNC zp_ws_set_mode
    cmp edx, dword ptr [rdi + {WS_N}]
    jae .Lmode_ret
    mov r8d, edx
    imul r8, r8, {COL_SIZE}
    mov eax, dword ptr [rdi + r8 + {COL_MODE}]      # eskisi
    cmp eax, ecx
    je .Lmode_ret
    mov dword ptr [rdi + r8 + {COL_MODE}], ecx
    cmp edx, dword ptr [rdi + {WS_ACTIVE}]
    jne .Lmode_ret
    cmp ecx, {MODE_FULLSCREEN}
    jne .Lmode_leaving
    vmovsd xmm0, qword ptr [rdi + {WS_OFFSET}]
    vmovsd qword ptr [rdi + {WS_RESTORE}], xmm0
    mov dword ptr [rdi + {WS_HAS_RESTORE}], 1
    jmp zp_ws_refit
.Lmode_leaving:
    cmp eax, {MODE_FULLSCREEN}
    jne zp_ws_refit
    cmp dword ptr [rdi + {WS_HAS_RESTORE}], 0
    je zp_ws_refit
    vmovsd xmm0, qword ptr [rdi + {WS_RESTORE}]
    vmovsd qword ptr [rdi + {WS_OFFSET}], xmm0
    mov dword ptr [rdi + {WS_HAS_RESTORE}], 0
    jmp zp_ws_refit
.Lmode_ret:
    ret
END zp_ws_set_mode

# void zp_ws_rects(const Workspace *ws, const Area *a, f64 (*out)[4])
#   xmm4 x   xmm5 y   xmm6 h   r10d index
FUNC zp_ws_rects
    cmp dword ptr [rdi + {WS_N}], 0
    je .Lrects_ret
    call .Lws_view
    vxorpd xmm4, xmm4, xmm4
    vsubsd xmm4, xmm4, xmm0
    vmovsd xmm1, qword ptr [rsi + {A_GAPS}]
    vaddsd xmm5, xmm1, qword ptr [rsi + {A_Y}]
    vmovsd xmm6, qword ptr [rsi + {A_H}]
    vmulsd xmm1, xmm1, qword ptr [rip + .Ltwo]
    vsubsd xmm6, xmm6, xmm1
    vroundsd xmm6, xmm6, xmm6, 9
    vmaxsd xmm6, xmm6, qword ptr [rip + .Lone]
    xor r10d, r10d
.Lrects_next:
    mov eax, r10d
    call .Lws_width                 # xmm0 en, r9d mode
    vmovapd xmm2, xmm5
    vmovapd xmm3, xmm6
    cmp r9d, {MODE_FULLSCREEN}
    jne .Lrects_store
    vxorpd xmm2, xmm2, xmm2
    vmovsd xmm3, qword ptr [rsi + {A_OUT_H}]
.Lrects_store:
    vunpcklpd xmm2, xmm4, xmm2      # x y
    vunpcklpd xmm3, xmm0, xmm3      # en boy
    vinsertf128 ymm2, ymm2, xmm3, 1
    vmovupd ymmword ptr [rdx], ymm2
    vaddsd xmm4, xmm4, xmm0
    vaddsd xmm4, xmm4, qword ptr [rsi + {A_GAPS}]
    add rdx, 32
    inc r10d
    cmp r10d, dword ptr [rdi + {WS_N}]
    jb .Lrects_next
    vzeroupper
.Lrects_ret:
    ret
END zp_ws_rects

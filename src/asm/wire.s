# decodes and encodes wayland messages.
# message: u32 object | u32 size<<16 | opcode | body. everything is 4-byte aligned.

.text

# i32 zp_wire_decode(Client *c, const u8 *body, u32 len, const MsgDesc *desc, Arg *out)
#   rdi c   rsi read position   rdx remaining bytes   r8 out
#   r9 signature   r10 types   r11 received fd count   rax/rcx/rbx temporary
FUNC zp_wire_decode
    push rbx
    mov edx, edx
    mov r9, qword ptr [rcx + {MSG_SIG}]
    mov r10, qword ptr [rcx + {MSG_TYPES}]
    xor r11d, r11d

.Ldec_next:
    movzx eax, byte ptr [r9]
    inc r9
    test eax, eax
    jz .Ldec_end
    cmp eax, 'h'
    je .Ldec_fd

    cmp rdx, 4
    jb .Ldec_bad
    mov ecx, dword ptr [rsi]
    add rsi, 4
    sub rdx, 4
    cmp eax, 'u'
    je .Ldec_word
    cmp eax, 'n'
    je .Ldec_word
    cmp eax, 'o'
    je .Ldec_object
    cmp eax, 'O'
    je .Ldec_object
    cmp eax, 'i'
    je .Ldec_signed
    cmp eax, 'f'
    jne .Ldec_blob                  # s, S, a
.Ldec_signed:
    movsxd rcx, ecx
.Ldec_word:
    mov qword ptr [r8], rcx
    mov qword ptr [r8 + 8], 0
.Ldec_stored:
    add r8, 16
    add r10, 8
    jmp .Ldec_next

.Ldec_blob:
    test ecx, ecx
    jnz .Ldec_blob_data
    cmp eax, 's'                    # null olamaz
    jne .Ldec_word
    jmp .Ldec_bad
.Ldec_blob_data:
    lea rbx, [rcx + 3]              # 64 bit: 0xffffffff tasmaz
    and rbx, -4
    cmp rbx, rdx
    ja .Ldec_bad
    cmp eax, 'a'
    je .Ldec_blob_ok
    cmp byte ptr [rsi + rcx - 1], 0
    jne .Ldec_bad
.Ldec_blob_ok:
    mov qword ptr [r8], rsi
    mov qword ptr [r8 + 8], rcx
    add rsi, rbx
    sub rdx, rbx
    jmp .Ldec_stored

.Ldec_object:
    test ecx, ecx
    jnz .Ldec_object_id
    cmp eax, 'O'
    je .Ldec_word
    jmp .Ldec_bad_object
.Ldec_object_id:
    mov ebx, ecx
    OBJECT_INDEX ebx, eax, .Ldec_bad_object
    OBJECT_SLOT rbx, rbx, rdi
    mov rax, qword ptr [rbx + {O_IFACE}]
    test rax, rax
    jz .Ldec_bad_object
    cmp qword ptr [r10], 0          # tur belirtilmemis
    je .Ldec_object_ok
    cmp rax, qword ptr [r10]
    jne .Ldec_bad_object
.Ldec_object_ok:
    mov rax, qword ptr [rbx + {O_DATA}]
    mov qword ptr [r8], rcx
    mov qword ptr [r8 + 8], rax
    jmp .Ldec_stored

.Ldec_fd:
    cmp r11d, dword ptr [rdi + {C_FDS_IN_LEN}]
    jae .Ldec_bad
    movsxd rcx, dword ptr [rdi + r11*4 + {C_FDS_IN}]
    inc r11d
    jmp .Ldec_word

.Ldec_end:
    test rdx, rdx                   # leftover bytes
    jnz .Ldec_bad
    xor eax, eax
    test r11d, r11d
    jz .Ldec_ret
    # drop the received fds from the front of the queue.
    mov ecx, dword ptr [rdi + {C_FDS_IN_LEN}]
    sub ecx, r11d
    mov dword ptr [rdi + {C_FDS_IN_LEN}], ecx
    lea rsi, [rdi + r11*4 + {C_FDS_IN}]
    lea rdi, [rdi + {C_FDS_IN}]
    rep movsd
.Ldec_ret:
    pop rbx
    ret
.Ldec_bad:
    mov eax, 2
    pop rbx
    ret
.Ldec_bad_object:
    mov eax, 1
    pop rbx
    ret
END zp_wire_decode

# i32 zp_event(Client *c, u32 id, u32 opcode, const char *sig, const Arg *args)
#   r9 message start   r10 write position   r11 limit   ebx fd count   r12 temporary
# out_len only advances when the message is complete.
FUNC zp_event
    push rbx
    push r12
    cmp dword ptr [rdi + {C_STATE}], 0
    jne .Lev_fail
    mov eax, dword ptr [rdi + {C_OUT_LEN}]
    mov r9, qword ptr [rdi + {C_OUT_BUF}]
    lea r11, [r9 + {BUF_SIZE}]
    add r9, rax
    lea rax, [r9 + {MAX_MSG}]
    cmp rax, r11
    cmovb r11, rax
    lea r10, [r9 + 8]
    cmp r10, r11
    ja .Lev_full
    mov dword ptr [r9], esi
    mov dword ptr [r9 + 4], edx
    mov ebx, dword ptr [rdi + {C_FDS_OUT_LEN}]

.Lev_next:
    movzx eax, byte ptr [rcx]
    inc rcx
    test eax, eax
    jz .Lev_end
    cmp eax, 'h'
    je .Lev_fd
    lea r12, [r10 + 4]
    cmp r12, r11
    ja .Lev_full
    cmp eax, 's'
    je .Lev_blob
    cmp eax, 'S'
    je .Lev_blob
    cmp eax, 'a'
    je .Lev_blob
    mov eax, dword ptr [r8]
    mov dword ptr [r10], eax
    mov r10, r12
.Lev_stored:
    add r8, 16
    jmp .Lev_next

.Lev_fd:
    cmp ebx, {MAX_FDS_OUT}
    jae .Lev_full
    mov eax, dword ptr [r8]
    mov dword ptr [rdi + rbx*4 + {C_FDS_OUT}], eax
    inc ebx
    jmp .Lev_stored

.Lev_blob:
    mov rax, qword ptr [r8 + 8]
    cmp rax, {MAX_MSG}
    ja .Lev_full
    mov dword ptr [r10], eax
    mov r10, r12
    lea r12, [r10 + rax + 3]
    and r12, -4                     # out_buf and out_len are 4-byte aligned
    cmp r12, r11
    ja .Lev_full
    push rdi
    push rcx
    mov rdi, r10
    mov rsi, qword ptr [r8]
    mov rcx, rax
    rep movsb
    mov rcx, r12
    sub rcx, rdi
    xor eax, eax
    rep stosb                       # padding bytes are zero
    pop rcx
    pop rdi
    mov r10, r12
    jmp .Lev_stored

.Lev_end:
    mov rax, r10
    sub rax, r9
    add dword ptr [rdi + {C_OUT_LEN}], eax
    shl eax, 16
    or dword ptr [r9 + 4], eax
    mov dword ptr [rdi + {C_FDS_OUT_LEN}], ebx
    xor eax, eax
    pop r12
    pop rbx
    ret
.Lev_full:
    KILL rdi, rax
.Lev_fail:
    mov eax, -1
    pop r12
    pop rbx
    ret
END zp_event

# i32 zp_post_error(Client *c, u32 id, u32 code, const char *msg)
FUNC zp_post_error
    push rbx
    sub rsp, 48                     # Arg[3]: nesne, kod, metin
    cmp dword ptr [rdi + {C_STATE}], 0
    jne .Lerr_ret
    mov rbx, rdi
    mov dword ptr [rdi + {C_ERROR_CODE}], edx
    mov esi, esi
    mov edx, edx
    mov qword ptr [rsp], rsi
    mov qword ptr [rsp + 8], 0
    mov qword ptr [rsp + 16], rdx
    mov qword ptr [rsp + 24], 0
    mov qword ptr [rsp + 32], rcx
    xor eax, eax
.Lerr_len:
    inc rax
    cmp byte ptr [rcx + rax - 1], 0
    jne .Lerr_len
    mov qword ptr [rsp + 40], rax   # NUL dahil
    mov esi, 1
    mov edx, {EV_ERROR}
    lea rcx, [rip + .Lsig_ous]
    mov r8, rsp
    call zp_event
    KILL rbx, rax
.Lerr_ret:
    mov eax, -1
    add rsp, 48
    pop rbx
    ret
END zp_post_error

.section .rodata
.Lsig_ous:
    .asciz "ous"
.text

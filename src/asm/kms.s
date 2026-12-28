# display controller: atomic requests and flip events.

.set SYS_READ, 0
.set SYS_IOCTL, 16
.set EINTR_, 4
.set EAGAIN_, 11
.set EINVAL_, 22
.set IOCTL_ATOMIC, 0xc03864bc       # DRM_IOWR(0xBC, drm_mode_atomic)
.set KA_COUNTS, 4 * {KMS_MAX}       # KmsArrays: objs, counts, props, values
.set KA_PROPS, 8 * {KMS_MAX}
.set KA_VALUES, 12 * {KMS_MAX}
.set KA_SIZE, 20 * {KMS_MAX}
.set EVENT_BUF, 1024
.set EV_FLIP, 2                     # DRM_EVENT_FLIP_COMPLETE
.set EV_FLIP_LEN, 32

.text

# u32 zp_kms_arrays(const KmsProp *props, u32 n, KmsArrays *out)
#   consecutive props of the same object are grouped into one run; returns the run count.
#   rdi request   rcx position   rax run count   r9d object of the open run
FUNC zp_kms_arrays
    xor eax, eax
    xor ecx, ecx
    xor r9d, r9d                    # object numbers are never zero
.Lka_next:
    cmp ecx, esi
    jae .Lka_ret
    mov r8d, dword ptr [rdi + {KP_OBJECT}]
    mov r10d, dword ptr [rdi + {KP_PROP}]
    mov r11, qword ptr [rdi + {KP_VALUE}]
    mov dword ptr [rdx + rcx*4 + KA_PROPS], r10d
    mov qword ptr [rdx + rcx*8 + KA_VALUES], r11
    test eax, eax
    jz .Lka_open
    cmp r8d, r9d
    je .Lka_count
.Lka_open:
    mov r9d, r8d
    mov dword ptr [rdx + rax*4], r8d
    mov dword ptr [rdx + rax*4 + KA_COUNTS], 0
    inc eax
.Lka_count:
    inc dword ptr [rdx + rax*4 + KA_COUNTS - 4]
    add rdi, {KP_SIZE}
    inc ecx
    jmp .Lka_next
.Lka_ret:
    ret
END zp_kms_arrays

# i32 zp_kms_commit(const KmsRequest *req)
#   0 or -errno.
#   rbx request   [rsp] drm_mode_atomic (56 bytes)   [rsp + 64] KmsArrays
FUNC zp_kms_commit
    push rbx
    sub rsp, 64 + KA_SIZE
    mov rbx, rdi
    mov esi, dword ptr [rbx + {KR_N}]
    mov eax, -EINVAL_
    lea ecx, [rsi - 1]
    cmp ecx, {KMS_MAX}
    jae .Lkc_ret                    # empty or does not fit
    mov rdi, qword ptr [rbx + {KR_PROPS}]
    lea rdx, [rsp + 64]
    call zp_kms_arrays
    mov ecx, dword ptr [rbx + {KR_FLAGS}]
    mov dword ptr [rsp], ecx
    mov dword ptr [rsp + 4], eax
    lea rcx, [rsp + 64]
    mov qword ptr [rsp + 8], rcx    # objs
    lea rdx, [rcx + KA_COUNTS]
    mov qword ptr [rsp + 16], rdx
    lea rdx, [rcx + KA_PROPS]
    mov qword ptr [rsp + 24], rdx
    lea rdx, [rcx + KA_VALUES]
    mov qword ptr [rsp + 32], rdx
    mov qword ptr [rsp + 40], 0
    mov rax, qword ptr [rbx + {KR_USER}]
    mov qword ptr [rsp + 48], rax
.Lkc_again:
    mov edi, dword ptr [rbx + {KR_FD}]
    mov esi, IOCTL_ATOMIC
    mov rdx, rsp
    mov eax, SYS_IOCTL
    syscall
    cmp eax, -EINTR_
    je .Lkc_again
.Lkc_ret:
    add rsp, 64 + KA_SIZE
    pop rbx
    ret
END zp_kms_commit

# i32 zp_kms_parse(const u8 *buf, u64 len, FlipEvent *out, u32 max)
#   parses flip events; returns the count. stops at a partial or bad event, and skips
#   unknown ones by their length.
#   rdi event   rsi remaining   rdx out   ecx room   eax count
FUNC zp_kms_parse
    xor eax, eax
.Lkp_next:
    cmp rsi, 8
    jb .Lkp_ret
    mov r8d, dword ptr [rdi + 4]
    cmp r8, 8
    jb .Lkp_ret
    cmp r8, rsi
    ja .Lkp_ret
    cmp dword ptr [rdi], EV_FLIP
    jne .Lkp_skip
    cmp r8d, EV_FLIP_LEN
    jb .Lkp_skip
    cmp eax, ecx
    jae .Lkp_ret
    mov r9, qword ptr [rdi + 8]
    mov qword ptr [rdx + {FE_USER}], r9
    mov r9d, dword ptr [rdi + 16]
    imul r9, r9, 1000000000
    mov r10d, dword ptr [rdi + 20]
    imul r10, r10, 1000
    add r9, r10
    mov qword ptr [rdx + {FE_TIME}], r9
    mov r9d, dword ptr [rdi + 24]
    mov dword ptr [rdx + {FE_SEQUENCE}], r9d
    mov r9d, dword ptr [rdi + 28]
    mov dword ptr [rdx + {FE_CRTC}], r9d
    add rdx, {FE_SIZE}
    inc eax
.Lkp_skip:
    add rdi, r8
    sub rsi, r8
    jmp .Lkp_next
.Lkp_ret:
    ret
END zp_kms_parse

# i32 zp_kms_events(i32 fd, FlipEvent *out, u32 max)
#   reads pending events. 0 if nothing to read, -errno on error.
FUNC zp_kms_events
    push rbx
    push r12
    sub rsp, EVENT_BUF + 8
    mov rbx, rsi
    mov r12d, edx
    mov rsi, rsp
    mov edx, EVENT_BUF
    mov eax, SYS_READ
    syscall
    test rax, rax
    js .Lke_error
    mov rdi, rsp
    mov rsi, rax
    mov rdx, rbx
    mov ecx, r12d
    call zp_kms_parse
    jmp .Lke_ret
.Lke_error:
    xor ecx, ecx
    cmp eax, -EAGAIN_
    cmove eax, ecx
    cmp eax, -EINTR_
    cmove eax, ecx
.Lke_ret:
    add rsp, EVENT_BUF + 8
    pop r12
    pop rbx
    ret
END zp_kms_events

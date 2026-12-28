# epoll loop.

.set SYS_EPOLL_WAIT, 232
.set MAX_EVENTS, 32                 # each one is 12 bytes: u32 events, u64 data

.text

# i32 zp_core_turn(Core *core, i32 timeout_ms)
#   rbx core   r12 index   r13 event count
FUNC zp_core_turn
    push rbx
    push r12
    push r13
    sub rsp, MAX_EVENTS * 12
    mov rbx, rdi
    mov edi, dword ptr [rbx + {CORE_EPFD}]
    movsxd r10, esi
    xor eax, eax
    cmp dword ptr [rbx + {CORE_AGAIN}], eax
    cmovne r10, rax                 # is var: bekleme
    mov dword ptr [rbx + {CORE_AGAIN}], eax
    mov rsi, rsp
    mov edx, MAX_EVENTS
    mov eax, SYS_EPOLL_WAIT
    syscall
    mov r13, rax
    test rax, rax
    jns .Ltu_begin
    cmp rax, -EINTR
    jne .Ltu_ret
    xor r13d, r13d
.Ltu_begin:
    xor r12d, r12d
.Ltu_event:
    cmp r12d, r13d
    jae .Ltu_after
    lea rax, [r12 + r12*2]
    mov esi, dword ptr [rsp + rax*4]
    mov rdi, qword ptr [rsp + rax*4 + 4]
    inc r12d
    call qword ptr [rdi + {SOURCE_HANDLER}]
    jmp .Ltu_event

.Ltu_after:
    cmp dword ptr [rbx + {CORE_DIRTY}], 0
    je .Ltu_flush
    mov rdi, rbx
    call qword ptr [rbx + {CORE_RENDER}]
.Ltu_flush:
    # dead clients are written too: the last error message must arrive.
    mov r12, qword ptr [rbx + {CORE_CLIENTS}]
.Ltu_client:
    test r12, r12
    jz .Ltu_reap
    cmp dword ptr [r12 + {C_OUT_LEN}], 0
    je .Ltu_client_next
    mov rdi, r12
    call zp_client_flush
.Ltu_client_next:
    mov r12, qword ptr [r12 + {C_NEXT}]
    jmp .Ltu_client
.Ltu_reap:
    cmp dword ptr [rbx + {CORE_DEAD}], 0
    je .Ltu_ret
    mov dword ptr [rbx + {CORE_DEAD}], 0
    mov rdi, rbx
    call qword ptr [rbx + {CORE_REAP}]
    # the draw step ran; moving windows need one more turn for their position.
    mov eax, dword ptr [rbx + {CORE_DIRTY}]
    or dword ptr [rbx + {CORE_AGAIN}], eax
.Ltu_ret:
    mov eax, r13d
    add rsp, MAX_EVENTS * 12
    pop r13
    pop r12
    pop rbx
    ret
END zp_core_turn

# i32 zp_core_run(Core *core)
FUNC zp_core_run
    push rbx
    mov rbx, rdi
.Lru_turn:
    xor eax, eax
    cmp dword ptr [rbx + {CORE_QUIT}], 0
    jne .Lru_ret
    mov rdi, rbx
    mov esi, -1
    call zp_core_turn
    test eax, eax
    jns .Lru_turn
.Lru_ret:
    pop rbx
    ret
END zp_core_run

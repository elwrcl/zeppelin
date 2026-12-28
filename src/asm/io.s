# client socket: read, dispatch, write. system calls are made directly.
#
# recvmsg/sendmsg stack layout (relative to rsp):
#   0..56    struct msghdr
#   64..80   struct iovec
#   80..208  cmsghdr (16 bytes) + up to 28 fds

.set SYS_CLOSE, 3
.set SYS_SENDMSG, 46
.set SYS_RECVMSG, 47
.set SYS_EPOLL_CTL, 233
.set EPOLL_CTL_MOD, 3
.set EPOLLIN, 1
.set EPOLLOUT, 4
.set EPOLLERR_HUP, 0x18
.set EINTR, 4
.set EAGAIN, 11
.set MSG_CTRUNC, 8
.set RECV_FLAGS, 0x40000040         # MSG_CMSG_CLOEXEC | MSG_DONTWAIT
.set SEND_FLAGS, 0x4040             # MSG_NOSIGNAL | MSG_DONTWAIT

.text

# void zp_client_handler(Source *source, u32 events)
FUNC zp_client_handler
    push rbx
    push r12
    sub rsp, 8
    mov rbx, rdi                    # Source, Client'in ilk alani
    mov r12d, esi
    cmp dword ptr [rbx + {C_STATE}], 0
    jne .Lch_ret
    test r12d, EPOLLOUT
    jz .Lch_in
    call zp_client_flush
    test eax, eax
    js .Lch_ret
.Lch_in:
    test r12d, EPOLLIN
    jz .Lch_hup
    mov rdi, rbx
    call zp_client_read
    test eax, eax
    js .Lch_kill
    mov rdi, rbx
    call zp_client_dispatch
    jmp .Lch_ret
.Lch_hup:
    test r12d, EPOLLERR_HUP
    jz .Lch_ret
.Lch_kill:
    KILL rbx, rax
.Lch_ret:
    add rsp, 8
    pop r12
    pop rbx
    ret
END zp_client_handler

# i32 zp_client_read(Client *c)
FUNC zp_client_read
    push rbx
    sub rsp, 208
    mov rbx, rdi
.Lrd_again:
    xor eax, eax
    mov qword ptr [rsp], rax        # msg_name
    mov qword ptr [rsp + 8], rax    # msg_namelen
    lea rcx, [rsp + 64]
    mov qword ptr [rsp + 16], rcx   # msg_iov
    mov qword ptr [rsp + 24], 1     # msg_iovlen
    lea rcx, [rsp + 80]
    mov qword ptr [rsp + 32], rcx   # msg_control
    mov qword ptr [rsp + 40], 128   # msg_controllen
    mov qword ptr [rsp + 48], rax   # msg_flags
    mov eax, dword ptr [rbx + {C_IN_LEN}]
    mov rcx, qword ptr [rbx + {C_IN_BUF}]
    add rcx, rax
    mov qword ptr [rsp + 64], rcx
    mov ecx, {BUF_SIZE}
    sub rcx, rax                    # remaining < 4096 after dispatch: there is always room
    mov qword ptr [rsp + 72], rcx
    mov edi, dword ptr [rbx + {C_FD}]
    mov rsi, rsp
    mov edx, RECV_FLAGS
    mov eax, SYS_RECVMSG
    syscall
    cmp rax, -EINTR
    je .Lrd_again
    cmp rax, -EAGAIN
    je .Lrd_empty
    test rax, rax
    jle .Lrd_fail
    add dword ptr [rbx + {C_IN_LEN}], eax

    xor r8d, r8d                    # result
    test dword ptr [rsp + 48], MSG_CTRUNC
    jz .Lrd_fds
    dec r8d                         # the kernel dropped the fd: messages no longer fit
.Lrd_fds:
    cmp qword ptr [rsp + 40], 16
    jbe .Lrd_done
    cmp dword ptr [rsp + 88], 1     # SOL_SOCKET
    jne .Lrd_done
    cmp dword ptr [rsp + 92], 1     # SCM_RIGHTS
    jne .Lrd_done
    mov r9, qword ptr [rsp + 80]
    sub r9, 16
    shr r9, 2                       # fd sayisi
    lea r10, [rsp + 96]
.Lrd_fd:
    test r9, r9
    jz .Lrd_done
    mov edi, dword ptr [r10]
    add r10, 4
    dec r9
    mov eax, dword ptr [rbx + {C_FDS_IN_LEN}]
    cmp eax, {MAX_FDS_IN}
    jae .Lrd_fd_full
    mov dword ptr [rbx + rax*4 + {C_FDS_IN}], edi
    inc dword ptr [rbx + {C_FDS_IN_LEN}]
    jmp .Lrd_fd
.Lrd_fd_full:
    mov eax, SYS_CLOSE
    syscall
    mov r8d, -1
    jmp .Lrd_fd
.Lrd_empty:
    xor r8d, r8d
.Lrd_done:
    mov eax, r8d
    add rsp, 208
    pop rbx
    ret
.Lrd_fail:
    mov eax, -1
    add rsp, 208
    pop rbx
    ret
END zp_client_read

# void zp_client_dispatch(Client *c)
#   rbx c   r12 position in in_buf   r13 message size   r14 MsgDesc   ebp object
#   rsp..rsp+320: Arg[20]
FUNC zp_client_dispatch
    push rbx
    push rbp
    push r12
    push r13
    push r14
    sub rsp, 320
    mov rbx, rdi
    xor r12d, r12d

.Ldi_next:
    mov eax, dword ptr [rbx + {C_IN_LEN}]
    sub eax, r12d
    cmp eax, 8
    jb .Ldi_done
    mov rsi, qword ptr [rbx + {C_IN_BUF}]
    add rsi, r12
    mov ebp, dword ptr [rsi]
    mov r13d, dword ptr [rsi + 4]
    add rsi, 8                      # govde
    movzx edx, r13w                 # opcode
    shr r13d, 16                    # boyut
    cmp r13d, 8
    jb .Ldi_bad_message
    test r13d, 3
    jnz .Ldi_bad_message
    cmp r13d, {MAX_MSG}
    ja .Ldi_bad_message
    cmp eax, r13d
    jb .Ldi_done                    # the rest has not arrived yet

    mov r8d, ebp
    OBJECT_INDEX r8d, ecx, .Ldi_bad_object
    OBJECT_SLOT r8, r8, rbx
    mov rax, qword ptr [r8 + {O_IFACE}]
    test rax, rax
    jz .Ldi_bad_object
    cmp edx, dword ptr [rax + {I_N_REQUESTS}]
    jae .Ldi_bad_method
    imul r14d, edx, {MSG_SIZE}
    add r14, qword ptr [rax + {I_REQUESTS}]
    mov ecx, dword ptr [r14 + {MSG_SINCE}]
    cmp ecx, dword ptr [r8 + {O_VERSION}]
    ja .Ldi_bad_method
    cmp qword ptr [r14 + {MSG_HANDLER}], 0
    je .Ldi_bad_method

    mov rdi, rbx
    lea edx, [r13 - 8]
    mov rcx, r14
    mov r8, rsp
    call zp_wire_decode
    cmp eax, 1
    je .Ldi_bad_object
    ja .Ldi_bad_message
    add r12d, r13d

    mov rdi, rbx
    mov esi, ebp
    mov rdx, rsp
    call qword ptr [r14 + {MSG_HANDLER}]
    test eax, eax
    jnz .Ldi_kill
    # if the handler took the data, the slot must be freed right away. the client may
    # be dead by the time events are written; so this step comes before the death check.
    cmp dword ptr [r14 + {MSG_DESTRUCTOR}], 0
    je .Ldi_alive
    mov rdi, rbx
    mov esi, ebp
    call zp_object_remove
.Ldi_alive:
    cmp dword ptr [rbx + {C_STATE}], 0
    jne .Ldi_ret
    # a long request sequence may write in between without moving out_buf or the fd position.
    cmp dword ptr [rbx + {C_FDS_OUT_LEN}], {MAX_FDS_OUT} / 2
    jae .Ldi_flush
    cmp dword ptr [rbx + {C_OUT_LEN}], {BUF_SIZE} / 2
    jb .Ldi_next
.Ldi_flush:
    mov rdi, rbx
    call zp_client_flush
    test eax, eax
    jns .Ldi_next
    jmp .Ldi_ret

.Ldi_done:
    test r12d, r12d
    jz .Ldi_ret
    # move the half message to the front.
    mov rdi, qword ptr [rbx + {C_IN_BUF}]
    lea rsi, [rdi + r12]
    mov ecx, eax
    mov dword ptr [rbx + {C_IN_LEN}], eax
    rep movsb
    jmp .Ldi_ret

.Ldi_bad_object:
    lea rcx, [rip + .Lmsg_object]
    xor edx, edx                    # invalid_object
    jmp .Ldi_error
.Ldi_bad_method:
    lea rcx, [rip + .Lmsg_method]
    mov edx, 1                      # invalid_method
    jmp .Ldi_error
.Ldi_bad_message:
    lea rcx, [rip + .Lmsg_message]
    mov edx, 1
.Ldi_error:
    mov rdi, rbx
    mov esi, 1
    call zp_post_error
.Ldi_kill:
    KILL rbx, rax
.Ldi_ret:
    add rsp, 320
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
END zp_client_dispatch

# i32 zp_client_flush(Client *c)
FUNC zp_client_flush
    push rbx
    sub rsp, 208
    mov rbx, rdi
.Lfl_again:
    mov ecx, dword ptr [rbx + {C_OUT_LEN}]
    xor eax, eax
    test ecx, ecx
    jz .Lfl_pollout                 # bitti: EPOLLOUT istenmez
    mov qword ptr [rsp], rax
    mov qword ptr [rsp + 8], rax
    lea rdx, [rsp + 64]
    mov qword ptr [rsp + 16], rdx
    mov qword ptr [rsp + 24], 1
    mov qword ptr [rsp + 32], rax
    mov qword ptr [rsp + 40], rax
    mov qword ptr [rsp + 48], rax
    mov rdx, qword ptr [rbx + {C_OUT_BUF}]
    mov qword ptr [rsp + 64], rdx
    mov qword ptr [rsp + 72], rcx

    mov ecx, dword ptr [rbx + {C_FDS_OUT_LEN}]
    test ecx, ecx
    jz .Lfl_send
    lea rdx, [rcx*4 + 16]
    mov qword ptr [rsp + 80], rdx   # cmsg_len
    mov qword ptr [rsp + 40], rdx
    lea rax, [rsp + 80]
    mov qword ptr [rsp + 32], rax
    mov dword ptr [rsp + 88], 1     # SOL_SOCKET
    mov dword ptr [rsp + 92], 1     # SCM_RIGHTS
    lea rsi, [rbx + {C_FDS_OUT}]
    lea rdi, [rsp + 96]
    rep movsd
.Lfl_send:
    mov edi, dword ptr [rbx + {C_FD}]
    mov rsi, rsp
    mov edx, SEND_FLAGS
    mov eax, SYS_SENDMSG
    syscall
    cmp rax, -EINTR
    je .Lfl_again
    cmp rax, -EAGAIN
    je .Lfl_blocked
    test rax, rax
    js .Lfl_fail

    mov ecx, dword ptr [rbx + {C_OUT_LEN}]
    sub ecx, eax
    mov dword ptr [rbx + {C_OUT_LEN}], ecx
    mov rdi, qword ptr [rbx + {C_OUT_BUF}]
    lea rsi, [rdi + rax]
    rep movsb
    # fds went out with the first byte; close our copies.
    mov r8d, dword ptr [rbx + {C_FDS_OUT_LEN}]
    mov dword ptr [rbx + {C_FDS_OUT_LEN}], 0
.Lfl_close:
    test r8d, r8d
    jz .Lfl_again
    dec r8d
    mov edi, dword ptr [rbx + r8*4 + {C_FDS_OUT}]
    mov eax, SYS_CLOSE
    syscall
    jmp .Lfl_close

.Lfl_blocked:
    mov eax, 1
.Lfl_pollout:                       # eax: EPOLLOUT istensin mi
    cmp eax, dword ptr [rbx + {C_POLLOUT}]
    je .Lfl_ok
    mov dword ptr [rbx + {C_POLLOUT}], eax
    lea eax, [rax*4 + EPOLLIN]      # EPOLLOUT = 4
    mov dword ptr [rsp], eax
    mov qword ptr [rsp + 4], rbx    # struct epoll_event sikisik
    mov rdi, qword ptr [rbx + {C_CORE}]
    mov edi, dword ptr [rdi + {CORE_EPFD}]
    mov esi, EPOLL_CTL_MOD
    mov edx, dword ptr [rbx + {C_FD}]
    mov r10, rsp
    mov eax, SYS_EPOLL_CTL
    syscall
.Lfl_ok:
    xor eax, eax
    add rsp, 208
    pop rbx
    ret
.Lfl_fail:
    mov dword ptr [rbx + {C_OUT_LEN}], 0
    KILL rbx, rax
    mov eax, -1
    add rsp, 208
    pop rbx
    ret
END zp_client_flush

.section .rodata
.Lmsg_object:
    .asciz "invalid object"
.Lmsg_method:
    .asciz "invalid method"
.Lmsg_message:
    .asciz "malformed message"
.text

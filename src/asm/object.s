# object table per client: id -> Object slot (24 bytes).

.text

# \out = &client->objects[\id32]; \id32 must already be checked. \id64 is the 64-bit name of the same register.
.macro OBJECT_SLOT out, id64, client
    lea \out, [\id64 + \id64*2]
    shl \out, 3
    add \out, qword ptr [\client + {C_OBJECTS}]
.endm

# turns the id into a table index. client ids are 0..MAX_OBJECTS; server ids
# (0xff000000+) come after them. if it's neither, jumps to \bad.
.macro OBJECT_INDEX id32, tmp32, bad
    lea \tmp32, [\id32 + 0x01000000]        # id - 0xff000000 (mod 2^32)
    cmp \tmp32, {MAX_OBJECTS}
    jae .Lindex_client_\@
    lea \id32, [\tmp32 + {MAX_OBJECTS}]
    jmp .Lindex_ok_\@
.Lindex_client_\@:
    cmp \id32, {MAX_OBJECTS}
    jae \bad
.Lindex_ok_\@:
.endm

# marks the client dead and tells the core it has someone to collect.
.macro KILL client, tmp
    mov dword ptr [\client + {C_STATE}], 1
    mov \tmp, qword ptr [\client + {C_CORE}]
    test \tmp, \tmp
    jz .Lkill_\@
    mov dword ptr [\tmp + {CORE_DEAD}], 1
.Lkill_\@:
.endm

# Object *zp_object_add(Client *c, u32 id, const IfaceDesc *iface, u32 version, u64 data)
FUNC zp_object_add
    xor eax, eax
    mov esi, esi
    lea r9d, [rsi - 1]              # id 0 also trips this check
    cmp r9d, {MAX_OBJECTS} - 1
    jae .Ladd_ret
    mov r10d, dword ptr [rdi + {C_MAX_ID}]
    cmp r9d, r10d                   # id - 1 > max_id: bosluk birakiyor
    ja .Ladd_ret
    OBJECT_SLOT r11, rsi, rdi
    cmp qword ptr [r11 + {O_IFACE}], 0
    jne .Ladd_ret
    mov qword ptr [r11 + {O_IFACE}], rdx
    mov qword ptr [r11 + {O_DATA}], r8
    mov dword ptr [r11 + {O_VERSION}], ecx
    mov dword ptr [r11 + {O_FLAGS}], 0
    cmp esi, r10d
    cmova r10d, esi
    mov dword ptr [rdi + {C_MAX_ID}], r10d
    mov rax, r11
.Ladd_ret:
    ret
END zp_object_add

# Object *zp_object_get(Client *c, u32 id)
FUNC zp_object_get
    xor eax, eax
    mov esi, esi
    OBJECT_INDEX esi, ecx, .Lget_ret
    OBJECT_SLOT rcx, rsi, rdi
    cmp qword ptr [rcx + {O_IFACE}], 0
    cmovne rax, rcx
.Lget_ret:
    ret
END zp_object_get

# void zp_object_remove(Client *c, u32 id)
FUNC zp_object_remove
    mov r8d, esi                    # zp_object_get r8'e dokunmaz
    call zp_object_get
    test rax, rax
    jz .Lremove_ret
    mov qword ptr [rax + {O_IFACE}], 0
    cmp r8d, {MAX_OBJECTS}
    jae .Lremove_ret                # sunucunun kimligi: delete_id gonderilmez
    sub rsp, 24                     # Arg + hizalama
    mov qword ptr [rsp], r8
    mov qword ptr [rsp + 8], 0
    mov esi, 1
    mov edx, {EV_DELETE_ID}
    lea rcx, [rip + .Lsig_u]
    mov r8, rsp
    call zp_event
    add rsp, 24
.Lremove_ret:
    ret
END zp_object_remove

.section .rodata
.Lsig_u:
    .asciz "u"
.text

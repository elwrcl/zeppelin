# wl_surface requests and wl_buffer ownership.
# request handlers: i32 f(Client *c, u32 id, const Arg *args); Arg is 16 bytes.

.text

# \out = the object's data field. the dispatcher has already checked the id.
.macro OBJECT_DATA out, id32, id64, client
    mov \id32, \id32
    OBJECT_SLOT \out, \id64, \client
    mov \out, qword ptr [\out + {O_DATA}]
.endm

FUNC zp_noop
    xor eax, eax
    ret
END zp_noop

# attach(buffer?, x, y)
FUNC zp_surface_attach
    push rbx
    OBJECT_DATA rbx, esi, rsi, rdi
    mov rax, qword ptr [rdx + 8]    # Buffer* ya da null
    test rax, rax
    jz .Lat_old
    inc dword ptr [rax + {B_REFS}]
.Lat_old:
    mov rdi, qword ptr [rbx + {SP_BUFFER}]
    mov qword ptr [rbx + {SP_BUFFER}], rax
    mov dword ptr [rbx + {SP_ATTACHED}], 1
    test rdi, rdi
    jz .Lat_ret
    call zp_buffer_unref
.Lat_ret:
    xor eax, eax
    pop rbx
    ret
END zp_surface_attach

# \lo = max(pos, 0), \hi = min(pos + size, i32 limit); if size <= 0 jumps to .Ldm_ret.
# the negative side is dropped: off-screen damage must not grow the merged box. rcx must be 0.
.macro DAMAGE_SPAN lo, hi, at
    movsxd \lo, dword ptr [rdx + \at]
    movsxd \hi, dword ptr [rdx + \at + 32]
    test \hi, \hi
    jle .Ldm_ret
    add \hi, \lo
    cmp \hi, 0x7fffffff
    cmovg \hi, r11
    test \lo, \lo
    cmovs \lo, rcx
.endm

# damage(x, y, w, h): surface coordinates
FUNC zp_surface_damage
    mov r10d, {SP_SURFACE_DAMAGE}
    jmp .Ldm_common
END zp_surface_damage

# damage_buffer(x, y, w, h): buffer coordinates
FUNC zp_surface_damage_buffer
    mov r10d, {SP_DAMAGE}
.Ldm_common:
    sub rsp, 24
    OBJECT_DATA rax, esi, rsi, rdi
    lea rdi, [rax + r10]
    mov r11d, 0x7fffffff
    xor ecx, ecx
    DAMAGE_SPAN r8, r9, 0
    mov dword ptr [rsp], r8d
    mov dword ptr [rsp + 8], r9d
    DAMAGE_SPAN r8, r9, 16
    mov dword ptr [rsp + 4], r8d
    mov dword ptr [rsp + 12], r9d
    mov rsi, rdi
    mov rdx, rsp
    call zp_rect_union
.Ldm_ret:
    xor eax, eax
    add rsp, 24
    ret
END zp_surface_damage_buffer

# frame(new_id)
FUNC zp_surface_frame
    push rbx
    push r12
    push r13
    OBJECT_DATA rbx, esi, rsi, rdi
    mov r12, rdi
    mov r13d, dword ptr [rdx]
    cmp dword ptr [rbx + {SP_N_FRAMES}], {MAX_FRAMES}
    jae .Lfr_many
    mov esi, r13d
    lea rdx, [rip + {WL_CALLBACK}]
    mov ecx, 1
    xor r8d, r8d
    call zp_object_add
    test rax, rax
    jz .Lfr_bad_id
    mov ecx, dword ptr [rbx + {SP_N_FRAMES}]
    mov dword ptr [rbx + rcx*4 + {SP_FRAMES}], r13d
    inc dword ptr [rbx + {SP_N_FRAMES}]
    xor eax, eax
    jmp .Lfr_ret
.Lfr_bad_id:
    lea rcx, [rip + .Lmsg_new_id]
    xor edx, edx                    # invalid_object
    jmp .Lfr_error
.Lfr_many:
    lea rcx, [rip + .Lmsg_frames]
    mov edx, 2                      # no_memory
.Lfr_error:
    mov rdi, r12
    mov esi, 1
    call zp_post_error
.Lfr_ret:
    pop r13
    pop r12
    pop rbx
    ret
END zp_surface_frame

# set_buffer_scale(i32)
FUNC zp_surface_set_buffer_scale
    mov eax, dword ptr [rdx]
    test eax, eax
    jle .Lsc_bad
    OBJECT_DATA rcx, esi, rsi, rdi
    mov dword ptr [rcx + {SP_SCALE}], eax
    xor eax, eax
    ret
.Lsc_bad:
    lea rcx, [rip + .Lmsg_scale]
    xor edx, edx                    # wl_surface.invalid_scale
    jmp zp_post_error
END zp_surface_set_buffer_scale

# set_buffer_transform(i32)
FUNC zp_surface_set_buffer_transform
    mov eax, dword ptr [rdx]
    cmp eax, 7
    ja .Ltr_bad
    OBJECT_DATA rcx, esi, rsi, rdi
    mov dword ptr [rcx + {SP_TRANSFORM}], eax
    xor eax, eax
    ret
.Ltr_bad:
    lea rcx, [rip + .Lmsg_transform]
    mov edx, 1                      # wl_surface.invalid_transform
    jmp zp_post_error
END zp_surface_set_buffer_transform

# commit()
FUNC zp_surface_commit
    push rbx
    OBJECT_DATA rbx, esi, rsi, rdi
    mov rax, qword ptr [rbx + {S_COMMIT_HOOK}]
    test rax, rax
    jz .Lco_view
    mov rdi, rbx
    call rax
    test eax, eax
    jnz .Lco_ret
.Lco_view:
    mov eax, dword ptr [rbx + {S_PENDING} + {SS_VIEW_SRC} + 8]
    and eax, dword ptr [rbx + {S_PENDING} + {SS_VIEW_DST}]
    cmp eax, -1
    je .Lco_use
    mov rdi, rbx
    call {view_check}
    test eax, eax
    jnz .Lco_ret
.Lco_use:
    # the committed buffer is a use; it returns to the client with release.
    mov rax, qword ptr [rbx + {SP_BUFFER}]
    test rax, rax
    jz .Lco_apply
    inc dword ptr [rax + {B_USES}]
    inc dword ptr [rbx + {S_FRAMES}]
.Lco_apply:
    mov rdi, rbx
    cmp dword ptr [rbx + {S_SYNC}], 0
    je .Lco_now
    mov dword ptr [rbx + {S_HAS_CACHED}], 1     # ebeveynin commit'ini bekler
    lea rsi, [rbx + {S_CACHED}]
    lea rdx, [rbx + {S_PENDING}]
    call zp_state_merge
    xor eax, eax
    jmp .Lco_ret
.Lco_now:
    lea rsi, [rbx + {S_PENDING}]
    call zp_surface_apply
    xor eax, eax
.Lco_ret:
    pop rbx
    ret
END zp_surface_commit

# void zp_surface_apply(Surface *s, SurfaceState *src)
#   rbx Surface   rsp: the whole buffer (Rect)
FUNC zp_surface_apply
    push rbx
    sub rsp, 16
    mov rbx, rdi
    mov rdx, rsi
    lea rsi, [rdi + {S_CURRENT}]
    call zp_state_merge
    cmp dword ptr [rbx + {S_CURRENT} + {SS_ATTACHED}], 0
    je .Lap_damage
    mov dword ptr [rbx + {S_CURRENT} + {SS_ATTACHED}], 0
    mov rax, qword ptr [rbx + {SC_BUFFER}]
    xor ecx, ecx
    test rax, rax
    jz .Lap_mapped
    mov ecx, dword ptr [rax + {B_WIDTH}]
    mov dword ptr [rbx + {S_WIDTH}], ecx
    mov ecx, dword ptr [rax + {B_HEIGHT}]
    mov dword ptr [rbx + {S_HEIGHT}], ecx
    mov ecx, dword ptr [rax + {B_FORMAT}]
    mov dword ptr [rbx + {S_FORMAT}], ecx
    mov ecx, 1
.Lap_mapped:
    mov dword ptr [rbx + {S_MAPPED}], ecx

.Lap_damage:
    mov eax, dword ptr [rbx + {S_WIDTH}]
    mov ecx, dword ptr [rbx + {S_HEIGHT}]
    mov qword ptr [rsp], 0
    mov dword ptr [rsp + 8], eax
    mov dword ptr [rsp + 12], ecx
    # surface damage: same coordinates if scale is 1 and there is no viewport, otherwise the whole thing.
    lea rdx, [rbx + {S_CURRENT} + {SS_SURFACE_DAMAGE}]
    mov eax, dword ptr [rdx + 8]    # filled if x2 > x1; an empty one is always 0,0,0,0
    cmp eax, dword ptr [rdx]
    je .Lap_clip
    mov ecx, dword ptr [rbx + {S_CURRENT} + {SS_VIEW_SRC} + 8]
    and ecx, dword ptr [rbx + {S_CURRENT} + {SS_VIEW_DST}]
    cmp ecx, -1
    jne .Lap_all
    cmp dword ptr [rbx + {S_CURRENT} + {SS_SCALE}], 1
    je .Lap_union
.Lap_all:
    mov rdx, rsp
.Lap_union:
    lea rdi, [rbx + {SC_DAMAGE}]
    mov rsi, rdi
    call zp_rect_union
.Lap_clip:
    # damage from an old, larger buffer that was never drawn is clipped too.
    lea rdi, [rbx + {SC_DAMAGE}]
    mov rsi, rdi
    mov rdx, rsp
    call zp_rect_intersect
    vpxor xmm0, xmm0, xmm0
    vmovdqu xmmword ptr [rbx + {S_CURRENT} + {SS_SURFACE_DAMAGE}], xmm0
    mov rax, qword ptr [rbx + {S_CLIENT}]
    mov rax, qword ptr [rax + {C_CORE}]
    mov dword ptr [rax + {CORE_DIRTY}], 1
    cmp qword ptr [rbx + {S_LINKS}], 0
    je .Lap_ret
    mov rdi, rbx
    call {tree_applied}
.Lap_ret:
    add rsp, 16
    pop rbx
    ret
END zp_surface_apply

# void zp_state_merge(Surface *s, SurfaceState *dst, SurfaceState *src)
#   rbx Surface   r12 dst   r13 src
FUNC zp_state_merge
    push rbx
    push r12
    push r13
    mov rbx, rdi
    mov r12, rsi
    mov r13, rdx

    cmp dword ptr [r13 + {SS_ATTACHED}], 0
    je .Lme_damage
    mov dword ptr [r13 + {SS_ATTACHED}], 0
    mov dword ptr [r12 + {SS_ATTACHED}], 1
    mov rdi, qword ptr [r12 + {SS_BUFFER}]
    mov rax, qword ptr [r13 + {SS_BUFFER}]
    mov qword ptr [r12 + {SS_BUFFER}], rax      # sahiplik tasinir
    mov qword ptr [r13 + {SS_BUFFER}], 0
    test rdi, rdi
    jz .Lme_damage
    call zp_buffer_release                      # a new one replaced it before it was drawn

.Lme_damage:
    lea rdi, [r12 + {SS_DAMAGE}]
    mov rsi, rdi
    lea rdx, [r13 + {SS_DAMAGE}]
    call zp_rect_union
    lea rdi, [r12 + {SS_SURFACE_DAMAGE}]
    mov rsi, rdi
    lea rdx, [r13 + {SS_SURFACE_DAMAGE}]
    call zp_rect_union
    vpxor xmm0, xmm0, xmm0
    vmovdqu xmmword ptr [r13 + {SS_DAMAGE}], xmm0
    vmovdqu xmmword ptr [r13 + {SS_SURFACE_DAMAGE}], xmm0

    # if the accumulated damage is at the old scale, it is meaningless: treat the whole thing as changed.
    vmovdqu xmm0, xmmword ptr [r13 + {SS_VIEW_SRC}]
    mov rax, qword ptr [r13 + {SS_VIEW_DST}]
    mov ecx, dword ptr [r13 + {SS_SCALE}]
    vpxor xmm1, xmm0, xmmword ptr [r12 + {SS_VIEW_SRC}]
    xor edx, edx
    vptest xmm1, xmm1
    setnz dl
    cmp rax, qword ptr [r12 + {SS_VIEW_DST}]
    setne sil
    or dl, sil
    cmp ecx, dword ptr [r12 + {SS_SCALE}]
    setne sil
    or dl, sil
    vmovdqu xmmword ptr [r12 + {SS_VIEW_SRC}], xmm0
    mov qword ptr [r12 + {SS_VIEW_DST}], rax
    mov dword ptr [r12 + {SS_SCALE}], ecx
    test dl, dl
    jz .Lme_transform
    mov eax, dword ptr [r12 + {SS_SURFACE_DAMAGE} + 8]
    cmp eax, dword ptr [r12 + {SS_SURFACE_DAMAGE}]
    je .Lme_transform
    mov qword ptr [r12 + {SS_DAMAGE}], 0
    mov dword ptr [r12 + {SS_DAMAGE} + 8], 0x7fffffff
    mov dword ptr [r12 + {SS_DAMAGE} + 12], 0x7fffffff
.Lme_transform:
    mov eax, dword ptr [r13 + {SS_TRANSFORM}]
    mov dword ptr [r12 + {SS_TRANSFORM}], eax

    mov rsi, qword ptr [r13 + {SS_INPUT}]
    lea rdi, [r12 + {SS_INPUT}]
    cmp rsi, qword ptr [rdi]
    je .Lme_frames
    call {region_assign}

    # append the frame callbacks to the end of the target.
.Lme_frames:
    mov eax, dword ptr [r13 + {SS_N_FRAMES}]
    test eax, eax
    jz .Lme_ret
    add eax, dword ptr [r12 + {SS_N_FRAMES}]
    cmp eax, {MAX_FRAMES}
    jbe .Lme_append
    mov rdi, rbx                    # no room: fire the old ones that are not shown
    mov rsi, r12
    mov edx, dword ptr [rbx + {S_LAST_TIME}]
    call .Lfire_frames
.Lme_append:
    mov eax, dword ptr [r12 + {SS_N_FRAMES}]
    mov ecx, dword ptr [r13 + {SS_N_FRAMES}]
    lea rdi, [r12 + rax*4 + {SS_FRAMES}]
    lea rsi, [r13 + {SS_FRAMES}]
    add eax, ecx
    mov dword ptr [r12 + {SS_N_FRAMES}], eax
    mov dword ptr [r13 + {SS_N_FRAMES}], 0
    rep movsd
.Lme_ret:
    pop r13
    pop r12
    pop rbx
    ret
END zp_state_merge

# i32 zp_view_size(const SurfaceState *st, i32 buf_w, i32 buf_h, i32 out[2])
#   source 24.8, in buffer / scale coordinates. 64 bit so it doesn't overflow.
FUNC zp_view_size
    mov r11, rdx
    test dword ptr [rdi + {SS_TRANSFORM}], 1    # 90 and 270 degrees: width and height swap
    jz .Lvs_scale
    mov r11d, esi
    mov esi, edx
.Lvs_scale:
    movsxd r8, dword ptr [rdi + {SS_SCALE}]
    movsxd rsi, esi
    movsxd r11, r11d
    movsxd r9, dword ptr [rdi + {SS_VIEW_SRC} + 8]
    cmp r9, -1
    je .Lvs_whole
    movsxd r10, dword ptr [rdi + {SS_VIEW_SRC} + 12]
    # (x + w) * scale <= buffer_w * 256
    movsxd rax, dword ptr [rdi + {SS_VIEW_SRC}]
    add rax, r9
    imul rax, r8
    shl rsi, 8
    cmp rax, rsi
    jg .Lvs_outside
    movsxd rax, dword ptr [rdi + {SS_VIEW_SRC} + 4]
    add rax, r10
    imul rax, r8
    shl r11, 8
    cmp rax, r11
    jg .Lvs_outside
    cmp dword ptr [rdi + {SS_VIEW_DST}], -1
    jne .Lvs_dst
    mov eax, r9d
    or eax, r10d
    test al, al
    jnz .Lvs_fraction
    shr r9d, 8
    shr r10d, 8
    mov dword ptr [rcx], r9d
    mov dword ptr [rcx + 4], r10d
    xor eax, eax
    ret
.Lvs_whole:
    cmp dword ptr [rdi + {SS_VIEW_DST}], -1
    jne .Lvs_dst
    mov eax, esi
    cdq
    idiv r8d
    mov dword ptr [rcx], eax
    mov eax, r11d
    cdq
    idiv r8d
    mov dword ptr [rcx + 4], eax
    xor eax, eax
    ret
.Lvs_dst:
    mov rax, qword ptr [rdi + {SS_VIEW_DST}]
    mov qword ptr [rcx], rax
    xor eax, eax
    ret
.Lvs_fraction:
    mov eax, 1                      # bad_size
    ret
.Lvs_outside:
    mov eax, 2                      # out_of_buffer
    ret
END zp_view_size

# void zp_surface_frame_done(Surface *s, u32 time_ms)
FUNC zp_surface_frame_done
    mov edx, esi
    mov dword ptr [rdi + {S_LAST_TIME}], esi
    lea rsi, [rdi + {S_CURRENT}]
# (Surface *rdi, SurfaceState *rsi, u32 time edx)
.Lfire_frames:
    push rbx
    push r12
    push r13
    push r14
    sub rsp, 24                     # Arg
    mov rbx, rdi
    mov r14, rsi
    mov edx, edx
    mov qword ptr [rsp], rdx
    mov qword ptr [rsp + 8], 0
    mov r13d, dword ptr [r14 + {SS_N_FRAMES}]
    mov dword ptr [r14 + {SS_N_FRAMES}], 0
    xor r12d, r12d
.Lfd_next:
    cmp r12d, r13d
    jae .Lfd_ret
    mov rdi, qword ptr [rbx + {S_CLIENT}]
    mov esi, dword ptr [r14 + r12*4 + {SS_FRAMES}]
    mov edx, {EV_CALLBACK_DONE}
    lea rcx, [rip + .Lsig_u]
    mov r8, rsp
    call zp_event
    mov rdi, qword ptr [rbx + {S_CLIENT}]
    mov esi, dword ptr [r14 + r12*4 + {SS_FRAMES}]
    call zp_object_remove
    inc r12d
    jmp .Lfd_next
.Lfd_ret:
    add rsp, 24
    pop r14
    pop r13
    pop r12
    pop rbx
    ret
END zp_surface_frame_done

# wl_buffer.destroy: surfaces may keep holding it.
FUNC zp_buffer_destroy
    sub rsp, 8
    call zp_object_get              # the server may have given the id
    mov rdi, qword ptr [rax + {O_DATA}]
    mov dword ptr [rdi + {B_ID}], 0
    call zp_buffer_unref
    add rsp, 8
    xor eax, eax
    ret
END zp_buffer_destroy

# void zp_buffer_release(Buffer *b): ends one use. the same buffer may be committed again
# or be on another surface; the client is told only by the last one.
# it may be committed again or be on another surface; the client is told only by the last one.
FUNC zp_buffer_release
    push rbx
    mov rbx, rdi
    dec dword ptr [rbx + {B_USES}]
    jnz .Lre_unref
    mov esi, dword ptr [rbx + {B_ID}]
    test esi, esi
    jz .Lre_unref
    mov rdi, qword ptr [rbx + {B_CLIENT}]
    mov edx, {EV_BUFFER_RELEASE}
    lea rcx, [rip + .Lsig_empty]
    xor r8d, r8d
    call zp_event
.Lre_unref:
    mov rdi, rbx
    pop rbx
    jmp zp_buffer_unref
END zp_buffer_release

# void zp_buffer_unref(Buffer *b)
FUNC zp_buffer_unref
    dec dword ptr [rdi + {B_REFS}]
    jz .Lun_free
    ret
.Lun_free:
    jmp {buffer_free}
END zp_buffer_unref

.section .rodata
.Lsig_empty:
    .asciz ""
.Lmsg_new_id:
    .asciz "invalid new id"
.Lmsg_frames:
    .asciz "too many frame callbacks"
.Lmsg_scale:
    .asciz "scale must be positive"
.Lmsg_transform:
    .asciz "unknown transform"
.text

# Tek karenin Vulkan komut kaydi.
#
# vulkan structures are built in a work area on the stack. the area is zeroed first;
# only non-zero fields except sType are written. struct offsets come from ash types;
# that they fit the area is checked at compile time in mod.rs.

.set R_BARRIER, 0                   # VkImageMemoryBarrier2
.set R_DEP, 96                      # VkDependencyInfo
.set R_ATT, 160                     # VkRenderingAttachmentInfo
.set R_REN, 232                     # VkRenderingInfo
.set R_COPY, 304                    # VkCopyBufferToImageInfo2
.set R_WRITE, 352                   # VkWriteDescriptorSet
.set R_IMG, 416                     # VkDescriptorImageInfo
.set R_VIEWPORT, 440                # VkViewport
.set R_SCISSOR, 464                 # VkRect2D
.set R_BEGIN, 480                   # VkCommandBufferBeginInfo
.set R_SIZE, 512
.set R_PIPELINE, 512                # en son baglanan pipeline
.set R_FRAME, 536                   # + 6 push + donus adresi = 16'nin kati

.text

# local routine. records the barrier that changes the image layout.
#   rsi image   edi old layout   eax new layout
#   rdx/rcx previous stage/access   r8/r9 next stage/access
.p2align 4
.Lrec_barrier:
    sub rsp, 8
    mov dword ptr [rbp + R_BARRIER + {IB_OLD}], edi
    mov dword ptr [rbp + R_BARRIER + {IB_NEW}], eax
    mov qword ptr [rbp + R_BARRIER + {IB_IMAGE}], rsi
    mov qword ptr [rbp + R_BARRIER + {IB_SRC_STAGE}], rdx
    mov qword ptr [rbp + R_BARRIER + {IB_SRC_ACCESS}], rcx
    mov qword ptr [rbp + R_BARRIER + {IB_DST_STAGE}], r8
    mov qword ptr [rbp + R_BARRIER + {IB_DST_ACCESS}], r9
    mov rdi, r13
    lea rsi, [rbp + R_DEP]
    call qword ptr [r12 + {VF_BARRIER}]
    add rsp, 8
    ret

# i32 zp_record_frame(const FrameCtx *ctx)
#   rbx ctx   r12 VkFns   r13 cmd   r14 walked array   r15d remaining   rbp work area
FUNC zp_record_frame
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    sub rsp, R_FRAME
    mov rbx, rdi
    mov rbp, rsp
    mov r12, qword ptr [rbx + {FC_FNS}]
    mov r13, qword ptr [rbx + {FC_CMD}]

    vxorps ymm0, ymm0, ymm0
    xor eax, eax
.Lrec_zero:
    vmovups ymmword ptr [rbp + rax], ymm0
    add eax, 32
    cmp eax, R_SIZE
    jb .Lrec_zero
    vzeroupper
    mov qword ptr [rbp + R_PIPELINE], 0

    # unchanged fields
    mov dword ptr [rbp + R_BARRIER], {ST_IMAGE_BARRIER}
    mov dword ptr [rbp + R_BARRIER + {IB_SRC_QF}], -1
    mov dword ptr [rbp + R_BARRIER + {IB_DST_QF}], -1
    mov dword ptr [rbp + R_BARRIER + {IB_RANGE} + {SR_ASPECT}], {ASPECT_COLOR}
    mov dword ptr [rbp + R_BARRIER + {IB_RANGE} + {SR_LEVELS}], 1
    mov dword ptr [rbp + R_BARRIER + {IB_RANGE} + {SR_LAYERS}], 1
    mov dword ptr [rbp + R_DEP], {ST_DEPENDENCY}
    mov dword ptr [rbp + R_DEP + {DI_IMAGE_COUNT}], 1
    lea rax, [rbp + R_BARRIER]
    mov qword ptr [rbp + R_DEP + {DI_IMAGES}], rax

    mov dword ptr [rbp + R_BEGIN], {ST_BEGIN}
    mov dword ptr [rbp + R_BEGIN + {BI_FLAGS}], {ONE_TIME_SUBMIT}
    mov rdi, r13
    lea rsi, [rbp + R_BEGIN]
    call qword ptr [r12 + {VF_BEGIN}]
    test eax, eax
    jnz .Lrec_ret

    # uploads: staging buffer -> texture
    mov dword ptr [rbp + R_COPY], {ST_COPY}
    mov dword ptr [rbp + R_COPY + {CB_LAYOUT}], {LAYOUT_TRANSFER_DST}
    mov dword ptr [rbp + R_COPY + {CB_COUNT}], 1
    mov r14, qword ptr [rbx + {FC_UPLOADS}]
    mov r15d, dword ptr [rbx + {FC_N_UPLOADS}]
.Lrec_upload:
    test r15d, r15d
    jz .Lrec_acquire
    # wait for the previous frame's read; the new image has no old content.
    mov rsi, qword ptr [r14 + {UP_IMAGE}]
    mov edi, {LAYOUT_SHADER_READ}
    xor eax, eax                    # VK_IMAGE_LAYOUT_UNDEFINED
    cmp dword ptr [r14 + {UP_FIRST_USE}], 0
    cmovne edi, eax
    mov eax, {LAYOUT_TRANSFER_DST}
    movabs rdx, {STAGE_FRAGMENT}
    xor ecx, ecx
    movabs r8, {STAGE_COPY}
    movabs r9, {ACCESS_TRANSFER_WRITE}
    call .Lrec_barrier

    mov rax, qword ptr [r14 + {UP_STAGING}]
    mov qword ptr [rbp + R_COPY + {CB_BUFFER}], rax
    mov rax, qword ptr [r14 + {UP_IMAGE}]
    mov qword ptr [rbp + R_COPY + {CB_IMAGE}], rax
    lea rax, [r14 + {UP_REGION}]
    mov qword ptr [rbp + R_COPY + {CB_REGIONS}], rax
    mov rdi, r13
    lea rsi, [rbp + R_COPY]
    call qword ptr [r12 + {VF_COPY}]

    mov rsi, qword ptr [r14 + {UP_IMAGE}]
    mov edi, {LAYOUT_TRANSFER_DST}
    mov eax, {LAYOUT_SHADER_READ}
    movabs rdx, {STAGE_COPY}
    movabs rcx, {ACCESS_TRANSFER_WRITE}
    movabs r8, {STAGE_FRAGMENT}
    movabs r9, {ACCESS_SAMPLED_READ}
    call .Lrec_barrier
    add r14, {UP_SIZE}
    dec r15d
    jmp .Lrec_upload

.Lrec_acquire:
    # take the clients' images: content is kept; the writer is done.
    mov eax, dword ptr [rbx + {FC_FOREIGN_FAMILY}]
    mov dword ptr [rbp + R_BARRIER + {IB_SRC_QF}], eax
    mov eax, dword ptr [rbx + {FC_QUEUE_FAMILY}]
    mov dword ptr [rbp + R_BARRIER + {IB_DST_QF}], eax
    mov r14, qword ptr [rbx + {FC_FOREIGN}]
    mov r15d, dword ptr [rbx + {FC_N_FOREIGN}]
.Lrec_acquire_next:
    test r15d, r15d
    jz .Lrec_target
    mov rsi, qword ptr [r14]
    mov edi, {LAYOUT_GENERAL}
    mov eax, {LAYOUT_SHADER_READ}
    xor edx, edx
    xor ecx, ecx
    movabs r8, {STAGE_FRAGMENT}
    movabs r9, {ACCESS_SAMPLED_READ}
    call .Lrec_barrier
    add r14, 8
    dec r15d
    jmp .Lrec_acquire_next

.Lrec_target:
    mov dword ptr [rbp + R_BARRIER + {IB_SRC_QF}], -1
    mov dword ptr [rbp + R_BARRIER + {IB_DST_QF}], -1
    # old content is either dropped or continues from the layout the previous frame left.
    # the previous stage is the same as the one the swapchain waits for.
    mov rsi, qword ptr [rbx + {FC_IMAGE}]
    xor edi, edi
    cmp dword ptr [rbx + {FC_LOAD}], 0
    cmovne edi, dword ptr [rbx + {FC_FINAL_LAYOUT}]
    mov eax, {LAYOUT_COLOR}
    movabs rdx, {STAGE_COLOR_OUTPUT}
    xor ecx, ecx
    mov r8, rdx
    movabs r9, {ACCESS_COLOR}
    call .Lrec_barrier

    mov dword ptr [rbp + R_ATT], {ST_ATTACHMENT}
    mov rax, qword ptr [rbx + {FC_VIEW}]
    mov qword ptr [rbp + R_ATT + {RA_VIEW}], rax
    mov dword ptr [rbp + R_ATT + {RA_LAYOUT}], {LAYOUT_COLOR}
    mov eax, {LOAD_CLEAR}
    mov ecx, {LOAD_LOAD}
    cmp dword ptr [rbx + {FC_LOAD}], 0
    cmovne eax, ecx
    mov dword ptr [rbp + R_ATT + {RA_LOAD}], eax
    mov dword ptr [rbp + R_ATT + {RA_STORE}], {STORE_STORE}
    vmovups xmm0, xmmword ptr [rbx + {FC_CLEAR}]
    vmovups xmmword ptr [rbp + R_ATT + {RA_CLEAR}], xmm0

    mov rax, qword ptr [rbx + {FC_WIDTH}]       # width and height together
    mov dword ptr [rbp + R_REN], {ST_RENDERING}
    mov dword ptr [rbp + R_REN + {RI_LAYERS}], 1
    mov dword ptr [rbp + R_REN + {RI_COLOR_COUNT}], 1
    lea rcx, [rbp + R_ATT]
    mov qword ptr [rbp + R_REN + {RI_COLORS}], rcx
    vmovq xmm0, rax
    vcvtdq2ps xmm0, xmm0
    vmovlps qword ptr [rbp + R_VIEWPORT + 8], xmm0  # width, height
    mov dword ptr [rbp + R_VIEWPORT + 20], 0x3f800000   # maxDepth = 1.0
    # rect (x1 y1 x2 y2) -> VkRect2D (x y w h)
    vmovdqu xmm0, xmmword ptr [rbx + {FC_SCISSOR}]
    vpslldq xmm1, xmm0, 8
    vpsubd xmm0, xmm0, xmm1
    vmovdqu xmmword ptr [rbp + R_SCISSOR], xmm0
    vmovdqu xmmword ptr [rbp + R_REN + {RI_AREA}], xmm0

    mov rdi, r13
    lea rsi, [rbp + R_REN]
    call qword ptr [r12 + {VF_BEGIN_RENDERING}]
    mov rdi, r13
    xor esi, esi
    mov edx, 1
    lea rcx, [rbp + R_VIEWPORT]
    call qword ptr [r12 + {VF_SET_VIEWPORT}]
    mov rdi, r13
    xor esi, esi
    mov edx, 1
    lea rcx, [rbp + R_SCISSOR]
    call qword ptr [r12 + {VF_SET_SCISSOR}]

    # rectangles, bottom to top
    mov dword ptr [rbp + R_WRITE], {ST_WRITE}
    mov dword ptr [rbp + R_WRITE + {WD_COUNT}], 1
    mov dword ptr [rbp + R_WRITE + {WD_TYPE}], {DESC_COMBINED}
    lea rax, [rbp + R_IMG]
    mov qword ptr [rbp + R_WRITE + {WD_IMAGES}], rax
    mov dword ptr [rbp + R_IMG + {II_LAYOUT}], {LAYOUT_SHADER_READ}
    mov r14, qword ptr [rbx + {FC_DRAWS}]
    mov r15d, dword ptr [rbx + {FC_N_DRAWS}]
.Lrec_draw:
    test r15d, r15d
    jz .Lrec_finish
    mov eax, dword ptr [r14 + {DR_PIPE}]
    mov rdx, qword ptr [rbx + rax*8 + {FC_PIPES}]
    cmp rdx, qword ptr [rbp + R_PIPELINE]
    je .Lrec_bound
    mov qword ptr [rbp + R_PIPELINE], rdx
    mov rdi, r13
    xor esi, esi                    # VK_PIPELINE_BIND_POINT_GRAPHICS
    call qword ptr [r12 + {VF_BIND_PIPELINE}]
.Lrec_bound:
    mov ecx, dword ptr [r14 + {DR_PIPE}]
    test ecx, ecx
    jz .Lrec_push                   # flat color: no texture
    mov rax, qword ptr [r14 + {DR_VIEW}]
    mov qword ptr [rbp + R_IMG + {II_VIEW}], rax
    mov rdi, r13
    xor esi, esi
    mov rdx, qword ptr [rbx + rcx*8 + {FC_LAYOUTS}]
    xor ecx, ecx
    mov r8d, 1
    lea r9, [rbp + R_WRITE]
    call qword ptr [r12 + {VF_PUSH_DESCRIPTOR}]
.Lrec_push:
    mov rdi, r13
    mov eax, dword ptr [r14 + {DR_PIPE}]
    mov rsi, qword ptr [rbx + rax*8 + {FC_LAYOUTS}]
    mov edx, {PUSH_STAGES}
    xor ecx, ecx
    mov r8d, {PUSH_SIZE}
    lea r9, [r14 + {DR_PUSH}]
    call qword ptr [r12 + {VF_PUSH_CONSTANTS}]
    mov rdi, r13
    mov esi, 4
    mov edx, 1
    xor ecx, ecx
    xor r8d, r8d
    call qword ptr [r12 + {VF_DRAW}]
    add r14, {DR_SIZE}
    dec r15d
    jmp .Lrec_draw

.Lrec_finish:
    mov rdi, r13
    call qword ptr [r12 + {VF_END_RENDERING}]
    # if it will be read back, keep the copy; at present the semaphore covers the rest.
    mov rsi, qword ptr [rbx + {FC_IMAGE}]
    mov edi, {LAYOUT_COLOR}
    mov eax, dword ptr [rbx + {FC_FINAL_LAYOUT}]
    movabs rdx, {STAGE_COLOR_OUTPUT}
    movabs rcx, {ACCESS_COLOR_WRITE}
    xor r8d, r8d
    xor r9d, r9d
    cmp eax, {LAYOUT_TRANSFER_SRC}
    jne .Lrec_last_barrier
    movabs r8, {STAGE_COPY}
    movabs r9, {ACCESS_TRANSFER_READ}
.Lrec_last_barrier:
    call .Lrec_barrier

    # give the images back to the clients.
    mov eax, dword ptr [rbx + {FC_QUEUE_FAMILY}]
    mov dword ptr [rbp + R_BARRIER + {IB_SRC_QF}], eax
    mov eax, dword ptr [rbx + {FC_FOREIGN_FAMILY}]
    mov dword ptr [rbp + R_BARRIER + {IB_DST_QF}], eax
    mov r14, qword ptr [rbx + {FC_FOREIGN}]
    mov r15d, dword ptr [rbx + {FC_N_FOREIGN}]
.Lrec_release_next:
    test r15d, r15d
    jz .Lrec_end
    mov rsi, qword ptr [r14]
    mov edi, {LAYOUT_SHADER_READ}
    mov eax, {LAYOUT_GENERAL}
    movabs rdx, {STAGE_FRAGMENT}
    xor ecx, ecx
    xor r8d, r8d
    xor r9d, r9d
    call .Lrec_barrier
    add r14, 8
    dec r15d
    jmp .Lrec_release_next
.Lrec_end:
    mov rdi, r13
    call qword ptr [r12 + {VF_END}]
.Lrec_ret:
    add rsp, R_FRAME
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
END zp_record_frame

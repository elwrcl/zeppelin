# shared macros. all .s files are joined into one global_asm.

.macro FUNC name
    .p2align 4
    .globl \name
    .type \name, @function
\name:
.endm

.macro END name
    .size \name, . - \name
.endm

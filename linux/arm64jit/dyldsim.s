// arm64 routines libarm64jit places in dyld_sim's __TEXT padding (dyldsim.cpp's kTrieFind, kPatchLoop and kCodeSection hold
// the words; a .word 0 is filled in there). To change one:
// clang --target=aarch64-linux-gnu -c dyldsim.s && llvm-objdump -d dyldsim.o, and copy them.

// GenericTrie::find(CString name, bool skipUnderscore): x0 {trie, size}, x1 name, x2 length, w3 bit 0, x8 result
// {ptr, size, bool found}. x4 trie, x5 size, x17 size - 1, x10 index, x14/x15 name left on this edge, w0 edge matched
trie_find:
    ldp  x4, x5, [x0]
    cbz  x5, fail
    mov  x10, #0
    and  w7, w3, #1
    sub  x17, x5, #1
    mov  x16, #0x0101010101010101
node:
    ldrb w11, [x4, x10]
    and  x9, x11, #0x7f
    tbz  w11, #7, 2f
    mov  x12, #7
1:  cmp  x10, x17
    b.eq fail
    add  x10, x10, #1
    ldrb w11, [x4, x10]
    and  x3, x11, #0x7f
    lsl  x3, x3, x12
    orr  x9, x9, x3
    tbz  w11, #7, 2f
    cmp  x12, #0x38
    add  x12, x12, #7
    b.ls 1b
    b    fail
2:  sub  x12, x17, x10
    cbnz x2, 3f
    cbnz x9, found
3:  cmp  x9, x12
    b.hi fail
    add  x10, x10, x9
    add  x10, x10, #1
    cmp  x10, x5
    b.hs fail
    ldrb w13, [x4, x10]
    cbz  w13, fail
    add  x10, x10, #1
child:
    cmp  x10, x5
    b.hs fail
    ldrb w11, [x4, x10]
    mov  x14, x1
    mov  x15, x2
    mov  w0, #1
    cbz  w11, empty
    tbnz w7, #0, underscore
words:
    sub  x12, x5, x10
    cmp  x12, #8
    ccmp x15, #8, #0, hs
    b.lo bytes
    ldr  x11, [x4, x10]
    ldr  x12, [x14]
    eor  x11, x11, x12
    cbnz x11, differ
    add  x10, x10, #8
    add  x14, x14, #8
    sub  x15, x15, #8
    cmp  x10, x5
    b.hs fail
    ldrb w11, [x4, x10]
    cbnz w11, words
    b    edge
differ:
    rbit x11, x11
    clz  x11, x11
    lsr  x11, x11, #3
    add  x10, x10, x11
    add  x14, x14, x11
    sub  x15, x15, x11
    ldrb w11, [x4, x10]
    cbz  w11, edge
    b    skip
bytes:
    cbz  x15, skip
    ldrb w12, [x14]
    cmp  w11, w12
    b.ne skip
    add  x14, x14, #1
    sub  x15, x15, #1
next:
    add  x10, x10, #1
    cmp  x10, x5
    b.hs fail
    ldrb w11, [x4, x10]
    cbnz w11, words
    b    edge
underscore:
    cmp  w11, #0x5f
    b.eq next
skip:
    mov  w0, #0
4:  sub  x12, x5, x10
    cmp  x12, #8
    b.lo 5f
    ldr  x11, [x4, x10]
    sub  x12, x11, x16
    bic  x12, x12, x11
    ands x12, x12, #0x8080808080808080
    b.ne 6f
    add  x10, x10, #8
    b    4b
5:  cbz  x12, fail
    ldrb w11, [x4, x10]
    cbz  w11, edge
    add  x10, x10, #1
    sub  x12, x12, #1
    b    5b
6:  rbit x12, x12
    clz  x12, x12
    add  x10, x10, x12, lsr #3
    b    edge
empty:
    eor  w0, w7, #1
edge:
    add  x10, x10, #1
    cmp  x10, x5
    b.eq fail
    ldrb w11, [x4, x10]
    and  x9, x11, #0x7f
    tbz  w11, #7, 8f
    mov  x12, #7
7:  cmp  x10, x17
    b.eq fail
    add  x10, x10, #1
    ldrb w11, [x4, x10]
    and  x3, x11, #0x7f
    lsl  x3, x3, x12
    orr  x9, x9, x3
    tbz  w11, #7, 8f
    cmp  x12, #0x38
    add  x12, x12, #7
    b.ls 7b
    b    fail
8:  cbz  x9, fail
    cmp  x9, x5
    b.hs fail
    cbnz w0, down
    add  x10, x10, #1
    sub  w13, w13, #1
    cbnz w13, child
    b    fail
down:
    mov  x1, x14
    mov  x2, x15
    mov  x10, x9
    mov  w7, #0
    b    node
found:
    add  x10, x10, #1
    add  x10, x4, x10
    cmn  x9, #1
    csel x9, x12, x9, eq
    stp  x10, x9, [x8]
    mov  w9, #1
    strb w9, [x8, #0x10]
    ret
fail:
    strb wzr, [x8]
    strb wzr, [x8, #0x10]
    ret

// Loader::applyFixupsCheckCachePatching's loop over all loaded libraries, from its "ldr x0, [cursor], #8": on to the next one that
// replaces a cached library (bit 22 of its flags); applyCachePatchesTo returns at once for the others. A loader that is not a
// JustInTimeLoader ('l4yd') is dyld's to check. The two empty words are the loop's own, whose registers differ between builds.
patch_loop:
    mov  w9, #0x7964
    movk w9, #0x6c34, lsl #16
1:  .word 0                     // ldr x0, [cursor], #8
    ldr  w8, [x0]
    ldr  w10, [x0, #0x28]
    eor  w8, w8, w9
    and  w10, w10, #0x400000
    orr  w8, w8, w10
    cbnz w8, 2f
    .word 0                     // subs left, left, #8
    b.ne 1b
    .word 0                     // b: behind the loop
2:  .word 0                     // b: back into the loop, x0 the loader

// bool mach_o::Header::addressInCodeSection(uint64_t a): x0 {header, its size}, x1 a. The flags of the first section that holds it. Anything
// but well-formed 64-bit load commands up to there goes to dyld's own code, from the start
code_section:
    ldp  x2, x3, [x0]
    cmp  x3, #0x20
    b.lo 6f
    ldr  w4, [x2]
    mov  w5, #0xfacf
    movk w5, #0xfeed, lsl #16
    cmp  w4, w5
    b.ne 6f
    ldr  w4, [x2, #0x10]
    add  x3, x2, x3
    add  x2, x2, #0x20
1:  cbz  w4, 5f
    add  x5, x2, #8
    cmp  x5, x3
    b.hs 6f
    ldp  w5, w6, [x2]           // cmd, cmdsize
    tst  w6, #3
    ccmp w6, #8, #0, eq
    b.lo 6f
    add  x7, x2, x6
    cmp  x7, x3
    b.hi 6f
    cmp  w5, #1                 // LC_SEGMENT
    b.eq 6f
    cmp  w5, #0x19              // LC_SEGMENT_64
    b.ne 3f
    cmp  x6, #0x48
    b.lo 6f
    ldr  w9, [x2, #0x40]        // nsects
    mov  w8, #0x50
    umull x9, w9, w8
    add  x9, x9, #0x48
    cmp  x9, x6
    b.ne 6f
    ldr  w8, [x2, #0x2c]        // the high halves of fileoff and filesize
    ldr  w9, [x2, #0x34]
    orr  w8, w8, w9
    cbnz w8, 6f
    add  x2, x2, #0x48
2:  cmp  x2, x7
    b.hs 3f
    ldp  x8, x9, [x2, #0x20]    // addr, size
    add  x9, x9, x8
    cmp  x1, x8
    ccmp x1, x9, #2, hs
    add  x2, x2, #0x50
    b.hs 2b
    ldur w8, [x2, #-0x10]       // flags
    mov  w9, #0x400
    movk w9, #0x8000, lsl #16
    tst  w8, w9
    cset w0, ne
    ret
3:  mov  x2, x7
    sub  w4, w4, #1
    b    1b
5:  mov  w0, #0
    ret
6:  sub  sp, sp, #0x70
    .word 0                     // b: its second instruction

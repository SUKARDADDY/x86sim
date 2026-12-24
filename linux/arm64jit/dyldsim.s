// arm64 routines libarm64jit places in dyld_sim's __TEXT padding (dyldsim.cpp's kTrieFind, kStrlen, kStrnlen, kMemcmp hold
// the words). To change one: clang --target=aarch64-linux-gnu -c dyldsim.s && llvm-objdump -d dyldsim.o, and copy them.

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

// strlen: x0 string. Aligned words only, so no read crosses into a page the string does not touch
strlen:
    and  x8, x0, #~7
    lsl  x11, x0, #3
    mov  x10, #-1
    mov  x12, #0x0101010101010101
    ldr  x9, [x8]
    lsl  x10, x10, x11
    orn  x9, x9, x10
1:  sub  x10, x9, x12
    bic  x10, x10, x9
    ands x10, x10, #0x8080808080808080
    b.ne 2f
    ldr  x9, [x8, #8]!
    b    1b
2:  rbit x10, x10
    clz  x10, x10
    add  x8, x8, x10, lsr #3
    sub  x0, x8, x0
    ret

// strnlen: x0 string, x1 limit
strnlen:
    cbz  x1, 4f
    adds x13, x0, x1
    csinv x13, x13, xzr, cc
    and  x8, x0, #~7
    lsl  x11, x0, #3
    mov  x10, #-1
    mov  x12, #0x0101010101010101
    ldr  x9, [x8]
    lsl  x10, x10, x11
    orn  x9, x9, x10
1:  sub  x10, x9, x12
    bic  x10, x10, x9
    ands x10, x10, #0x8080808080808080
    b.ne 2f
    add  x8, x8, #8
    cmp  x8, x13
    b.hs 3f
    ldr  x9, [x8]
    b    1b
2:  rbit x10, x10
    clz  x10, x10
    add  x8, x8, x10, lsr #3
    sub  x0, x8, x0
    cmp  x0, x1
    csel x0, x0, x1, lo
    ret
3:  mov  x0, x1
    ret
4:  mov  x0, #0
    ret

// memcmp: x0, x1, x2 length; the difference of the first bytes that differ, as Apple's
memcmp:
1:  cmp  x2, #8
    b.lo 3f
    ldr  x8, [x0], #8
    ldr  x9, [x1], #8
    cmp  x8, x9
    b.ne 2f
    sub  x2, x2, #8
    b    1b
2:  eor  x10, x8, x9
    rbit x10, x10
    clz  x10, x10
    and  x10, x10, #0x38
    lsr  x8, x8, x10
    lsr  x9, x9, x10
    and  w8, w8, #0xff
    and  w9, w9, #0xff
    sub  w0, w8, w9
    ret
3:  cbz  x2, 4f
    ldrb w8, [x0], #1
    ldrb w9, [x1], #1
    sub  x2, x2, #1
    cmp  w8, w9
    b.eq 3b
    sub  w0, w8, w9
    ret
4:  mov  w0, #0
    ret

// bool mach_o::Header::addressInCodeSection(uint64_t address) const, without the blocks: the first section that holds the
// address, by the same rules (dyld's forEachLoadCommand and parse_segment_command<true> skip or end at the same commands).
// x0: Header {const mach_header*, size}, x1: address
address_in_code_section:
	ldp x9, x10, [x0]           // header, size
	mov w0, #0
	cmp x10, #0x1b
	b.ls 8f                     // dyld's own traps
	ldr w12, [x9]
	mov w13, #0xfacf
	movk w13, #0xfeed, lsl #16
	cmp w12, w13
	b.ne 8f                     // 32-bit: dyld's own
	ldr w11, [x9, #16]          // ncmds
	mov x12, #0x20              // offset of the command
1:	cbz w11, 9f
	sub w11, w11, #1
	add x13, x12, #8
	cmp x13, x10
	b.hs 9f
	add x14, x9, x12            // the command
	ldp w13, w15, [x14]         // cmd, cmdsize
	tst w15, #3
	b.ne 9f
	cmp w15, #7
	b.ls 9f
	add x12, x12, x15
	cmp x12, x10
	b.hi 9f
	cmp w13, #1
	b.eq 8f                     // LC_SEGMENT: dyld's own
	cmp w13, #0x19
	b.ne 1b
	cmp w15, #0x48
	b.lo 1b
	ldr w16, [x14, #0x40]       // nsects
	mov w17, #0x50
	umull x17, w16, w17
	add x17, x17, #0x48
	cmp x17, x15
	b.ne 1b
	ldr w17, [x14, #0x2c]       // fileoff, filesize: above 4 GB the command is skipped
	ldr w13, [x14, #0x34]
	orr w17, w17, w13
	cbnz w17, 1b
	add x14, x14, #0x48
2:	cbz w16, 1b
	sub w16, w16, #1
	ldp x13, x15, [x14, #0x20]  // address, size
	add x14, x14, #0x50
	cmp x13, x1
	b.hi 2b
	add x15, x13, x15
	cmp x1, x15
	b.hs 2b
	ldur w13, [x14, #-0x10]     // flags: S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS
	mov w15, #0x400
	movk w15, #0x8000, lsl #16
	tst w13, w15
	cset w0, ne
9:	ret
8:	sub sp, sp, #0x70           // the replaced first instruction, then on in the function (replace_function)

// void *_platform_memchr(const void *s, int c, size_t n): aligned 16-byte loads; after 256 bytes the rest -> native
	cbz x2, 4f
	dup v2.16b, w1
	and x8, x0, #~15
	ldr q0, [x8]
	cmeq v0.16b, v0.16b, v2.16b
	shrn v0.8b, v0.8h, #4
	fmov x9, d0
	lsl x10, x0, #2
	lsr x9, x9, x10
	lsl x9, x9, x10
	adds x11, x0, x2
	csinv x11, x11, xzr, cc
	mov x12, #16
	cbnz x9, 2f
1:	add x8, x8, #16
	cmp x8, x11
	b.hs 4f
	sub x12, x12, #1
	cbz x12, 3f
	ldr q0, [x8]
	cmeq v0.16b, v0.16b, v2.16b
	shrn v0.8b, v0.8h, #4
	fmov x9, d0
	cbz x9, 1b
2:	sub x10, x9, #1
	bic x10, x10, x9
	clz x10, x10
	add x8, x8, #16
	sub x0, x8, x10, lsr #2
	cmp x0, x11
	csel x0, x0, xzr, lo
	ret
3:	mov x0, x8
	sub x2, x11, x8
	svc #0
	ret
4:	mov x0, #0
	ret

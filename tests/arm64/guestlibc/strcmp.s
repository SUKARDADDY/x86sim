// int _platform_strcmp(const char *a, const char *b): the first byte (most calls end there), then 16 bytes at a time while
// neither load can cross a page, else one
	ldrb w2, [x0]
	ldrb w3, [x1]
	cmp w2, w3
	b.ne 4f
	cbz w2, 4f
1:	orr x4, x0, x1
	and x4, x4, #0xfff
	cmp x4, #0xff0
	b.hi 3f
	ldr q0, [x0]
	ldr q1, [x1]
	cmeq v1.16b, v0.16b, v1.16b
	and v1.16b, v1.16b, v0.16b
	cmeq v1.16b, v1.16b, #0
	shrn v1.8b, v1.8h, #4
	fmov x5, d1
	cbnz x5, 2f
	add x0, x0, #16
	add x1, x1, #16
	b 1b
2:	sub x4, x5, #1
	bic x5, x4, x5
	clz x5, x5
	mov x4, #16
	sub x4, x4, x5, lsr #2
	ldrb w2, [x0, x4]
	ldrb w3, [x1, x4]
	sub w0, w2, w3
	ret
3:	ldrb w2, [x0], #1
	ldrb w3, [x1], #1
	cmp w2, #1
	ccmp w2, w3, #0, hs
	b.eq 1b
4:	sub w0, w2, w3
	ret

// int _platform_strncmp(const char *a, const char *b, size_t n): as strcmp; a difference behind n does not count
	cbz x2, 4f
	ldrb w3, [x0]
	ldrb w4, [x1]
	cmp w3, w4
	b.ne 5f
	cbz w3, 4f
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
	subs x2, x2, #16
	b.hi 1b
	b 4f
2:	sub x4, x5, #1
	bic x5, x4, x5
	clz x5, x5
	mov x4, #16
	sub x4, x4, x5, lsr #2
	cmp x4, x2
	b.hs 4f
	ldrb w3, [x0, x4]
	ldrb w4, [x1, x4]
	sub w0, w3, w4
	ret
3:	ldrb w3, [x0], #1
	ldrb w4, [x1], #1
	cmp w3, #1
	ccmp w3, w4, #0, hs
	b.ne 5f
	subs x2, x2, #1
	b.ne 1b
4:	mov w0, #0
	ret
5:	sub w0, w3, w4
	ret

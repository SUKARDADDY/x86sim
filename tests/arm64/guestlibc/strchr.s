// char *_platform_strchr(const char *s, int c): aligned 16-byte loads; the first c or NUL
	dup v2.16b, w1
	and x8, x0, #~15
	ldr q0, [x8]
	cmeq v1.16b, v0.16b, #0
	cmeq v0.16b, v0.16b, v2.16b
	orr v0.16b, v0.16b, v1.16b
	shrn v0.8b, v0.8h, #4
	fmov x9, d0
	lsl x10, x0, #2
	lsr x9, x9, x10
	lsl x9, x9, x10
	cbnz x9, 2f
1:	ldr q0, [x8, #16]!
	cmeq v1.16b, v0.16b, #0
	cmeq v0.16b, v0.16b, v2.16b
	orr v0.16b, v0.16b, v1.16b
	shrn v0.8b, v0.8h, #4
	fmov x9, d0
	cbz x9, 1b
2:	sub x10, x9, #1
	bic x10, x10, x9
	clz x10, x10
	add x8, x8, #16
	sub x0, x8, x10, lsr #2
	ldrb w9, [x0]
	cmp w9, w1, uxtb
	csel x0, x0, xzr, eq
	ret

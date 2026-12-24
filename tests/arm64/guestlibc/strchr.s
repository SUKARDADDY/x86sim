// char *_platform_strchr(const char *s, int c): c == 0 finds the terminator
	dup v1.16b, w1
	bic x9, x0, #15
	ldr q0, [x9]
	lsl x8, x0, #2
	cmeq v2.16b, v0.16b, v1.16b
	cmeq v0.16b, v0.16b, #0
	orr v0.16b, v0.16b, v2.16b
	shrn v0.8b, v0.8h, #4
	fmov x10, d0
	lsr x10, x10, x8
	cbnz x10, 2f
1:	ldr q0, [x9, #16]!
	cmeq v2.16b, v0.16b, v1.16b
	cmeq v0.16b, v0.16b, #0
	orr v0.16b, v0.16b, v2.16b
	shrn v0.8b, v0.8h, #4
	fmov x10, d0
	cbz x10, 1b
	mov x0, x9
2:	rbit x10, x10
	clz x10, x10
	add x0, x0, x10, lsr #2
	ldrb w8, [x0]
	and w9, w1, #0xff
	cmp w8, w9
	csel x0, x0, xzr, eq
	ret

// int _platform_memcmp(const void *a, const void *b, size_t n)
	cmp x2, #16
	b.hs 5f
	tbz w2, #3, 2f
	ldr x8, [x0]
	ldr x9, [x1]
	cmp x8, x9
	b.ne 8f
	sub x10, x2, #8
	ldr x8, [x0, x10]
	ldr x9, [x1, x10]
	cmp x8, x9
	b.ne 8f
	mov w0, #0
	ret
2:	tbz w2, #2, 3f
	ldr w8, [x0]
	ldr w9, [x1]
	cmp x8, x9
	b.ne 8f
	sub x10, x2, #4
	ldr w8, [x0, x10]
	ldr w9, [x1, x10]
	cmp x8, x9
	b.ne 8f
	mov w0, #0
	ret
3:	cbz x2, 4f
	ldrb w8, [x0], #1
	ldrb w9, [x1], #1
	sub x2, x2, #1
	subs w10, w8, w9
	b.eq 3b
	mov w0, w10
	ret
4:	mov w0, #0
	ret
5:	ldr q0, [x0]
	ldr q1, [x1]
	cmeq v0.16b, v0.16b, v1.16b
	shrn v0.8b, v0.8h, #4
	fmov x10, d0
	cmn x10, #1
	b.ne 7f
	cmp x2, #16
	b.eq 4b
	sub x2, x2, #16
	mov x10, #16
	cmp x2, x10
	csel x9, x2, x10, lo		// the last piece overlaps the one before
	csel x2, x2, x10, hs
	add x0, x0, x9
	add x1, x1, x9
	b 5b
7:	mvn x10, x10
	rbit x10, x10
	clz x10, x10
	lsr x10, x10, #2
	ldrb w8, [x0, x10]
	ldrb w9, [x1, x10]
	sub w0, w8, w9
	ret
8:	eor x10, x8, x9
	rbit x10, x10
	clz x10, x10
	and x10, x10, #0x38
	lsr x8, x8, x10
	lsr x9, x9, x10
	and w8, w8, #0xff
	and w9, w9, #0xff
	sub w0, w8, w9
	ret

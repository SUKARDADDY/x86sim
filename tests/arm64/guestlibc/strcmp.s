// int _platform_strcmp(const char *a, const char *b): the first byte (most differ there), then 16 bytes at a time while
// neither load crosses a page. v2: the bytes that end the search (different, or the end of a)
	ldrb w8, [x0]
	ldrb w9, [x1]
	cmp w8, w9
	b.ne 8f
	cbz w8, 9f
1:	and x8, x0, #0xfff
	and x9, x1, #0xfff
	cmp x8, x9
	csel x8, x8, x9, hi
	cmp x8, #0xff0
	b.hi 3f
	ldr q0, [x0], #16
	ldr q1, [x1], #16
	cmeq v1.16b, v0.16b, v1.16b
	and v1.16b, v1.16b, v0.16b
	cmeq v1.16b, v1.16b, #0
	shrn v1.8b, v1.8h, #4
	fmov x10, d1
	cbz x10, 1b
	rbit x10, x10
	clz x10, x10
	sub x10, x10, #64
	asr x10, x10, #2
	ldrb w8, [x0, x10]
	ldrb w9, [x1, x10]
8:	sub w0, w8, w9
	ret
9:	mov w0, #0
	ret
3:	mov x10, #16
4:	ldrb w8, [x0], #1
	ldrb w9, [x1], #1
	cmp w8, w9
	b.ne 8b
	cbz w8, 9b
	subs x10, x10, #1
	b.ne 4b
	b 1b

// void *_platform_memset(void *dst, int c, size_t n): most calls set 0 to 7 bytes; n > 1024 -> native
	cmp x2, #1
	b.hi 1f
	b.lo 9f
	strb w1, [x0]
9:	ret
1:	dup v0.16b, w1
	add x9, x0, x2
	cmp x2, #16
	b.hs 4f
	tbz w2, #3, 2f
	str d0, [x0]
	stur d0, [x9, #-8]
	ret
2:	tbz w2, #2, 3f
	str s0, [x0]
	stur s0, [x9, #-4]
	ret
3:	str h0, [x0]
	stur h0, [x9, #-2]
	ret
4:	cmp x2, #32
	b.hs 5f
	str q0, [x0]
	stur q0, [x9, #-16]
	ret
5:	cmp x2, #0x400
	b.hi 8f
	mov x8, x0
	sub x9, x9, #32
6:	stp q0, q0, [x8], #32
	cmp x8, x9
	b.lo 6b
	stp q0, q0, [x9]
	ret
8:	svc #0
	ret

// void _platform_bzero(void *dst, size_t n): n > 1024 -> native
	add x9, x0, x1
	cmp x1, #16
	b.hs 4f
	tbz w1, #3, 2f
	str xzr, [x0]
	stur xzr, [x9, #-8]
	ret
2:	tbz w1, #2, 3f
	str wzr, [x0]
	stur wzr, [x9, #-4]
	ret
3:	cbz x1, 9f
	strb wzr, [x0]
	sturb wzr, [x9, #-1]
	tbz w1, #1, 9f
	strb wzr, [x0, #1]
9:	ret
4:	cmp x1, #32
	b.hs 5f
	stp xzr, xzr, [x0]
	stp xzr, xzr, [x9, #-16]
	ret
5:	cmp x1, #0x400
	b.hi 8f
	movi v0.2d, #0
	mov x8, x0
	sub x9, x9, #32
6:	stp q0, q0, [x8], #32
	cmp x8, x9
	b.lo 6b
	stp q0, q0, [x9]
	ret
8:	svc #0
	ret

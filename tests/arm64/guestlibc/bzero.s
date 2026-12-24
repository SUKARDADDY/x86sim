// void _platform_bzero(void *dst, size_t n): n >= 256 -> native
	add x3, x0, x1
	cmp x1, #16
	b.lo 2f
	movi v0.2d, #0
	cmp x1, #256
	b.hs 9f
1:	stur q0, [x3, #-16]
	subs x1, x1, #16
	b.eq 8f
	str q0, [x0], #16
	cmp x1, #16
	b.hi 1b
	ret
2:	tbz x1, #3, 3f
	str xzr, [x0]
	stur xzr, [x3, #-8]
	ret
3:	tbz x1, #2, 4f
	str wzr, [x0]
	stur wzr, [x3, #-4]
	ret
4:	cbz x1, 8f
	strb wzr, [x0]
	sturb wzr, [x3, #-1]
	add x3, x0, x1, lsr #1
	strb wzr, [x3]
8:	ret
9:	svc #0
	ret

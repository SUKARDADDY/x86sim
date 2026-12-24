// void *_platform_memmove(void *dst, const void *src, size_t n): up to 64 bytes every load comes before the first store, so overlap
// does not matter; above, 32 at a time in the direction that is safe. n >= 256 -> native (the svc)
	add x4, x1, x2
	add x5, x0, x2
	cmp x2, #16
	b.lo 4f
	cmp x2, #32
	b.hi 1f
	ldr q0, [x1]
	ldur q1, [x4, #-16]
	str q0, [x0]
	stur q1, [x5, #-16]
	ret
1:	cmp x2, #256
	b.hs 8f
	ldp q0, q1, [x1]
	ldp q2, q3, [x4, #-32]
	cmp x2, #64
	b.ls 9f
	sub x2, x2, #32
	sub x6, x0, x1
	cmp x6, x2
	b.lo 3f
	mov x3, x0
2:	stp q0, q1, [x3], #32
	subs x2, x2, #32
	b.ls 10f
	ldp q0, q1, [x1, #32]!
	b 2b
10:	stp q2, q3, [x5, #-32]
	ret
3:	sub x4, x4, #32
11:	stp q2, q3, [x5, #-32]!
	subs x2, x2, #32
	b.ls 12f
	ldp q2, q3, [x4, #-32]!
	b 11b
12:	stp q0, q1, [x0]
	ret
4:	tbz x2, #3, 5f
	ldr x3, [x1]
	ldur x4, [x4, #-8]
	str x3, [x0]
	stur x4, [x5, #-8]
	ret
5:	tbz x2, #2, 6f
	ldr w3, [x1]
	ldur w4, [x4, #-4]
	str w3, [x0]
	stur w4, [x5, #-4]
	ret
6:	cbz x2, 7f
	lsr x6, x2, #1
	ldrb w3, [x1]
	ldrb w7, [x1, x6]
	ldurb w4, [x4, #-1]
	strb w3, [x0]
	strb w7, [x0, x6]
	sturb w4, [x5, #-1]
7:	ret
8:	svc #0
	ret
9:	stp q0, q1, [x0]
	stp q2, q3, [x5, #-32]
	ret

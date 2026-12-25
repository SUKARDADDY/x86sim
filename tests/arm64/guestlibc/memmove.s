// void *_platform_memmove(void *dst, const void *src, size_t n): everything is loaded before it is stored up to 64
// bytes (two overlapping pieces), then 64 bytes a time; n > 1024 -> native (svc, patched). x8-x10: kept in host registers
	cmp x2, #16
	b.hs 4f
	add x9, x1, x2
	add x10, x0, x2
	tbz w2, #3, 1f
	ldr x8, [x1]
	ldur x9, [x9, #-8]
	str x8, [x0]
	stur x9, [x10, #-8]
	ret
1:	tbz w2, #2, 2f
	ldr w8, [x1]
	ldur w9, [x9, #-4]
	str w8, [x0]
	stur w9, [x10, #-4]
	ret
2:	cbz x2, 9f
	ldrb w8, [x1]
	ldurb w9, [x9, #-1]
	tbz w2, #1, 8f
	ldrb w1, [x1, #1]
	strb w1, [x0, #1]
8:	strb w8, [x0]
	sturb w9, [x10, #-1]
9:	ret
4:	cmp x2, #32
	b.hi 5f
	add x9, x1, x2
	add x10, x0, x2
	ldr q0, [x1]
	ldur q1, [x9, #-16]
	str q0, [x0]
	stur q1, [x10, #-16]
	ret
5:	cmp x2, #64
	b.hi 6f
	add x9, x1, x2
	add x10, x0, x2
	ldp q0, q1, [x1]
	ldp q2, q3, [x9, #-32]
	stp q0, q1, [x0]
	stp q2, q3, [x10, #-32]
	ret
6:	cmp x2, #0x400
	b.hi 20f
	add x9, x1, x2
	add x10, x0, x2
	sub x8, x0, x1
	cmp x8, x2
	b.lo 12f
	ldp q4, q5, [x9, #-64]		// forward: the end first
	ldp q6, q7, [x9, #-32]
	mov x9, x0
	sub x2, x2, #64
7:	ldp q0, q1, [x1]
	ldp q2, q3, [x1, #32]
	add x1, x1, #64
	stp q0, q1, [x9]
	stp q2, q3, [x9, #32]
	add x9, x9, #64
	subs x2, x2, #64
	b.hi 7b
	stp q4, q5, [x10, #-64]
	stp q6, q7, [x10, #-32]
	ret
12:	ldp q4, q5, [x1]		// backward: the start first
	ldp q6, q7, [x1, #32]
	sub x2, x2, #64
13:	ldp q0, q1, [x9, #-32]
	ldp q2, q3, [x9, #-64]
	sub x9, x9, #64
	stp q0, q1, [x10, #-32]
	stp q2, q3, [x10, #-64]
	sub x10, x10, #64
	subs x2, x2, #64
	b.hi 13b
	stp q4, q5, [x0]
	stp q6, q7, [x0, #32]
	ret
20:	svc #0
	ret

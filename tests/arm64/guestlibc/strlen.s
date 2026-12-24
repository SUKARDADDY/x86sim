// size_t strlen(const char *s): 16 aligned bytes at a time (never into another page); four bits of x10 per byte
	bic x9, x0, #15
	ldr q0, [x9]
	lsl x8, x0, #2
	cmeq v0.16b, v0.16b, #0
	shrn v0.8b, v0.8h, #4
	fmov x10, d0
	lsr x10, x10, x8
	cbnz x10, 2f
1:	ldr q0, [x9, #16]!
	cmeq v0.16b, v0.16b, #0
	shrn v0.8b, v0.8h, #4
	fmov x10, d0
	cbz x10, 1b
	rbit x10, x10
	clz x10, x10
	sub x9, x9, x0
	add x0, x9, x10, lsr #2
	ret
2:	rbit x10, x10
	clz x10, x10
	lsr x0, x10, #2
	ret

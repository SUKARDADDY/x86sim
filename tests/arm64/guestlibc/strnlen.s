// size_t _platform_strnlen(const char *s, size_t max)
	cbz x1, 9f
	bic x9, x0, #15
	ldr q0, [x9]
	lsl x8, x0, #2
	cmeq v0.16b, v0.16b, #0
	shrn v0.8b, v0.8h, #4
	fmov x10, d0
	lsr x10, x10, x8
	cbnz x10, 2f
	sub x9, x9, x0			// minus the bytes of the first piece before s
1:	add x9, x9, #16
	cmp x9, x1
	b.hs 8f
	ldr q0, [x0, x9]
	cmeq v0.16b, v0.16b, #0
	shrn v0.8b, v0.8h, #4
	fmov x10, d0
	cbz x10, 1b
	rbit x10, x10
	clz x10, x10
	add x0, x9, x10, lsr #2
	b 3f
2:	rbit x10, x10
	clz x10, x10
	lsr x0, x10, #2
3:	cmp x0, x1
	csel x0, x0, x1, lo
	ret
8:	mov x0, x1
	ret
9:	mov x0, #0
	ret

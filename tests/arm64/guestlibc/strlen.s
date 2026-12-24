// size_t _platform_strlen(const char *s): aligned 16-byte loads, so no read leaves the pages the string is on
	and x8, x0, #~15
	ldr q0, [x8]
	cmeq v0.16b, v0.16b, #0
	shrn v0.8b, v0.8h, #4
	fmov x9, d0
	lsl x10, x0, #2
	lsr x9, x9, x10
	cbz x9, 1f
	sub x10, x9, #1
	bic x10, x10, x9
	clz x10, x10
	mov x9, #16
	sub x0, x9, x10, lsr #2
	ret
1:	ldr q0, [x8, #16]!
	cmeq v0.16b, v0.16b, #0
	shrn v0.8b, v0.8h, #4
	fmov x9, d0
	cbz x9, 1b
	sub x10, x9, #1
	bic x10, x10, x9
	clz x10, x10
	sub x0, x8, x0
	add x0, x0, #16
	sub x0, x0, x10, lsr #2
	ret

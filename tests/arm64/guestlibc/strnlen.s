// size_t _platform_strnlen(const char *s, size_t n): as strlen; the length is compared, so n may be SIZE_MAX. n 0 reads nothing
	cbz x1, 2f
	and x8, x0, #~15
	ldr q0, [x8]
	cmeq v0.16b, v0.16b, #0
	shrn v0.8b, v0.8h, #4
	fmov x9, d0
	lsl x10, x0, #2
	lsr x9, x9, x10
	cbnz x9, 3f
	and x11, x0, #15
	mov x10, #16
	sub x11, x10, x11
1:	cmp x11, x1
	b.hs 2f
	ldr q0, [x8, #16]!
	cmeq v0.16b, v0.16b, #0
	shrn v0.8b, v0.8h, #4
	fmov x9, d0
	add x11, x11, #16
	cbz x9, 1b
	sub x11, x11, #16
	sub x10, x9, #1
	bic x10, x10, x9
	clz x10, x10
	add x11, x11, #16
	sub x11, x11, x10, lsr #2
	cmp x11, x1
	csel x0, x11, x1, lo
	ret
2:	mov x0, x1
	ret
3:	sub x10, x9, #1
	bic x10, x10, x9
	clz x10, x10
	mov x9, #16
	sub x0, x9, x10, lsr #2
	cmp x0, x1
	csel x0, x0, x1, lo
	ret

// int _platform_memcmp(const void *a, const void *b, size_t n): the difference of the first bytes that differ (dyld_sim's too).
// The last 1 to 7 bytes are one load of 8, shifted, unless it could cross a page
	subs x2, x2, #8
	b.lo 2f
1:	ldr x8, [x0], #8
	ldr x9, [x1], #8
	cmp x8, x9
	b.ne 3f
	subs x2, x2, #8
	b.hs 1b
2:	adds x2, x2, #8
	b.eq 4f
	orr x8, x0, x1
	and x8, x8, #0xfff
	cmp x8, #0xff8
	b.hi 5f
	ldr x8, [x0]
	ldr x9, [x1]
	neg x2, x2, lsl #3
	lsl x8, x8, x2
	lsl x9, x9, x2
	cmp x8, x9
	b.eq 4f
3:	eor x10, x8, x9
	sub x11, x10, #1
	bic x10, x11, x10
	clz x10, x10
	neg x10, x10
	and x10, x10, #0x38
	lsr x8, x8, x10
	lsr x9, x9, x10
	and w8, w8, #0xff
	and w9, w9, #0xff
	sub w0, w8, w9
	ret
4:	mov w0, #0
	ret
5:	ldrb w8, [x0], #1
	ldrb w9, [x1], #1
	subs w8, w8, w9
	b.ne 6f
	subs x2, x2, #1
	b.ne 5b
6:	mov w0, w8
	ret

// os_unfair_lock_unlock: owned by this thread and nobody waiting
	mrs x8, tpidrro_el0
	ldr w9, [x8, #24]
	mov w10, w9
	casl w10, wzr, [x0]
	cmp w10, w9
	b.ne 1f
	ret
1:	svc #0
	ret

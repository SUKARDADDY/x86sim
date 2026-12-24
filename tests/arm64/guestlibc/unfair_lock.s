// os_unfair_lock_lock(_with_options): the uncontended path, one compare-and-swap of 0 for the owner (TSD slot 3)
	mrs x8, tpidrro_el0
	mov w10, #0
	ldr w9, [x8, #24]
	casa w10, w9, [x0]
	cbnz w10, 1f
	ret
1:	svc #0
	ret

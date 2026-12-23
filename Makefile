# x86Sim: build everything that can be built on Linux. Paths come from cli/lib/config.sh (x86sim.env).
# The simulator-side binaries in host/ are Mach-O: make sdks, then make mac builds them here (docs/DEVELOPMENT.md).

ROOT := $(CURDIR)
cfg = $(shell X86SIM_ROOT='$(ROOT)' sh -c '. cli/lib/config.sh; echo "$$$(1)"')
PREFIX := $(call cfg,X86SIM_PREFIX)
DBUILD := $(call cfg,X86SIM_DARLING_BUILD)

.PHONY: all help submodules mtlvk retail lavapipe vrooom dsc-builder darling darling-configure darling-install sdks mac mac-diag clean

all: mtlvk darling retail

help:
	@echo "make submodules         init external/darling (recursive) and external/metal2vulkan"
	@echo "make mtlvk              linux/mtlvk (Rust, Vulkan): Metal stand-in, Linux side"
	@echo "make retail             build/retail/target: ikernel and fwprep from external/idroid, for retail devices"
	@echo "                        (Apple's iPhone firmware; build/retail.sh, docs/RETAIL.md)"
	@echo "make lavapipe           linux/mtlvk/target/lavapipe: Mesa's CPU Vulkan driver for a device's GPU setting \"cpu\""
	@echo "                        (build/lavapipe.sh; needs an LLVM with static libraries, or use your distribution's lavapipe)"
	@echo "make vrooom             linux/mtlvk/target/vrooom: another CPU Vulkan driver, for the GPU setting \"vrooom\" (build/vrooom.sh)"
	@echo "make dsc-builder        linux/dsc-builder/target/x86sim-dsc-builder(-1323): build dyld_sim_shared_cache_arm64 on"
	@echo "                        Linux for iOS 26.x runtimes (-1323: iOS 26.0-26.3; build/dsc-builder.sh)"
	@echo "make darling            configure (once) and build Darling in $(DBUILD)"
	@echo "make darling-install    build + install Darling into $(PREFIX) (sudo: bin/darling is setuid root;"
	@echo "                        SUDO_PASS from the environment or a sudo prompt)"
	@echo "make sdks               sdks/MacOSX.sdk from Apple's public CDN + a substitute sdks/iPhoneSimulator.sdk built from"
	@echo "                        the runtime in runtimes/ (no Mac, no Apple ID; x86sim dev setup sdks, docs/DEVELOPMENT.md)"
	@echo "make mac                build the simulator-side Mach-O binaries (host/*/arm64, simhost) on Linux with sdks/"
	@echo "make mac-diag           build the optional arm64 diagnostic shims (host/simshim/diag/arm64)"

submodules:
	git submodule sync --recursive
	git submodule update --init external/metal2vulkan
	build/submodules.sh external/dynarmic external/darling   # without the nested ones nothing builds
	git submodule update --init external/idroid

mtlvk:
	cd linux/mtlvk && cargo build --release

retail:
	build/retail.sh

lavapipe:
	build/lavapipe.sh

vrooom:
	build/vrooom.sh

dsc-builder:
	build/dsc-builder.sh

darling-configure:
	@test -f "$(DBUILD)/build.ninja" || cmake -S external/darling -B "$(DBUILD)" -G Ninja \
		-DCMAKE_BUILD_TYPE=RelWithDebInfo -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
		-DCMAKE_INSTALL_PREFIX="$(PREFIX)" -DTARGET_i386=OFF -DENABLE_METAL=OFF \
		-DCMAKE_C_FLAGS=-fno-objc-constant-literals -DCMAKE_CXX_FLAGS=-fno-objc-constant-literals \
		$(shell build/darling-options.sh --args | sed "s/.*/'&'/" | tr '\n' ' ')
	@# Darling as x86Sim uses it (build/darling-options.sh): a build dir configured before is switched over too
	@build/darling-options.sh "$(DBUILD)"

darling: darling-configure
	ninja -C "$(DBUILD)"

darling-install: darling-configure
	tools/debug/dinstall.sh

sdks:
	cli/x86sim dev setup sdks

mac:
	build/mac-build-simhost.sh
	build/mac-build-arm64-shims.sh simshim simaudio simfb indigohid metalhostd iosurfaced mtlprobe openurl netconfig fpsim2host

mac-diag:
	build/mac-build-diag.sh

clean:
	cd linux/mtlvk && cargo clean

# SPDX-License-Identifier: GPL-2.0-only
# On the tablet, in Termux: make device CC=clang
# On a PC, everything for arm64 but nnprobe:
#   make CC=aarch64-linux-gnu-gcc STATIC=-static npucap.so npucap-run npucap-check npu-replay
CC ?= cc
CFLAGS ?= -O2 -Wall -Wextra
STATIC ?=
# the directory of qcom_npu_accel.h
UAPI ?= ../..
ATOMICS = $(if $(findstring aarch64,$(shell $(CC) -dumpmachine)),-mno-outline-atomics)

device: npucap.so npucap-run npucap-check nnprobe

# no C library: the same file loads under bionic and glibc
npucap.so: npucap.c msm_npu_abi.h
	$(CC) $(CFLAGS) $(ATOMICS) -std=gnu11 -ffreestanding -fPIC -fvisibility=hidden -fno-stack-protector \
		-U_FORTIFY_SOURCE -shared -nostdlib -Wl,-soname,npucap.so -Wl,-z,now -Wl,-z,relro \
		-Wl,--hash-style=both -o $@ $<
npucap-run: npucap-run.c
	$(CC) $(CFLAGS) $(STATIC) -o $@ $<
npucap-check: npucap-check.c trace.h
	$(CC) $(CFLAGS) $(STATIC) -o $@ $<
nnprobe: nnprobe.c conv_ref.h
	$(CC) $(CFLAGS) -o $@ $< -ldl
npu-replay: npu-replay.c trace.h $(UAPI)/qcom_npu_debug.h
	$(CC) $(CFLAGS) $(STATIC) -I$(UAPI) -o $@ $<

check:
	test/run.sh

clean:
	$(RM) npucap.so npucap-run npucap-check nnprobe npu-replay
.PHONY: device check clean

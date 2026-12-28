// SPDX-License-Identifier: BSD-2-Clause-Patent
// Host test of the patched SimpleFbDxe and EDK2 FrameBufferBltLib.
// Build with the commands in docs/uefi.md, using the same sources as the firmware.
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#undef NULL
#include <PiDxe.h>

#define _PCD_VALUE_PcdMipiFrameBufferAddress 0x9c000000
#define _PCD_VALUE_PcdMipiFrameBufferWidth 2944
#define _PCD_VALUE_PcdMipiFrameBufferHeight 1840
#include "SimpleFbDxe.c"
#include "MemLibInternals.h"

static EFI_TPL tpl = TPL_APPLICATION;
static EFI_TPL EFIAPI raise_tpl(EFI_TPL next)
{
    assert(tpl == TPL_APPLICATION && next == TPL_NOTIFY);
    tpl = next;
    return TPL_APPLICATION;
}

static VOID EFIAPI restore_tpl(EFI_TPL prev)
{
    assert(tpl == TPL_NOTIFY && prev == TPL_APPLICATION);
    tpl = prev;
}

static EFI_BOOT_SERVICES bs = {.RaiseTPL = raise_tpl, .RestoreTPL = restore_tpl};
EFI_BOOT_SERVICES *gBS = &bs;
EFI_GUID gEfiDevicePathProtocolGuid, gEfiGraphicsOutputProtocolGuid;
VOID *EFIAPI AllocatePool(UINTN n) { return malloc(n); }
VOID *EFIAPI ZeroMem(VOID *p, UINTN n) { return memset(p, 0, n); }
static UINTN copies;
VOID *EFIAPI CopyMem(VOID *d, CONST VOID *s, UINTN n)
{
    ++copies;
    return InternalMemCopyMem(d, s, n);
}

VOID *EFIAPI SetMem(VOID *p, UINTN n, UINT8 v) { return memset(p, v, n); }
INTN EFIAPI HighBitSet32(UINT32 v) { return v ? 31 - __builtin_clz(v) : -1; }

VOID *EFIAPI SetMem32(VOID *p, UINTN n, UINT32 v)
{
    for (UINTN i = 0; i < n / 4; ++i)
        ((UINT32 *)p)[i] = v;
    return p;
}

VOID *EFIAPI SetMem64(VOID *p, UINTN n, UINT64 v)
{
    for (UINTN i = 0; i < n / 8; ++i)
        ((UINT64 *)p)[i] = v;
    return p;
}

enum { W = 2944, H = 1840 };
static UINT32 frame[H][W], expected[H][W], buffer[32][32];
static UINTN calls, start, length, lines;

VOID *EFIAPI WriteBackInvalidateDataCacheRange(VOID *p, UINTN n)
{
    UINTN offset = (UINTN)p - (UINTN)frame;
    assert(offset == start + calls * sizeof(frame[0]) && n == length);
    assert(n <= sizeof(frame) && offset <= sizeof(frame) - n);
    lines += (offset % 64 + n + 63) / 64;
    ++calls;
    return p;
}

static void check(EFI_GRAPHICS_OUTPUT_BLT_OPERATION op, UINTN sx, UINTN sy,
                  UINTN x, UINTN y, UINTN w, UINTN h, EFI_STATUS status)
{
    UINTN rows = 0;
    calls = lines = copies = 0;
    if (status == EFI_SUCCESS && op != EfiBltVideoToBltBuffer) {
        start = (y * W + x) * 4;
        length = w == W ? w * h * 4 : w * 4;
        rows = w == W ? 1 : h;
        // Snapshot before copying. The destination can overlap the source.
        for (UINTN i = 0; i < h; ++i)
            for (UINTN j = 0; j < w; ++j)
                expected[y+i][x+j] = op == EfiBltVideoFill ? buffer[0][0] :
                    op == EfiBltVideoToVideo ? frame[sy+i][sx+j] : buffer[sy+i][sx+j];
    }
    assert(mDisplay.Blt(&mDisplay, (VOID *)buffer, op, sx, sy, x, y, w, h,
                        sizeof(buffer[0])) == status);
    assert(tpl == TPL_APPLICATION && calls == rows);
    if (op == EfiBltVideoToVideo)
        assert(copies == rows);
    assert(!memcmp(frame, expected, sizeof(frame)));
    printf("op %d %ux%u: %u ranges, %u cache lines (64 B model)\n",
           op, (unsigned)w, (unsigned)h, (unsigned)calls, (unsigned)lines);
}

int main(void)
{
    EFI_GRAPHICS_OUTPUT_MODE_INFORMATION info = {
        .HorizontalResolution = W, .VerticalResolution = H, .PixelsPerScanLine = W,
        .PixelFormat = PixelBlueGreenRedReserved8BitPerColor,
    };
    EFI_GRAPHICS_OUTPUT_PROTOCOL_MODE mode = {
        .Info = &info, .FrameBufferBase = (UINTN)frame, .FrameBufferSize = sizeof(frame),
    };
    UINTN size = 0;
    mDisplay.Mode = &mode;
    assert(FrameBufferBltConfigure(frame, &info, NULL, &size) == RETURN_BUFFER_TOO_SMALL);
    mFrameBufferBltLibConfigure = malloc(size);
    assert(FrameBufferBltConfigure(frame, &info, mFrameBufferBltLibConfigure, &size) == 0);

    for (unsigned i = 0; i < 32; ++i)
        for (unsigned j = 0; j < 32; ++j)
            buffer[i][j] = 0x123400 + 32*i + j;
    check(EfiBltVideoFill, 0, 0, 0, 0, W, H, EFI_SUCCESS);
    check(EfiBltBufferToVideo, 3, 4, 16, 8, 8, 19, EFI_SUCCESS);
    assert(lines == 19);
    check(EfiBltVideoToVideo, 16, 8, 18, 9, 8, 19, EFI_SUCCESS);
    check(EfiBltVideoToVideo, 18, 9, 14, 7, 8, 19, EFI_SUCCESS);
    check(EfiBltVideoToVideo, 14, 7, W-8, H-19, 8, 19, EFI_SUCCESS);
    check(EfiBltVideoToBltBuffer, W-8, H-19, 1, 2, 8, 19, EFI_SUCCESS);
    for (unsigned i = 0; i < 19; ++i)
        assert(!memcmp(&buffer[i+2][1], &expected[H-19+i][W-8], 8*4));
    check(EfiBltVideoToVideo, 0, 0, 0, 1, W, H-1, EFI_SUCCESS);
    check(EfiBltVideoToVideo, 0, 1, 0, 0, W, H-1, EFI_SUCCESS);
    check(EfiBltVideoFill, 0, 0, 15, 1, 5, 24, EFI_SUCCESS);
    assert(lines == 48);
    check(EfiBltVideoFill, 0, 0, 0, H-4, W, 4, EFI_SUCCESS);
    check(EfiBltVideoFill, 0, 0, W-1, H-1, 1, 1, EFI_SUCCESS);
    check(EfiBltBufferToVideo, 0, 0, W-1, 0, 2, 1, EFI_INVALID_PARAMETER);
    check(EfiBltVideoToVideo, 0, H, 1, 1, 1, 1, EFI_INVALID_PARAMETER);
    check(EfiBltVideoFill, 0, 0, 0, 0, 0, 1, EFI_INVALID_PARAMETER);
    check(EfiGraphicsOutputBltOperationMax, 0, 0, 0, 0, 1, 1, EFI_INVALID_PARAMETER);
    free(mFrameBufferBltLibConfigure);
}

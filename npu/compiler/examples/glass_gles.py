# SPDX-License-Identifier: AGPL-3.0-only
"""One Linux GLES 3.1 / NPU230 strip with explicit, blocking ownership transfers."""
import argparse
import ctypes
import os
import subprocess
import sys
from time import perf_counter_ns

os.environ.setdefault("PYOPENGL_PLATFORM", "egl")
os.environ.setdefault("EGL_PLATFORM", "surfaceless")
import numpy as np
from OpenGL import EGL as egl, GL as gl
from OpenGL.GL.shaders import compileProgram, compileShader

# Little-endian RGBA8. Each invocation owns exactly one output word.
HEADER = """#version 310 es
layout(local_size_x=8, local_size_y=8) in;
layout(std430, binding=0) readonly buffer Src { highp uint src[]; };
layout(std430, binding=1) writeonly buffer Dst { highp uint dst[]; };
"""
PACK = HEADER + """
void main() {
    uvec3 id = gl_GlobalInvocationID;
    if (id.x >= 66u || id.y >= 66u) return;
    uint x = clamp(id.z * 64u + id.x, 1u, 512u) - 1u;
    uint y = clamp(id.y, 1u, 64u) - 1u;
    dst[(id.y * 66u + id.x) * 8u + id.z] = src[y * 512u + x];
}
"""
# Consume the blurred tensor directly in the composite. A separate detile pass
# would write and reread 128 KiB. Apply a translucent premultiplied tint.
OVER = HEADER + """
void main() {
    uvec2 p = gl_GlobalInvocationID.xy;
    uint rgba = src[(p.y * 64u + p.x % 64u) * 8u + p.x / 64u];
    uvec4 s = uvec4(0u, 8u, 16u, 24u);
    uvec4 bg = (uvec4(rgba) >> s) & 255u;
    uvec4 c = ((bg * 191u + 127u) / 255u + uvec4(12u, 28u, 40u, 64u)) << s;
    dst[p.y * 512u + p.x] = c.x | c.y | c.z | c.w;
}
"""


def compute(source, data, size, groups):
    program = compileProgram(compileShader(source, gl.GL_COMPUTE_SHADER), validate=False)
    buffers = gl.glGenBuffers(2)
    target = gl.GL_SHADER_STORAGE_BUFFER
    try:
        gl.glUseProgram(program)
        for i, (length, initial) in enumerate(((len(data), data), (size, None))):
            gl.glBindBuffer(target, buffers[i])
            gl.glBufferData(target, length, initial, gl.GL_DYNAMIC_COPY)
            gl.glBindBufferBase(target, i, buffers[i])
        gl.glDispatchCompute(*groups)
        gl.glMemoryBarrier(gl.GL_BUFFER_UPDATE_BARRIER_BIT)
        # A synchronized read mapping waits for the shader. The NPU owns its
        # own allocation, so no GPU buffer can be recycled underneath a job.
        ptr = gl.glMapBufferRange(target, 0, size, gl.GL_MAP_READ_BIT)
        if not ptr:
            raise RuntimeError("GLES readback failed")
        try:
            return ctypes.string_at(ptr, size)
        finally:
            if not gl.glUnmapBuffer(target):
                raise RuntimeError("GLES readback invalidated")
    finally:
        gl.glUseProgram(0)
        gl.glDeleteBuffers(2, buffers)
        gl.glDeleteProgram(program)


def check(args):
    if sys.byteorder != "little":
        raise RuntimeError("the shader expects little-endian RGBA8 words")
    print("GLES renderer", gl.glGetString(gl.GL_RENDERER).decode(), flush=True)
    image = np.random.default_rng(8250).integers(0, 256, (64, 512, 4), dtype=np.uint8)
    image[:, :, :3] = np.minimum(image[:, :, :3], image[:, :, 3:])
    image[:, 63] = [255, 0, 0, 255]
    image[:, 64] = 0
    start = perf_counter_ns()
    packed = compute(PACK, image.tobytes(), 66 * 66 * 32, (9, 9, 8))
    middle = perf_counter_ns()
    result = subprocess.run([args.program, "--strip", args.device or "reference"],
                            input=packed, stdout=subprocess.PIPE, check=True).stdout
    if len(result) != image.nbytes:
        raise RuntimeError("unexpected tensor size")
    done = perf_counter_ns()
    frame = compute(OVER, result, image.nbytes, (64, 8, 1))
    end = perf_counter_ns()

    padded = np.pad(image, ((1, 1), (1, 1), (0, 0)), mode="edge")
    tiles = np.stack([padded[:, x:x+66] for x in range(0, 512, 64)], axis=2)
    if packed != tiles.tobytes():
        raise RuntimeError("GLES packed an incorrect halo")
    v = padded.astype(np.uint32)
    h = (v[:, :-2] + 2*v[:, 1:-1] + v[:, 2:] + 2) // 4
    b = (h[:-2] + 2*h[1:-1] + h[2:] + 2) // 4
    expected = b.reshape(64, 8, 64, 4).transpose(0, 2, 1, 3).astype(np.uint8)
    if result != expected.tobytes():
        raise RuntimeError("blur output mismatch")
    rgba = (b * 191 + 127) // 255 + np.array([12, 28, 40, 64], dtype=np.uint32)
    if frame != rgba.astype(np.uint8).tobytes():
        raise RuntimeError("GLES composite mismatch")
    print("packed input, blur and 512x64 composite match", "NPU" if args.device else "reference")
    print("cold wall ms including compilation, process startup and copies",
          [(y-x)/1e6 for x, y in [(start, middle), (middle, done), (done, end)]])


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("program", help="path to the glass_blur executable")
    ap.add_argument("--device", metavar="HASH", help="opt in to NPU230 with the reviewed eight-tile hash")
    args = ap.parse_args()
    if args.device is not None and (len(args.device) != 16 or any(c not in "0123456789abcdef" for c in args.device)):
        ap.error("--device requires a 16-digit lowercase network hash")
    display = egl.eglGetDisplay(egl.EGL_DEFAULT_DISPLAY)
    egl.eglInitialize(display, None, None)
    try:
        egl.eglBindAPI(egl.EGL_OPENGL_ES_API)
        config = (egl.EGLConfig * 1)()
        count = egl.EGLint()
        options = [egl.EGL_SURFACE_TYPE, egl.EGL_PBUFFER_BIT, egl.EGL_RENDERABLE_TYPE, 0x40, egl.EGL_NONE]
        egl.eglChooseConfig(display, options, config, 1, count)
        if not count.value:
            raise RuntimeError("no EGL ES3 config")
        ctx = egl.eglCreateContext(display, config[0], egl.EGL_NO_CONTEXT,
                                   [egl.EGL_CONTEXT_CLIENT_VERSION, 3, egl.EGL_NONE])
        try:
            egl.eglMakeCurrent(display, egl.EGL_NO_SURFACE, egl.EGL_NO_SURFACE, ctx)
            check(args)
        finally:
            egl.eglMakeCurrent(display, egl.EGL_NO_SURFACE, egl.EGL_NO_SURFACE, egl.EGL_NO_CONTEXT)
            egl.eglDestroyContext(display, ctx)
    finally:
        egl.eglTerminate(display)


if __name__ == "__main__":
    main()

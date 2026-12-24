#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Compares `npuc reference` with LiteRT (TensorFlow Lite) on a quantised model.

usage: python3 -I tflite.py NPUC MODEL.tflite WORK-DIR [LABELS|-] [IMAGE...]

Needs numpy, pillow and ai-edge-litert (tested with 2.5.0). Prints for each layer
  chain   npuc against the reference kernels, both from the image on
  alone   the same, but each layer of npuc gets the input that LiteRT had there
  LiteRT  the default kernels of LiteRT against its reference kernels, from the image on
and the best three classes of each input.
"""
import re
import subprocess
import sys
from pathlib import Path

import numpy as np
from ai_edge_litert.interpreter import Interpreter, OpResolverType
from PIL import Image

npuc, model, work, *rest = sys.argv[1:]
work = Path(work)
labels = Path(rest[0]).read_text().split("\n") if rest and rest[0] != "-" else None
(work / "layers").mkdir(parents=True, exist_ok=True)


def run(*args):
    subprocess.run([npuc, *map(str, args)], check=True)


def interpreter(kernels):
    i = Interpreter(model, experimental_op_resolver_type=kernels, experimental_preserve_all_tensors=True)
    i.allocate_tensors()
    return i


run("import", model, work)
graph = (work / "graph.txt").read_text().splitlines()
layers = [x for x in graph if not x.startswith(("input", "softmax"))]
names = [int(re.search(r" name=t(\d+)", x)[1]) for x in layers]
reference, default = interpreter(OpResolverType.BUILTIN_REF), interpreter(OpResolverType.AUTO)
tensors = {t["index"]: t for t in reference.get_tensor_details()}

# A graph for each layer alone.
for i, (line, name) in enumerate(zip(layers, names)):
    text = ""
    for t in re.search(r" from=(\S+)", line)[1].split(","):
        scale, zero = tensors[int(t[1:])]["quantization"]
        h, w, d = tensors[int(t[1:])]["shape"][1:]
        text += f"input name={t} size={h},{w},{d} range={np.float32(-zero * scale)},{np.float32((255 - zero) * scale)}\n"
    (work / f"alone{i}.txt").write_text(text + line + "\n")

entry = reference.get_input_details()[0]
_, h, w, d = entry["shape"]
images = {}
for path in rest[1:]:
    im = Image.open(path).convert("RGB")
    s = min(im.size)
    x, y = (im.size[0] - s) // 2, (im.size[1] - s) // 2
    im = im.crop((x, y, x + s, y + s)).resize((w, h), Image.BILINEAR)
    images[Path(path).name] = np.asarray(im, np.uint8)
images["noise"] = np.random.default_rng(1).integers(0, 256, (h, w, d), np.uint8)
images["grey"] = np.full((h, w, d), 128, np.uint8)

# worst, sum, more than 0, more than 1, values
total = {k: np.zeros((len(names), 5)) for k in ("chain", "alone", "LiteRT")}


def count(kind, i, ours, theirs):
    a = np.abs(ours.astype(int).ravel() - theirs.astype(int).ravel())
    total[kind][i, 0] = max(total[kind][i, 0], a.max())
    total[kind][i, 1:] += [a.sum(), (a > 0).sum(), (a > 1).sum(), a.size]


def best(p):
    order = np.argsort(-p, kind="stable")[:3]
    return ", ".join(f"{labels[i] if labels else i} {p[i]:.3f}" for i in order)


for image, data in images.items():
    data.tofile(work / "in")
    run("reference", work / "graph.txt", work / "in", work / "out", work / "layers")
    for i in (reference, default):
        i.set_tensor(entry["index"], data[None])
        i.invoke()
    for i, name in enumerate(names):
        theirs = reference.get_tensor(name)
        count("chain", i, np.fromfile(work / "layers" / f"layer{i}", np.uint8), theirs)
        count("LiteRT", i, default.get_tensor(name), theirs)
        inputs = []
        for t in re.search(r" from=(\S+)", layers[i])[1].split(","):
            inputs.append(str(work / f"in-{t}"))
            reference.get_tensor(int(t[1:])).tofile(inputs[-1])
        run("reference", work / f"alone{i}.txt", ",".join(inputs), work / "one")
        count("alone", i, np.fromfile(work / "one", np.uint8), theirs)
    print(image)
    if graph[-1].startswith("softmax"):
        print("  npuc     ", best(np.fromfile(work / "out", "<f4")))
        for title, i in (("reference", reference), ("default  ", default)):
            out = i.get_output_details()[0]
            scale, zero = out["quantization"]
            print(f"  {title}", best((i.get_tensor(out["index"]).ravel().astype(float) - zero) * scale))

print("layer            " + "".join(f"{k + ': worst, unequal, >1, mean':>38}" for k in total))
for i, line in enumerate(layers):
    row = ""
    for t in total.values():
        worst, total_, some, more, n = t[i]
        row += f"{int(worst):11} {100 * some / n:8.2f}% {100 * more / n:7.2f}% {total_ / n:7.3f}"
    print(f"{i:2} {line.split()[0]:12}" + row)

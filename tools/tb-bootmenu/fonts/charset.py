#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Print every CJK character the menu can show: the sources' string literals,
plus a reserve for entry titles. The Source Han subset is cut from this list
(fonts/README.md)."""
import pathlib, re, sys
here = pathlib.Path(__file__).resolve().parent.parent
chars = set()
for f in sorted((here / "src").glob("*.rs")):
    chars |= {c for c in f.read_text() if "\u2e80" <= c <= "\u9fff" or "\uff00" <= c <= "\uffef"}
chars |= set("（）《》，。：；！？、" "完整系统镜像测试备份更新恢复安装工作娱乐游戏开发")
sys.stdout.write("".join(sorted(chars)))

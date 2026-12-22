# 平板语音识别（TB371FC，骁龙 870）

三个模型都在 CPU 上跑，普通话为主，中英混说也行。装好后不联网。

## 用法

```bash
./install.sh            # 装到 ~/asr，不要 root；先显示下载量再问，断了重跑会接着下
~/asr/bench.sh          # 测速：速度、内存峰值、识别文字
~/asr/listen.sh         # 麦克风实时字幕，Ctrl-C 停止
~/asr/bench.sh offline 我的.wav   # 转写自己的 16 位 WAV，建议 30 秒以内
```

- 下载约 474 MB，装好约占 700 MB。不要 SenseVoice 就加 `--no-sensevoice`，少下 163 MB。
- 字幕只在你运行时才听麦克风，声音和文字都不写进磁盘。
- 需要 Python 3.12-3.15；系统没有合适的，就自动下载一份独立 Python 放在 `~/asr`。
- 卸载：`rm -rf ~/asr`

## 模型

| 名字 | 模型 | 用途 | 样例错误（字/词） | 内存峰值 | RTF（平板实测，A77 两线程） |
|---|---|---|---|---|---|
| `stream` | X-ASR 中英流式 480ms int8 | 实时字幕 | 55/354 | 339 MB | 0.096 |
| `offline` | X-ASR 中英离线 int8 | 准确转写，首选 | 55/354 | 537 MB | 0.048 |
| `sense` | SenseVoice-Small int8 | 另支持粤、日、韩 | 90/354 | 481 MB | 0.061 |

- RTF 小于 1 就是快于实时，0.05 约等于 20 倍速。2026-12-23 在平板上测得，加载模型要 4-7 秒。
- 样例只有 4 段、74 秒，专挑快语速、绕口令和噪声，只能看能不能用，不能当准确率。
- 流式版几乎不断长句，标点也少；要好读的文字用 `offline`。

## NPU（以后用）

`npu/` 里是唤醒词“小云小云”网络，给 NPU 驱动做第一个完整测试。**还没在 NPU 上跑过**，字幕和转写也用不到它。

- `kws_pt.onnx`：INT8，16 个卷积（12 个 1x1，4 个 1x12 逐通道）加 ReLU。
- `kws_vectors.npz`：5 组 NHWC uint8 输入，和 CPU INT8 算出的输出。NPU 结果跟它对得上就算通过。
- 特征提取（80 维 fbank、拼帧、CMVN）和解码仍在 CPU。还要转成 NPU 认的格式，这步没做。

## 许可证

| 内容 | 来源 | 许可证 |
|---|---|---|
| X-ASR 两个模型 | [GilgameshWind/X-ASR-zh-en](https://huggingface.co/GilgameshWind/X-ASR-zh-en) | Apache-2.0 |
| SenseVoice-Small | [FunAudioLLM/SenseVoice](https://github.com/FunAudioLLM/SenseVoice)（阿里） | [FunASR 模型许可 1.1](https://github.com/modelscope/FunASR/blob/main/MODEL_LICENSE)：可用可改可分享，须注明出处、保留模型名；写明“仅作为参考和学习使用” |
| 小云小云唤醒词 | [ModelScope iic](https://modelscope.cn/models/iic/speech_charctc_kws_phone-xiaoyun)（阿里） | Apache-2.0，改动见 `npu/NOTICE` |
| sherpa-onnx 2.0.4 | [k2-fsa](https://github.com/k2-fsa/sherpa-onnx) | Apache-2.0 |
| numpy 2.5.5 | [PyPI](https://pypi.org/project/numpy/) | BSD-3-Clause 等 |
| 4 段测试音频 | [Qwen3-ASR 博客](https://qwen.ai/blog?id=qwen3asr)，经 sherpa-onnx 作者的 Hugging Face 页下载 | 没写明许可证，只在本机测试用，不要转发 |

# SPDX-License-Identifier: AGPL-3.0-only
"""由 bench.sh / listen.sh 调用。"""
import os, queue, re, resource, shutil, signal, subprocess, sys, threading, time, unicodedata, wave
import numpy as np, sherpa_onnx as so
H = os.environ['ASR_HOME']; SR = 16000
XS = H + '/models/sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05/'
XO = H + '/models/sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03/'
SV = H + '/models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17/'
CO = H + '/models/cohere-transcribe-2.0-Q4_K_M.gguf'
NAME = {'stream': 'X-ASR 流式 480ms', 'offline': 'X-ASR 离线', 'sense': 'SenseVoice-Small', 'cohere': 'Cohere Transcribe 2.0'}
# 参考文本来自样例音频自带的 transcript.txt
REF = {
 'fast1.wav': '蹦出来之后，左手、右手接一个慢动作，右边再直接拉到这上面之后，直接拉到这个轮胎上，上边再接过去之后，然后上边再直接拉到这个位置了之后，右边再直接这个位置接倒过去的之后，再倒一下，然后右边再直接抓住这个上边了之后，直接从这边上边过去了之后，直接抓住这个树杈，然后这个位置直接倒到这个树杈',
 'raokouling.wav': '广西壮族自治区爱吃红鲤鱼与绿鲤鱼与驴的出租车司机，拉着苗族土家族自治州爱喝自制的刘奶奶榴莲牛奶的骨质疏松症患者，遇见别着喇叭的哑巴，打败咬死山前四十四棵紫色柿子树的四十四只石狮子之后，碰到年年恋牛娘的牛郎，念着灰黑灰化肥发黑会挥发，走出香港官方网站设置组，到广西壮族自治区首府南宁市民族医院就医。',
 'noise2.wav': '拨号，请再说一次，请说出您要拨打的号码。幺三五八幺八八七五七。一三五八二八八八幺八八。纠正纠正。九六九。纠正纠正，不是九六。',
 'f1_noise.wav': 'Okay, Charles. It looks like we have a problem with the radio. What happened? Yeah, someone spilled water on their machine. I uh, yeah. Charles, can you hear us? Mamma mia.'}

def load(kind, nt):
    O = so.OfflineRecognizer
    if kind == 'stream':
        return so.OnlineRecognizer.from_transducer(tokens=XS+'tokens.txt', encoder=XS+'encoder.int8.onnx', decoder=XS+'decoder.onnx', joiner=XS+'joiner.int8.onnx', num_threads=nt,
            enable_endpoint_detection=True, rule1_min_trailing_silence=2.4, rule2_min_trailing_silence=1.0, rule3_min_utterance_length=30)
    if kind == 'offline':
        return O.from_transducer(tokens=XO+'tokens.txt', encoder=XO+'encoder-epoch-99-avg-1.int8.onnx', decoder=XO+'decoder-epoch-99-avg-1.onnx', joiner=XO+'joiner-epoch-99-avg-1.int8.onnx', num_threads=nt)
    if kind == 'sense':
        return O.from_sense_voice(model=SV+'model.int8.onnx', tokens=SV+'tokens.txt', num_threads=nt, use_itn=True)
    if kind == 'cohere': return Cohere(nt)
    sys.exit('模型只能是 stream | offline | sense | cohere')

class Cohere:
    """只能整句转写。固定用 CPU：GPU 要改过的 Mesa，还会卡桌面，见 docs/asr-gpu.md"""
    def __init__(s, nt):
        if not os.path.exists(CO): sys.exit('没装 Cohere，先运行 install.sh --cohere')
        free = next(int(l.split()[1]) for l in open('/proc/meminfo') if l.startswith('MemAvailable')) // 1024
        if free < 3100: sys.exit(f'可用内存只有 {free} MB，Cohere 要用 1.6 GB，至少留 1.5 GB 给系统')
        os.environ['VK_DRIVER_FILES'] = '/dev/null'  # 不碰 GPU 驱动
        import transcribe_cpp as tc
        tc.set_log_callback(lambda level, text: None)
        s.m = tc.Model(CO, backend='cpu'); s.s = s.m.session(n_threads=nt)
    def text(s, sr, a):
        if sr != SR: n = int(len(a) * SR / sr); a = np.interp(np.arange(n) * sr / SR, np.arange(len(a)), a).astype(np.float32)
        return s.s.run(a, timestamps='none').text.strip()

def read(p):
    with wave.open(p) as w:
        if w.getsampwidth() != 2: sys.exit(p + ': 只支持 16 位 WAV')
        a = np.frombuffer(w.readframes(w.getnframes()), np.int16).reshape(-1, w.getnchannels()).mean(1)
        return w.getframerate(), (a / 32768).astype(np.float32)

Z = r'\u3000-\u303f\u3400-\u9fff\uff00-\uffef'
def clean(t): return re.sub(rf'(?<=[{Z}])\s+(?=[{Z}])|(?<=[，。？！、；：])\s+', '', t).strip()
def units(t): return re.findall(r"[\u3400-\u9fff]|[a-z0-9']+", t.lower())
def errs(a, b):
    d = list(range(len(b) + 1))
    for i, x in enumerate(a, 1):
        p, d[0] = d[0], i
        for j, y in enumerate(b, 1): p, d[j] = d[j], min(d[j] + 1, d[j-1] + 1, p + (x != y))
    return d[-1]

class Live:
    """流式识别: feed() 喂声音，返回 (当前这句, 是否说完)"""
    def __init__(s, r): s.r, s.s, s.sr = r, r.create_stream(), SR
    def step(s):
        while s.r.is_ready(s.s): s.r.decode_stream(s.s)
        t, end = clean(s.r.get_result(s.s)), s.r.is_endpoint(s.s)
        if end: s.r.reset(s.s)
        return t, end
    def feed(s, sr, a): s.sr = sr; s.s.accept_waveform(sr, a); return s.step()
    def finish(s):
        s.s.accept_waveform(s.sr, np.zeros(s.sr, np.float32)); s.s.input_finished(); return s.step()

def bench(kind, nt, files):
    t0 = time.monotonic(); r = load(kind, nt)
    print(f'\n=== {NAME[kind]}  线程 {nt}  加载 {time.monotonic()-t0:.1f} s')
    if not files: files = [XS+'test_wavs/0.wav', XS+'test_wavs/1.wav', XO+'test_wavs/2.wav'] + [H+'/samples/'+n for n in REF]
    T = A = E = N = 0
    for f in files:
        sr, a = read(f); t = time.monotonic()
        if kind == 'stream':
            L, out = Live(r), []
            for i in range(0, len(a), sr // 10):
                x, end = L.feed(sr, a[i:i + sr//10])
                if end: out.append(x)
            x = clean(' '.join(out + [L.finish()[0]]))
        elif kind == 'cohere': x = r.text(sr, a)
        else:
            s = r.create_stream(); s.accept_waveform(sr, a); r.decode_stream(s); x = clean(s.result.text)
        e, dur, n = time.monotonic() - t, len(a) / sr, os.path.basename(f); T += e; A += dur; c = ''
        if n in REF and f.startswith(H+'/samples/'):
            u = units(REF[n]); k = errs(u, units(x)); E += k; N += len(u); c = f'  错 {k}/{len(u)}'
        print(f'[{n} {dur:.1f} s  RTF {e/dur:.3f}{c}] {x}', flush=True)
    print(f'--- {NAME[kind]}: 总 RTF {T/A:.3f}（小于 1 即快于实时）  内存峰值 {resource.getrusage(resource.RUSAGE_SELF).ru_maxrss/1024:.0f} MB' + (f'  错误 {E}/{N}' if N else ''))

def listen(nt, args):
    co = None
    if args[0] == '--cohere':  # 每说完一句，再用 Cohere 重写一遍；忙不过来就跳过这句
        args = args[1:]; co = load('cohere', 3); jobs = queue.Queue(2); seg = []; n2 = 0
        def second():
            while (j := jobs.get()) is not None:
                try: print('\r\033[K' * tty + f'  [{j[0]}] ' + co.text(*j[1:]), flush=True)
                except Exception as e: print(f'  [{j[0]}] Cohere 出错: {e}', file=sys.stderr)
        worker = threading.Thread(target=second, daemon=True)
    L = Live(load('stream', nt)); q = queue.Queue(); tty = sys.stdout.isatty(); p = None
    if co: worker.start()
    def again(sr):  # 刚说完的一句交给第二遍
        nonlocal n2
        n2 += 1
        try: jobs.put_nowait((n2, sr, np.concatenate(seg)))
        except queue.Full: print(f'  [{n2}] 跳过', file=sys.stderr)
    if args[0] == '--':
        p = subprocess.Popen(args[1:], stdout=subprocess.PIPE, stdin=subprocess.DEVNULL)
        def pump():
            while b := p.stdout.read(3200): q.put(np.frombuffer(b[:len(b)//2*2], np.int16).astype(np.float32) / 32768)
            q.put(None)
        sr = SR
    else:
        sr, a = read(args[0]); a = np.concatenate([a, np.zeros(2*sr, np.float32)])
        def pump():
            t = time.monotonic(); n = sr // 10
            for i in range(0, len(a), n):
                time.sleep(max(0, t + (i + n) / sr - time.monotonic())); q.put(a[i:i+n])
            q.put(None)
    def width(c): return 2 if unicodedata.east_asian_width(c) in 'WF' else 1
    def mark(): return f'[{n2 + 1}] ' if co else ''
    def show(t, end):
        if not tty:
            if end and t: print(mark() + t, flush=True)
            return
        if not end:  # 只留放得下一行的末尾
            room, k = shutil.get_terminal_size().columns - 1, len(t)
            while k and (room := room - width(t[k-1])) >= 0: k -= 1
            t = t[k:]
        if end and t: t = mark() + t
        if t or not end: print('\r\033[K' + t, end='\n' if end else '', flush=True)
    print('在听…… Ctrl-C 停止' if p else '模拟播放……', file=sys.stderr)
    threading.Thread(target=pump, daemon=True).start(); warned = False; last = None; heard = False
    try:
        while (x := q.get()) is not None:
            heard = True
            if q.qsize() > 30 and not warned: warned = True; print('\n（处理跟不上，字幕会落后）', file=sys.stderr)
            now = L.feed(sr, x)
            if co: seg.append(x)
            if now != last: show(*now); last = now
            if co and now[1]:
                if now[0]: again(sr)
                seg.clear()
        t = L.finish()[0]; show(t, True)
        if co:
            if t: again(sr)
            jobs.put(None); worker.join()
        if p and (p.wait() or not heard): sys.exit(f'录音程序退出（代码 {p.returncode}），请检查麦克风')
    except KeyboardInterrupt:
        signal.signal(signal.SIGINT, signal.SIG_IGN); show(L.finish()[0], True)
    finally:
        if p and p.poll() is None: p.terminate(); p.wait()

if __name__ == '__main__':
    if sys.argv[1] == 'bench': bench(sys.argv[2], int(sys.argv[3]), sys.argv[4:])
    else: listen(int(sys.argv[2]), sys.argv[3:])

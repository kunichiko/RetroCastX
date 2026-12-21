#!/usr/bin/env python3
"""音声キャプチャモジュールのユニットシミュレーション。

- I2sCapture: PCM1808のI2S出力(24bit, MSBファースト, LRCKエッジ+1BCK遅れ)を
  忠実にモデル化した波形を食わせ、上位16bitのL/Rペアが取れることを確認
- SpdifDecoder: 32k〜192kHz の BMC 波形を 135MHz の "spdif" ドメインで食わせ、
  sys 側に出た L/R ペアがビット一致することと rate_hz を確認する。
  受信モジュールのパルス幅の歪みと、途中でのレート切替も試す

実行: .venv/bin/python sim_audio.py
"""
import random
import sys

from migen import *
from migen.sim import run_simulation

from retrocastx_audio import I2sCapture, SpdifDecoder


# --- I2S ----------------------------------------------------------------------

class I2sDut(Module):
    def __init__(self):
        self.bck = Signal()
        self.lrck = Signal()
        self.dout = Signal()
        self.submodules.cap = I2sCapture(self.bck, self.lrck, [self.dout])


def i2s_adc_model(dut, samples):
    """PCM1808モデル: DUTのフレームカウンタを鏡映しにしてDOUTを駆動する。

    24bit出力(上位16bit=テスト値、下位8bit=0xA5でゴミを模擬)。
    スロットsのビットはBCK立ち下がり後に変化する実デバイスに合わせ、
    「次サイクルのcnt」に対応するビットを常時出力する。
    """
    idx = 0
    while idx < len(samples):
        # 生成器の書き込みは「現サイクル終端のクロックエッジ」で取り込まれるため、
        # 現在のcnt値のスロットに対応するビットをそのまま出す
        c = (yield dut.cap.cnt) & 0xFF
        half = (c >> 7) & 1
        slot = (c >> 2) & 31
        l, r = samples[idx]
        word24 = ((r if half else l) << 8) | 0xA5
        if 1 <= slot <= 24:
            bit = (word24 >> (24 - slot)) & 1
        else:
            bit = 0
        yield dut.dout.eq(bit)
        if c == 255:
            idx += 1
        yield


def i2s_collector(dut, out, n):
    src = dut.cap.sources[0]
    yield src.ready.eq(1)
    cycles = 0
    while len(out) < n and cycles < 300 * 256:
        if (yield src.valid):
            d = yield src.data
            out.append((d & 0xFFFF, d >> 16))
        yield
        cycles += 1


def test_i2s():
    dut = I2sDut()
    samples = [(0x1234, 0xABCD), (0x0000, 0xFFFF), (0x8001, 0x7FFE),
               (0x5555, 0xAAAA), (0xDEAD, 0xBEEF)] * 3
    got = []
    run_simulation(dut, {"aud": [i2s_adc_model(dut, samples + samples[:2])],
                         "sys": [i2s_collector(dut, got, len(samples))]},
                   clocks={"sys": 10, "aud": 20})
    # 先頭は起動時の不完全フレームがあり得るので、既知列がどこかに現れることを確認
    flat = got
    target = samples[1:-1]
    ok = any(flat[i:i + len(target)] == target
             for i in range(max(1, len(flat) - len(target) + 1)))
    assert ok, "I2S sequence not found: got %s" % [
        ("%04x" % l, "%04x" % r) for l, r in flat[:8]]
    print("I2S: OK — %d frames captured, sequence bit-exact" % len(flat))


# --- S/PDIF -------------------------------------------------------------------

PRE_B = [3, 1, 1, 3]   # 左ch(ブロック先頭)
PRE_M = [3, 3, 1, 1]   # 左ch
PRE_W = [3, 2, 1, 2]   # 右ch


def bmc_subframe(preamble, audio16):
    """1サブフレームのパルス幅列(UI単位)を返す。スロット4..31、音声はスロット12..27。"""
    bits = [0] * 8                      # スロット4..11(aux+下位4bit)=0
    bits += [(audio16 >> i) & 1 for i in range(16)]  # LSBファースト
    bits += [0] * 4                      # V,U,C,P=0 (パリティ無視のv0デコーダ)
    runs = list(preamble)
    for b in bits:
        if b:
            runs += [1, 1]
        else:
            runs += [2]
    # 連続する同レベル区間の結合: BMCはセル境界で必ず遷移するので、
    # ビット列から作ったrunsはそのままパルス幅列になる(結合は起きない)
    return runs


FAST_HZ = 135e6          # 実機の "spdif" ドメイン(3×sys)
SIM_SYS_HZ = 3000        # rate_hz の「1秒」をシミュレーションで回せる長さに縮める
                         # (sys 3000 サイクル = spdif 9000 サイクル)


def spdif_waveform(frames, ui_cycles, pwd=0.0, start_level=1):
    """(L,R)列 → spdifサイクル単位の(レベル, 幅)列。

    非整数UIは誤差蓄積で再現する。pwd は受信モジュールのパルス幅の歪み
    (High が pwd サイクル伸び、Low が同じだけ縮む)。
    """
    runs_ui = []
    for i, (l, r) in enumerate(frames):
        pre = PRE_B if i == 0 else PRE_M
        runs_ui += bmc_subframe(pre, l)
        runs_ui += bmc_subframe(PRE_W, r)
    level = start_level
    acc = 0.0
    out = []
    pos = 0
    for ui in runs_ui:
        acc += ui * ui_cycles + (pwd if level else -pwd)
        width = round(acc) - pos
        pos += width
        out.append((level, width))
        level ^= 1
    return out


def spdif_driver(dut, waveform, idle=0):
    for _ in range(idle):
        yield
    for level, width in waveform:
        yield dut.pad.eq(level)
        for _ in range(width):
            yield
    yield dut.pad.eq(0)
    yield


def spdif_collector(dut, out, rates, max_cycles):
    """sys ドメイン側: 復号結果と、rate_hz が変わるたびの値を集める。"""
    yield dut.dec.source.ready.eq(1)
    last = None
    for _ in range(max_cycles):
        if (yield dut.dec.source.valid):
            d = yield dut.dec.source.data
            out.append((d & 0xFFFF, d >> 16))
        r = yield dut.dec.rate_hz
        if r != last:
            rates.append(r)
            last = r
        yield


class SpdifDut(Module):
    def __init__(self, **kw):
        self.pad = Signal()
        self.submodules.dec = SpdifDecoder(self.pad, sys_clk_freq=SIM_SYS_HZ,
                                           fast_clk_freq=FAST_HZ, **kw)


def _contains(got, target):
    return any(got[i:i + len(target)] == target
               for i in range(max(1, len(got) - len(target) + 1)))


def run_spdif(fs_list, n_frames=16, pwd=0.0, seed=7):
    """fs_list のレートを順に続けて流し、最後のレートの後半が復号できたかを返す。"""
    rnd = random.Random(seed)
    wave = []
    tail = None
    level = 1
    for fs in fs_list:
        frames = [(rnd.randrange(65536), rnd.randrange(65536))
                  for _ in range(n_frames)]
        w = spdif_waveform(frames, FAST_HZ / (128 * fs), pwd, level)
        level = w[-1][0] ^ 1
        wave += w
        tail = frames[n_frames // 2:-1]
    dut = SpdifDut()
    got, rates = [], []
    total = sum(w for _, w in wave) + 2000
    run_simulation(dut, {"spdif": [spdif_driver(dut, wave, idle=50)],
                         "sys": [spdif_collector(dut, got, rates, total // 3)]},
                   clocks={"spdif": 2, "sys": 6})
    return got, tail, rates


def test_spdif_rates():
    for fs in (32000, 44100, 48000, 88200, 96000, 176400, 192000):
        got, tail, _ = run_spdif([fs])
        assert _contains(got, tail), "S/PDIF %d Hz: 後半が復号できない(%d フレーム)" % (
            fs, len(got))
        print("S/PDIF %6d Hz: OK — %d frames, bit-exact" % (fs, len(got)))


def test_spdif_rate_hz():
    """rate_hz は sys の「1秒」(ここでは 3000 サイクル = spdif 9000 サイクル)に
    sys へ渡ったフレーム数。192kHz なら 1窓 12.8 フレーム。"""
    got, _, rates = run_spdif([192000], n_frames=48)
    want = 3 * SIM_SYS_HZ * 192000 / FAST_HZ
    assert len(rates) >= 3 and abs(rates[-1] - want) <= 1, \
        "rate_hz の推移 %s(期待 %.1f)" % (rates, want)
    print("S/PDIF rate_hz: OK — 推移 %s(期待 %.1f/窓)" % (rates, want))


def test_spdif_pwd():
    """受信モジュールのパルス幅の歪み(High が伸び Low が縮む)に耐えること。
    192kHz の 1UI は 40.7ns。物差しを極性ごとに持つので ±22ns まで通る
    (±26ns で落ちる。平均1本の物差しだった版は ±12ns で落ちた)。"""
    for fs, pwd_ns in ((192000, 20.0), (96000, 40.0), (44100, 100.0)):
        got, tail, _ = run_spdif([fs], pwd=pwd_ns * 1e-9 * FAST_HZ)
        assert _contains(got, tail), "S/PDIF %d Hz, PWD %gns: 復号できない" % (
            fs, pwd_ns)
        print("S/PDIF %6d Hz PWD ±%gns: OK" % (fs, pwd_ns))


def test_spdif_switch():
    """途中でレートが変わっても(48k → 192k → 44.1k)次の窓で追い付くこと。"""
    got, tail, _ = run_spdif([48000, 192000, 44100])
    assert _contains(got, tail), "S/PDIF レート切替後に復号できない"
    print("S/PDIF 48k→192k→44.1k: OK")


HIST_EDGES = 1500


def run_hist(fs, pwd_ns, n_frames=40, seed=3):
    """パルス幅分布の診断(hist=True)を、物差しが合ってから1回数えて全部読む。"""
    rnd = random.Random(seed)
    frames = [(rnd.randrange(65536), rnd.randrange(65536))
              for _ in range(n_frames)]
    wave = spdif_waveform(frames, FAST_HZ / (128 * fs),
                          pwd_ns * 1e-9 * FAST_HZ)
    dut = SpdifDut(hist=True, hist_edges=HIST_EDGES)
    res = {}

    def reader():
        dec = dut.dec
        for _ in range(2000):           # 256エッジの窓が1回回って物差しが合うまで
            yield
        yield dec.hist_arm.eq(1)
        yield
        yield dec.hist_arm.eq(0)
        for _ in range(20):             # 数え始める(done が落ちる)のを待つ
            yield
        while not ((yield dec.hist_stat) & 1):
            yield
        bins = []
        for i in range(128):
            yield dec.hist_idx.eq(i)
            for _ in range(8):
                yield
            bins.append((yield dec.hist_count))
        st = yield dec.hist_stat
        res.update(bins=bins, t_h=(st >> 8) & 0xFF, t_l=(st >> 16) & 0xFF,
                   n_pre=(yield dec.hist_n_pre), n_sub=(yield dec.hist_n_sub),
                   e_cell=(yield dec.hist_e_cell), e_pre=(yield dec.hist_e_pre))

    run_simulation(dut, {"spdif": [spdif_driver(dut, wave, idle=50)],
                         "sys": [reader()]},
                   clocks={"spdif": 2, "sys": 6})
    return res, wave


def test_spdif_hist():
    """パルス幅分布: 数えた本数が窓の本数と一致し、山が 1/2/3UI に立つこと。
    エラーが無い波形ではエラー0、落ちる歪みでは数えること。"""
    ui = FAST_HZ / (128 * 192000)
    res, _ = run_hist(192000, 0.0)
    bins = res["bins"]
    assert sum(bins) == HIST_EDGES, "本数 %d ≠ %d" % (sum(bins), HIST_EDGES)
    for lvl in (0, 1):
        for w in range(64):
            c = bins[lvl * 64 + w]
            if c:
                assert any(abs(w - k * ui) < 1.01 for k in (1, 2, 3)), \
                    "幅 %d(lvl %d)に %d 本: 1/2/3UI のどれでもない" % (w, lvl, c)
    assert res["e_cell"] == 0 and res["e_pre"] == 0, res
    assert 0 <= res["n_pre"] - res["n_sub"] <= 1, res
    assert abs(res["t_h"] - 3 * ui) < 1.01 and abs(res["t_l"] - 3 * ui) < 1.01, res
    print("S/PDIF hist 192k: OK — 本数 %d, プリアンブル %d / サブフレーム %d, "
          "3UI %d/%d" % (sum(bins), res["n_pre"], res["n_sub"],
                         res["t_h"], res["t_l"]))

    # 歪み ±20ns: High の山が右へ、Low の山が左へずれる(エラーは出ない)
    res, _ = run_hist(192000, 20.0)
    hi = [w for w in range(64) if res["bins"][64 + w]]
    lo = [w for w in range(64) if res["bins"][w]]
    assert min(hi) > min(lo) + 3, (hi, lo)
    assert res["e_cell"] == 0 and res["e_pre"] == 0, res
    print("S/PDIF hist 192k ±20ns: OK — High %s / Low %s" % (hi, lo))

    # 歪み ±30ns(デコーダが落ちる): 落としたことが数に出る
    res, _ = run_hist(192000, 30.0)
    lost = res["n_pre"] - res["n_sub"]
    assert lost > 1 or res["e_cell"] or res["e_pre"], res
    print("S/PDIF hist 192k ±30ns: OK — 落としたサブフレーム %d, "
          "e_cell %d, e_pre %d" % (lost, res["e_cell"], res["e_pre"]))

    # 1〜3 サイクルのグリッチが続く(同じ番地のエッジが 2 サイクルおき)。
    #   読み-足し-書きの転送が効いていれば、1本も取りこぼさない
    pat = [1, 1, 1, 1, 2, 1, 3, 1, 1, 2, 2, 3, 3, 1]
    wave = [(i & 1, pat[i % len(pat)]) for i in range(4000)]
    dut = SpdifDut(hist=True, hist_edges=1000)
    got = {}

    def reader():
        dec = dut.dec
        yield dec.hist_arm.eq(1)
        yield
        yield dec.hist_arm.eq(0)
        for _ in range(20):
            yield
        while not ((yield dec.hist_stat) & 1):
            yield
        bins = []
        for i in range(128):
            yield dec.hist_idx.eq(i)
            for _ in range(8):
                yield
            bins.append((yield dec.hist_count))
        got["bins"] = bins

    run_simulation(dut, {"spdif": [spdif_driver(dut, wave)], "sys": [reader()]},
                   clocks={"spdif": 2, "sys": 6})
    nz = {i: v for i, v in enumerate(got["bins"]) if v}
    assert sum(nz.values()) == 1000, nz
    assert all((i & 63) in (1, 2, 3) for i in nz), nz
    print("S/PDIF hist グリッチ列: OK — %s" % nz)


if __name__ == "__main__":
    if sys.argv[1:] == ["hist"]:
        test_spdif_hist()
        sys.exit(0)
    test_i2s()
    test_spdif_rates()
    test_spdif_rate_hz()
    test_spdif_pwd()
    test_spdif_switch()
    test_spdif_hist()
    print("all audio unit sims passed")

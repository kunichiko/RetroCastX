#!/usr/bin/env python3
"""S/PDIF 信号源(retrocastx_spdif_gen.py)のシミュレーション。

1. 送信だけを回し、出力を Python の BMC 復号器で読む。プリアンブルの種類、
   BMC の規則(セルの頭で必ず反転)、パリティ、チャネルステータス(レートと語長)、
   音声(正弦波を語長で切った値)を確かめる
2. 送信を受信(retrocastx_audio.SpdifDecoder)へつなぐ。クロック比は実機と同じ
   (48k 系 49.17MHz : 135MHz ≒ 11 : 4、44.1k 系 45.15MHz : 135MHz ≒ 12 : 4)。
   受信の上位16bit が送った音声の上位16bit と一致することを確かめる

実行: .venv/bin/python sim_spdif_gen.py
"""
from migen import *
from migen.sim import run_simulation

from retrocastx_spdif_gen import (SpdifTx, RATES, BITS, FAMILY, UI_DIV, FS_CODE,
                                  WL_CODE, CS_BYTE0, TONE_L_HZ, TONE_R_HZ, LUT_BITS,
                                  sine_table)
from retrocastx_audio import SpdifDecoder


SINE = sine_table()


def expected(rate, bits, n, tone_hz):
    step = round(tone_hz * (1 << 32) / rate)
    mask = ((1 << bits) - 1) << (24 - bits)
    return [SINE[((k * step) & 0xFFFFFFFF) >> (32 - LUT_BITS)] & mask for k in range(n)]


def contains(seq, target):
    return any(seq[i:i + len(target)] == target
               for i in range(max(1, len(seq) - len(target) + 1)))


# --- 1. 送信だけ ---------------------------------------------------------------

def bmc_decode(levels, div):
    """1クロックごとのレベル列 → サブフレームの列 [(種類, 28bit)]。

    UI の中央で読む。プリアンブルは「直前のレベル」と排他的論理和を取った形で
    判別する。BMC の規則違反(セルの頭で反転しない)は例外にする。
    """
    # 送信の開始(最初のエッジ)から UI 単位に区切る
    start = next(i for i in range(1, len(levels)) if levels[i] != levels[i - 1])
    ui = [levels[i] for i in range(start + div // 2, len(levels), div)]
    pats = {(1, 1, 1, 0, 1, 0, 0, 0): "B", (1, 1, 1, 0, 0, 0, 1, 0): "M",
            (1, 1, 1, 0, 0, 1, 0, 0): "W"}
    out = []
    i = 0
    prev = 0                                  # 送信は 0 から始まる
    while i + 64 <= len(ui):
        pre = tuple(u ^ prev for u in ui[i:i + 8])
        if pre not in pats:
            raise AssertionError("プリアンブルが読めない UI %d: %s" % (i, pre))
        word = 0
        last = ui[i + 7]
        for s in range(28):
            a, b = ui[i + 8 + 2 * s], ui[i + 9 + 2 * s]
            if a == last:
                raise AssertionError("セルの頭で反転していない UI %d" % (i + 8 + 2 * s))
            word |= int(a != b) << s
            last = b
        out.append((pats[pre], word))
        prev = ui[i + 63]
        i += 64
    return out


class TxDut(Module):
    def __init__(self, family):
        self.submodules.tx = SpdifTx(family)


def run_tx(rate, bits, n_ui_cycles):
    fam = FAMILY[rate]
    dut = TxDut(fam)
    levels = []

    def gen():
        yield dut.tx.rate_sel.eq(RATES.index(rate))
        yield dut.tx.bits_sel.eq(BITS.index(bits))
        for _ in range(n_ui_cycles):
            levels.append((yield dut.tx.out))
            yield

    run_simulation(dut, gen())
    return levels


def check_tx(rate, bits, frames, check_cs):
    div = UI_DIV[rate]
    levels = run_tx(rate, bits, (frames + 2) * 128 * div)
    subs = bmc_decode(levels, div)
    # パリティ(スロット4..31 で偶数)
    for k, (_, w) in enumerate(subs):
        assert bin(w).count("1") % 2 == 0, "パリティ違反 サブフレーム %d" % k
    # 左右の並び(B/M の次は W)
    kinds = [k for k, _ in subs]
    for a, b in zip(kinds, kinds[1:]):
        assert (a in "BM") == (b == "W"), "左右の並びが崩れた: %s" % kinds[:8]
    # 音声(最初の1フレームは設定を取り込む前なので捨てる)
    left = [w & 0xFFFFFF for k, w in subs if k != "W"]
    right = [w & 0xFFFFFF for k, w in subs if k == "W"]
    want_l = expected(rate, bits, len(left) + 2, TONE_L_HZ)
    want_r = expected(rate, bits, len(right) + 2, TONE_R_HZ)
    assert contains(want_l, left[2:]), "左の音声が違う %s" % [hex(x) for x in left[:4]]
    assert contains(want_r, right[2:]), "右の音声が違う"
    # V=0, U=0
    assert all(((w >> 24) & 3) == 0 for _, w in subs), "V/U が 0 でない"
    if check_cs:
        b = kinds.index("B")
        cbits = [(w >> 26) & 1 for k, w in subs[b::2][:192]]
        assert len(cbits) == 192, "1ブロック分読めていない(%d)" % len(cbits)
        cs = [sum(cbits[8 * j + i] << i for i in range(8)) for j in range(24)]
        want = [CS_BYTE0, 0, 0, FS_CODE[rate], WL_CODE[bits]] + [0] * 19
        assert cs == want, "チャネルステータス %s 期待 %s" % (cs[:6], want[:6])
        # 右chも同じ
        rbits = [(w >> 26) & 1 for k, w in subs[b + 1::2][:192]]
        assert rbits == cbits, "右chのチャネルステータスが左と違う"
    print("送信 %6d Hz %2dbit: OK — %d サブフレーム%s" % (
        rate, bits, len(subs), "、チャネルステータス一致" if check_cs else ""))


def test_tx():
    # 1ブロック(192フレーム)まで回してチャネルステータスを見るのは UI が短いものだけ
    check_tx(192000, 24, 200, True)
    check_tx(176400, 16, 200, True)
    check_tx(96000, 20, 200, True)
    check_tx(32000, 16, 12, False)
    check_tx(44100, 20, 12, False)
    check_tx(48000, 24, 12, False)


# --- 2. 送信 → 受信 -------------------------------------------------------------

class LoopDut(Module):
    def __init__(self, family):
        self.submodules.tx = ClockDomainsRenamer("tx")(SpdifTx(family))
        self.submodules.dec = SpdifDecoder(self.tx.out, sys_clk_freq=3000,
                                           fast_clk_freq=135e6)


def check_loop(rate, bits, frames):
    fam = FAMILY[rate]
    tx_period = 11 if fam == 0 else 12          # spdif = 4
    dut = LoopDut(fam)
    got = []
    tx_cycles = frames * 128 * UI_DIV[rate]

    def cfg():
        yield dut.tx.rate_sel.eq(RATES.index(rate))
        yield dut.tx.bits_sel.eq(BITS.index(bits))
        for _ in range(tx_cycles):
            yield

    def collect():
        yield dut.dec.source.ready.eq(1)
        for _ in range(tx_cycles * tx_period // 12):
            if (yield dut.dec.source.valid):
                d = yield dut.dec.source.data
                got.append((d & 0xFFFF, d >> 16))
            yield

    run_simulation(dut, {"tx": [cfg()], "sys": [collect()]},
                   clocks={"tx": tx_period, "spdif": 4, "sys": 12})
    n = frames + 4
    want = list(zip([x >> 8 for x in expected(rate, bits, n, TONE_L_HZ)],
                    [x >> 8 for x in expected(rate, bits, n, TONE_R_HZ)]))
    tail = got[len(got) // 2:]
    assert len(tail) >= 4 and contains(want, tail), \
        "送信→受信 %d Hz %dbit: 一致しない(%d フレーム) %s" % (
            rate, bits, len(got), [("%04x" % l, "%04x" % r) for l, r in got[:4]])
    print("送信→受信 %6d Hz %2dbit: OK — %d フレームが上位16bit一致" % (
        rate, bits, len(got)))


def test_loop():
    check_loop(192000, 24, 40)
    check_loop(176400, 20, 40)
    check_loop(96000, 16, 30)
    check_loop(44100, 24, 24)


if __name__ == "__main__":
    test_tx()
    test_loop()
    print("all spdif gen sims passed")

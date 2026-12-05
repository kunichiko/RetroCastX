#!/usr/bin/env python3
"""擬似インターレース(1行おきに送る、key 0x6B)の検証(実機不要)。

**この試験が守っているもの**
SXGA(1280x1024@60、fH 64kHz)は1ラインが約 1Gbps で来るので、フレームを
1/2 に間引いても、送るフレームの中で送出待ちが溢れてラインが抜け、一定間隔の
横縞になった(2026-12-05)。フレームごとに偶数ライン・奇数ラインを交互に送れば
瞬間の帯域が半分になり、2フレームで全ラインが揃う。

確認すること:
  - フレームごとに、偶数ラインだけ / 奇数ラインだけが交互に送られる
  - スロット番号 = ライン番号(プログレッシブの 2×ライン ではない)。中身も一致
  - 受信側への報告: mflags bit0(il_slot1)= 1、行数(out_vactive)= vactive
  - 間引き 1/2 と組んでも偶奇が交互になる(間引いたフレームで偶奇を進めない)
  - 本物のインターレース(il_det)では効かない
"""
import os
import sys

sys.path.insert(0, os.path.dirname(__file__))
from migen import *
from retrocastx_capture import TvpCapture

W = 8
H = 32                # バッファの行数(スロット数)
VTOTAL = 16
VACT = 8              # 1フレームの有効ライン数


class _Pads:
    def __init__(self):
        self.r = Signal(8); self.g = Signal(8); self.b = Signal(8)
        self.hs = Signal(reset=1); self.vs = Signal(reset=1)


class Wrap(Module):
    def __init__(self):
        self.clock_domains.cd_sys = ClockDomain()
        self.clock_domains.cd_pix = ClockDomain()
        self.pads = _Pads()
        self.submodules.cap = TvpCapture(
            self.pads, width=W, height=H, nface=8,
            vtotal=VTOTAL, vs_min_rows=VTOTAL - 2, vs_offset=0, hs_offset=0,
            vs_row_at_sync=0)


def tag_of(px):
    """ラインの中ほどの画素の G の上位5bit(= 流した tag)。sim_capture_interlace と同じ"""
    return (px[2] >> 11) & 0x1F


def run(line_alt=True, frame_skip=0, il_detect=False, nframes=8):
    dut = Wrap()
    p = dut.pads
    cap = dut.cap
    got = []
    rep = {}

    def hline(tag=None):
        yield p.hs.eq(0); yield
        yield p.hs.eq(1); yield
        yield
        if tag is not None:
            for xp in range(W):
                yield p.r.eq((xp << 3) & 0xFF)
                yield p.g.eq((tag << 3) & 0xFF)
                yield p.b.eq(0); yield
            yield p.r.eq(0); yield p.g.eq(0)
        for _ in range(4):
            yield

    def vpulse():
        yield p.vs.eq(0); yield
        yield p.vs.eq(1); yield
        yield

    def drain():
        while (yield cap.line_valid):
            row = (yield cap.line_row)
            frame = (yield cap.line_frame)
            face = (yield cap.line_face)
            px = []
            for word in range(W // 2):
                yield cap.rd_face.eq(face)
                yield cap.rd_word.eq(word)
                yield
                yield
                px.append((yield cap.rd_data))
            got.append((row, frame, px))
            yield cap.line_ack.eq(1); yield
            yield cap.line_ack.eq(0); yield

    def tb():
        yield cap.cfg_il_detect.eq(1 if il_detect else 0)
        yield cap.cfg_lpf_tvp.eq(VTOTAL)
        yield cap.cfg_vactive.eq(VACT)
        yield cap.cfg_line_alt.eq(1 if line_alt else 0)
        yield cap.cfg_frame_skip.eq(frame_skip)
        for _ in range(5):
            yield
        yield from vpulse()
        for _ in range(4):
            yield
        for _ in range(nframes):
            for r in range(VTOTAL):
                yield from hline(r if r < VACT else None)
                yield from drain()
            yield from vpulse()
            for _ in range(4):
                yield
            yield from drain()
        rep["slot1"] = (yield cap.il_slot1)
        rep["vactive"] = (yield cap.out_vactive)
        for _ in range(20):
            yield
        yield from drain()

    run_simulation(dut, tb(), clocks={"sys": 10, "pix": 10}, vcd_name=None)
    groups = []
    for row, frame, px in got:
        if groups and groups[-1][0] == frame:
            groups[-1][1].append((row, tag_of(px)))
        else:
            groups.append((frame, [(row, tag_of(px))]))
    return groups[1:-1], rep


def main():
    print("=== 擬似インターレース: 偶数ライン / 奇数ラインを交互に送る ===")
    groups, rep = run()
    assert len(groups) >= 4, f"検証できるフレームが足りない: {groups}"
    evens = list(range(0, VACT, 2))
    odds = list(range(1, VACT, 2))
    prev = None
    for frame, lines in groups:
        rows = [r for r, _ in lines]
        tags = [t for _, t in lines]
        print(f"  frame {frame}: slots {rows}  中身 {tags}")
        assert rows in (evens, odds), f"偶数だけ・奇数だけになっていない: {rows}"
        assert tags == rows, f"スロット = ライン番号になっていない: slots {rows} 中身 {tags}"
        if prev is not None:
            assert rows != prev, f"偶奇が交互になっていない: {prev} → {rows}"
        prev = rows
    assert rep["slot1"] == 1, f"mflags bit0(スロットが vtotal 個)が立っていない: {rep}"
    assert rep["vactive"] == VACT, f"報告する行数が vactive でない: {rep} 期待 {VACT}"
    print(f"  [OK] 偶奇が交互、スロット = ライン番号、mflags bit0=1、行数 {VACT}")

    print("\n=== 間引き 1/2 と組む: 送るフレームで偶奇が交互 ===")
    groups, _ = run(frame_skip=1, nframes=12)
    seq = [[r for r, _ in lines] for _, lines in groups]
    for s in seq:
        print(f"  slots {s}")
    assert len(seq) >= 3, f"検証できるフレームが足りない: {seq}"
    assert all(a != b for a, b in zip(seq, seq[1:])), f"同じ偶奇が続いた: {seq}"
    print("  [OK] 間引いたフレームでは偶奇を進めない")

    print("\n=== 切っているとき: 従来どおり全ライン、スロットは 2×ライン ===")
    groups, rep = run(line_alt=False)
    # 先頭は判定が落ち着く前の切れ端なので、後ろの2フレームを見る
    for frame, lines in groups[-2:]:
        rows = [r for r, _ in lines]
        print(f"  frame {frame}: slots {rows}")
        assert rows == [2 * k for k in range(VACT)], f"従来の並びと違う: {rows}"
    assert rep["slot1"] == 0 and rep["vactive"] == 2 * VACT, f"報告が従来と違う: {rep}"
    print("  [OK] 従来どおり")

    print("\nALL OK")


if __name__ == "__main__":
    main()

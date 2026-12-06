#!/usr/bin/env python3
"""生HSYNC に複合同期が来る構成(入力3の4線)で織り込めることを検証(実機不要)。

## なぜこの試験が要るか

入力3で HSYNC に複合同期を受けると(reg 0Eh = 0x53)、VSYNC のピンには何も
来ない。生同期からのインターレース判定(il_raw)も、フィールドの上下の決定
(D = 生VSYNC → 行の数え直し)も材料が無く、TVP の P/I 検出(38h bit5)は
この経路のインターレースを progressive と誤答する(2026-12-06 実機、OUTLAW の
MSX2 424。EQ でも XOR でも 0x57=0x21)。結果、織り込みが止まって絵が1ライン
上下に揺れた。

直し方は、FPGA に来ている生HSYNC(= 複合同期そのもの)から V を分離して、
生VSYNC のエッジの代わりに使うこと(cfg_raw_csync = key 0x6F)。ここでは

  - EQ(等化パルス + セレーション付き)と XOR の2つの形で、TVP が誤答して
    いても織り込まれ、**上下も物理どおり**(D が大きいフィールドが下)になる
  - プログレッシブ(毎フィールド同じ位相)は織り込まない
  - 生ライン数(meas_lines_raw)が分離した V で数えられ、「VSOUT がフィールド
    単位か」(il_frame)を正しく 0 にする。ここが無いと TVP のライン数
    (progressive と思って 1フィールド分しか数えない)に落ちて、1フィールドを
    真ん中で割る

を確かめる。タイムラインは sim_capture_interlace.py の run_tvp_delay と同じ作りで、
TVP の HSOUT は生HSYNC から DLY 遅れ、VSOUT はその格子に揃えてフィールドごとに出る
(reg 22h = 0x09)。

Run:  python3 sim_capture_csync.py
"""
import os
import sys

sys.path.insert(0, os.path.dirname(__file__))
from migen import *
from retrocastx_capture import TvpCapture

L = 80            # 1ライン[pixクロック](= cfg_hs_total。raw_ok の下限64を超え、1/4 ラインが16以上)
HP = 5            # 水平同期パルスの幅
VT = 36           # 1フィールドの行数(インターレースでは +0.5 ライン)
DLY = 10          # 生HSYNC → TVP HSOUT の遅れ
W = 8
VACT = 4          # フィールドあたりの有効行数
NFIELDS = 24


class _Pads:
    def __init__(self):
        self.r = Signal(8); self.g = Signal(8); self.b = Signal(8)
        self.hs = Signal(reset=1); self.vs = Signal(reset=1)
        self.hs_raw = Signal(reset=1)
        self.vs_raw = Signal(reset=1)     # 4線なので何も来ない(プルアップ)


class Wrap(Module):
    def __init__(self):
        self.clock_domains.cd_sys = ClockDomain()
        self.clock_domains.cd_pix = ClockDomain()
        self.pads = _Pads()
        # 生ライン数の1秒窓を、1フィールドより少し長い程度に縮める
        self.submodules.cap = TvpCapture(
            self.pads, width=W, height=128, nface=8,
            vtotal=VT + 1, vs_min_rows=VT - 2, vs_offset=0, hs_offset=0,
            vs_row_at_sync=0, sys_clk_freq=4 * VT * L)


def csync_low(t, shape, v_starts):
    """時刻 t に複合同期が Low か。v_starts は各フィールドの垂直区間の始まり
    (EQ では前等化パルスの始まり、XOR では V の始まり)。"""
    h_low = (t % L) < HP
    for s in v_starts:
        if shape == "xor" and s <= t < s + 3 * L:
            return not h_low
        if shape == "eq" and s <= t < s + 9 * L:
            k = (t - s) // (L // 2)          # 半ラインの番号 0..17
            o = t % (L // 2)                 # 半ラインの格子での位置
            if k < 6 or k >= 12:
                return o < HP // 2           # 等化パルス(水平同期の半分の幅)
            return o < L // 2 - HP           # ブロードパルス(最後がセレーション)
    return h_low


def run(shape, interlace=True, dly=DLY):
    """戻り値: (フィールドごとの (種別, [スロット]), 種別ごとの D, 0x2D, meas_lines_raw)"""
    dut = Wrap()
    p = dut.pads
    cap = dut.cap
    half = L // 2 if interlace else 0
    # フィールドの垂直区間の始まり。インターレースは1フィールドが VT+0.5 ラインなので、
    # 種別1(奇数番目)はライン格子に対して半ラインずれる
    t0 = 4 * L
    starts = [t0 + f * (VT * L + half) for f in range(NFIELDS)]
    # 本当の V の始まり(TVP の同期セパレータが V とみなす所)。EQ はブロードパルス
    vstart = [s + (3 * L if shape == "eq" else 0) for s in starts]

    def next_hsout(t):
        k = -(-(t - dly) // L)
        return k * L + dly
    vsout = [next_hsout(v + 2) + 1 for v in vstart]
    restart = [next_hsout(v + 1) for v in vsout]
    D = {}
    for f in range(NFIELDS):
        D[f % 2] = restart[f] - vstart[f]
    t_end = vstart[-1] + (VT + 2) * L
    vsout_set = set(vsout)
    got = []
    res = {}

    def stim():
        yield cap.cfg_raw_csync.eq(1)
        yield cap.cfg_no_raw_phase.eq(0)
        # ★**TVP は progressive と言っている。** ライン数も1フィールド分しか数えない
        yield cap.cfg_il_detect.eq(0)
        yield cap.cfg_lpf_tvp.eq(VT + 1)
        yield cap.cfg_hs_total.eq(L)
        yield cap.cfg_vtotal.eq(VT + 1)
        yield cap.cfg_vs_min_rows.eq(VT - 2)
        yield cap.cfg_vs_row_at_sync.eq(0)
        yield cap.cfg_vactive.eq(VACT)
        fi = -1
        for t in range(t_end):
            k0 = (t - dly) // L * L + dly
            while fi + 1 < NFIELDS and restart[fi + 1] <= k0:
                fi += 1
            tag = None
            if fi >= 0:
                row = (k0 - restart[fi]) // L
                if row < VACT:
                    tag = ((fi % 2) << 3) | row
            yield p.hs_raw.eq(0 if csync_low(t, shape, starts) else 1)
            yield p.hs.eq(0 if (t - dly) % L == 0 else 1)
            yield p.vs.eq(0 if t in vsout_set else 1)
            pos = (t - dly) % L
            if tag is not None and pos < 2 * W:
                yield p.r.eq((pos << 3) & 0xFF)
                yield p.g.eq((tag << 3) & 0xFF)
            else:
                yield p.r.eq(0); yield p.g.eq(0)
            yield
        res["il"] = (yield cap.stat_il)
        res["lines"] = (yield cap.meas_lines_raw)

    @passive
    def reader():
        while True:
            if (yield cap.line_valid):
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
                yield cap.line_ack.eq(0)
            yield

    run_simulation(dut, [stim(), reader()], clocks={"sys": 10, "pix": 10},
                   vcd_name=None)

    fields = {}
    for row, frame, px in got:
        fields.setdefault(frame, []).append((row, (px[2] >> 11) & 0x1F))
    out = []
    for frame in sorted(fields):
        lines = fields[frame]
        kinds = {tg >> 3 for _, tg in lines}
        if len(kinds) != 1:
            continue
        out.append((kinds.pop(), [r for r, _ in lines]))
    return out, D, res["il"], res["lines"]


def main():
    ok = []

    def check(name, cond, detail=""):
        print("%s %s%s" % ("PASS" if cond else "FAIL", name,
                           "" if cond else "  <- " + detail))
        ok.append(bool(cond))

    # (形, TVP の遅れ)。遅れが半ラインより短いと「V がライン中央付近のフィールド」が
    # 下、長いと逆になる(sim_capture_interlace.py の X68000型 / PC-9801型と同じ話)。
    # XOR はラインの境目から始まるフィールドだけ検出が H パルス幅ぶん遅れるので、
    # 両方の向きで上下が崩れないことを見る
    for shape, dly in (("eq", DLY), ("xor", DLY), ("xor", L // 2 + DLY)):
        print(f"\n=== {shape.upper()} 遅れ{dly}: インターレース(TVP は progressive と誤答) ===")
        fields, D, il, lines = run(shape, interlace=True, dly=dly)
        lower = 0 if D[0] > D[1] else 1
        print(f"  D={D} → 種別{lower}が下  0x2D=0x{il:02X}  meas_lines_raw={lines}")
        # 判定が立つまでの過渡(先頭)と切れ端(末尾)を除く
        steady = fields[-8:-1]
        for kind, rows in steady:
            print(f"  種別{kind}: slots {rows}")
        bad = [(k, r) for k, r in steady
               if len(r) != VACT or any((x & 1) != (1 if k == lower else 0) for x in r)]
        check(f"{shape} 遅れ{dly}: 2つのフィールドが物理どおりの偶奇に入る",
              len(steady) >= 4 and not bad, f"外れ: {bad} / 全体 {steady}")
        check(f"{shape} 遅れ{dly}: 0x2D の il_raw / d_use / cs_seen が立つ",
              (il & 0x01) and (il & 0x10) and (il & 0x40), f"0x2D=0x{il:02X}")
        check(f"{shape} 遅れ{dly}: il_frame は 0(VSOUT はフィールドごと)", not (il & 0x08),
              f"0x2D=0x{il:02X}(meas_lines_raw={lines})")
        check(f"{shape} 遅れ{dly}: 生ライン数が分離した V で数えられる",
              VT - 2 <= lines <= VT + 20, f"meas_lines_raw={lines}")

    print("\n=== XOR: プログレッシブ(毎フィールド同じ位相)は織り込まない ===")
    fields, D, il, lines = run("xor", interlace=False)
    steady = fields[-8:-1]
    for kind, rows in steady[:3]:
        print(f"  種別{kind}: slots {rows}")
    check("progressive: il_raw が立たない", not (il & 0x01), f"0x2D=0x{il:02X}")
    check("progressive: スロットは偶数だけ(1つ飛び)",
          len(steady) >= 4 and all(r == [2 * k for k in range(VACT)] for _, r in steady),
          f"{steady}")

    print("\n%d/%d PASS" % (sum(ok), len(ok)))
    return 0 if all(ok) else 1


if __name__ == "__main__":
    raise SystemExit(main())

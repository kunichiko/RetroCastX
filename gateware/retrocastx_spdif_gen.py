#!/usr/bin/env python3
"""2枚目の基板を **S/PDIF の信号源**にする専用ゲートウェア。

手元の音源が 44.1k / 48kHz しか無くても、S/PDIF の復号(retrocastx_audio.py)を
32k〜192kHz・16/20/24bit で実機で試すためのもの。デバッグ端子 J7 から BMC を出し、
光送信モジュール PLT133/T10W で v1.0 基板の光入力(J8)へ送る。

    .venv/bin/python retrocastx_spdif_gen.py --build                    # 全モードを巡回
    .venv/bin/python retrocastx_spdif_gen.py --build --rate 96000       # 96kHz の 16/20/24bit を巡回
    .venv/bin/python retrocastx_spdif_gen.py --build --rate 192000 --bits 24
    openFPGALoader -c ch347_jtag --busdev-num <bus>:<addr> build/spdif_gen_all/gateware/spdif_gen_all.bit

巡回は既定で1モード 5秒(--dwell)。順番は 32k → 44.1k → 48k → 88.2k → 96k →
176.4k → 192kHz、各レートの中で 16 → 20 → 24bit。受け側では CONFIG 0x0002
(spdif_rate_hz)で今のレートが分かる。ビット数は受け側の復号が上位16bitしか
取らないので見えない(チャネルステータスには正しく載せている)。

音は左 1kHz / 右 1.5kHz の正弦波、-12dBFS。

## 配線(PLT133/T10W。v0.9.0 / v1.0.x の J7 は同じ並び)

    PLT133/T10W        J7(下の列 = 基板の縁側)
    1 Vin   ←────────  23  (dbg17 = H17)  S/PDIF の信号
    2 Vcc   ←────────  25  (dbg19 = H16)  常に High にして電源にする
    3 GND   ←────────  27  (GND)
    4,5 NC(取付足)

★**モジュールを J7 の 23・25・27 に直接挿せる。** PLT133 の足は 1 Vin・2 Vcc・3 GND の
  順に 2.54mm 間隔で、J7 の下の列の 23・25・27 と同じ並びになる。J7 の 3.3V は上の列の
  30 にしか無いので、Vcc は FPGA の出力ピンから取る。

- PLT133 の消費は typ 5.5mA・最大 10mA。Vcc のピンは 16mA 駆動(LVCMOS33)にしてあり、
  ECP5 のデータシートでは 16mA 流しても VOH は VCCIO − 0.4V(2.9V)以上。PLT133 の
  下限 2.7V を割らない
- 0.1µF をモジュールの Vcc と GND の足(2番と3番)の間に直接付ける(データシートの推奨)
- 電源は 2.7〜5.5V(typ 3.0V)、Vih 2V なので 3.3V の CMOS でそのまま駆動できる
- ★**Vin を浮かせると LED は点きっぱなし。** 電源を切るときは Vin と Vcc を一緒に
  切る(データシート)。どちらも FPGA から出しているので一緒に落ちる
- デジタルRGB の信号源(retrocastx_drgb_gen.py)のケーブルは J7 11〜18 / 21・22 を
  使うので、23 / 25 / 27 とはぶつからない(同時には書き込めない。別のゲートウェア)

## 192kHz は PLT133 の仕様外

PLT133/T10W は 16Mbps NRZ 品で、パルス幅の歪みは ±15ns まで許されている。192kHz の
S/PDIF は1UIが 40.7ns(24.6Mbaud)なので仕様外。受け側の PLR135 も 16Mbps 品。
受かるかどうかは個体と光ケーブル次第。

## クロック(PLL を2つ使う)

48k 系と 44.1k 系は割り切れないので別の PLL から作る。25MHz から1段で作れる一番近い
周波数にしてあり、**ちょうどではない**:

    48k 系   49.1667MHz(目標 49.152MHz、+298ppm)→ 48000 は 48014 と測れる
    44.1k 系 45.1531MHz(目標 45.1584MHz、-118ppm)→ 44100 は 44095 と測れる

IEC 60958 のレベルII(±1000ppm)には収まる。PLL を2段にすれば 1ppm 以下まで
寄せられるが、ECP5-25 は PLL が2つしか無く、2系統とも2段にはできない。

動いている間は LAN0 の緑LED が約1秒周期で点滅する。LAN には何も出さない。
"""
import argparse
from functools import reduce
from operator import xor

from migen import *
from migen.genlib.cdc import MultiReg


RATES = (32000, 44100, 48000, 88200, 96000, 176400, 192000)
BITS = (16, 20, 24)

# 1UI(= BMC の半セル)が何クロックか。クロックは 2×128×192kHz / 2×128×176.4kHz
FAMILY = {32000: 0, 48000: 0, 96000: 0, 192000: 0,
          44100: 1, 88200: 1, 176400: 1}
UI_DIV = {192000: 2, 96000: 4, 48000: 8, 32000: 12,
          176400: 2, 88200: 4, 44100: 8}

# チャネルステータス(民生用)。byte3 の bit0-3 がサンプリング周波数
# (Linux の IEC958_AES3_CON_FS_* と同じ値)、byte4 が語長
FS_CODE = {44100: 0x0, 48000: 0x2, 32000: 0x3, 88200: 0x8,
           96000: 0xA, 176400: 0xC, 192000: 0xE}
# byte4: bit0 = 最大語長24bit、bit1-3 = 語長。16 = 最大20の16bit、20 = 最大20の20bit、
# 24 = 最大24の24bit(IEC958_AES4_CON_WORDLEN_*)
WL_CODE = {16: 0x02, 20: 0x0A, 24: 0x0B}
CS_BYTE0 = 0x04          # 民生用・PCM・コピー可・エンファシス無し

TONE_L_HZ = 1000
TONE_R_HZ = 1500
LUT_BITS = 10
AMPLITUDE = 0.25         # -12dBFS

# プリアンブル(直前のレベルが 0 のときの形。1 なら反転)。先頭のUIから順に
PRE_B = (1, 1, 1, 0, 1, 0, 0, 0)    # 左ch・ブロック先頭(Z)
PRE_M = (1, 1, 1, 0, 0, 0, 1, 0)    # 左ch(X)
PRE_W = (1, 1, 1, 0, 0, 1, 0, 0)    # 右ch(Y)


def mode_list(rate=None, bits=None):
    return [(r, b) for r in RATES for b in BITS
            if (rate is None or r == rate) and (bits is None or b == bits)]


def sine_table():
    import math
    n = 1 << LUT_BITS
    full = (1 << 23) - 1
    return [int(round(math.sin(2 * math.pi * i / n) * full * AMPLITUDE)) & 0xFFFFFF
            for i in range(n)]


class SpdifTx(Module):
    """S/PDIF(IEC 60958)の送信。"sys" ドメインで書き、使う側が付け替える。

    rate_sel / bits_sel(mode_list の番号ではなく RATES / BITS の番号)で
    レートと語長を選ぶ。切り替えはフレームの終わりで取り込むので、途中のフレームは
    崩れない。family が違うレートを選んだときは止めておく(out は 0)。

    1UI ごとに out を決める:
      プリアンブル(UI 0..7)  パターン ^ 直前のレベル
      データ(UI 8..63)        セルの頭で必ず反転、1 なら中央でもう一度反転
    スロット 4..27 が音声(LSB から)、28 V / 29 U / 30 C / 31 P(偶数パリティ)。
    """

    def __init__(self, family, sine=None):
        self.rate_sel = Signal(3)
        self.bits_sel = Signal(2)
        self.out = Signal()
        # シミュレーション用: 今送っているフレームの音声(24bit、語長で切った後)
        self.cur_l = Signal(24)
        self.cur_r = Signal(24)
        self.frame_start = Signal()

        # # #

        rates = [r for r in RATES]
        # 取り込んだ設定(フレームの終わりで更新)
        rsel = Signal(3)
        bsel = Signal(2)
        active = Signal()
        div = Signal(4)
        fs_code = Signal(4)
        wl_code = Signal(8)
        step_l = Signal(32)
        step_r = Signal(32)
        mask = Signal(24)
        self.comb += [
            Case(rsel, {i: [
                active.eq(int(FAMILY[r] == family)),
                div.eq(UI_DIV[r]),
                fs_code.eq(FS_CODE[r]),
                step_l.eq(round(TONE_L_HZ * (1 << 32) / r)),
                step_r.eq(round(TONE_R_HZ * (1 << 32) / r)),
            ] for i, r in enumerate(rates)}),
            Case(bsel, {i: [
                wl_code.eq(WL_CODE[b]),
                mask.eq(((1 << b) - 1) << (24 - b)),
            ] for i, b in enumerate(BITS)}),
        ]

        # ★**リセット直後は設定を取り込むまで送らない。** rsel のリセット値(32kHz)の
        #   まま1フレーム送ってから切り替わると、頭の1フレームが別のレートになる
        started = Signal(2)
        self.sync += If(~started[1], started.eq(started + 1))
        run = Signal()
        self.comb += run.eq(active & started[1])

        # UI の刻み
        cnt = Signal(4)
        tick = Signal()
        self.comb += tick.eq(run & (cnt == div - 1))
        self.sync += If(~run | tick, cnt.eq(0)).Else(cnt.eq(cnt + 1))

        ui = Signal(6)                   # サブフレーム内の UI(0..63)
        right = Signal()                 # 0=左, 1=右
        frame = Signal(8)                # ブロック内のフレーム(0..191)
        end_of_frame = Signal()
        self.comb += end_of_frame.eq(tick & (ui == 63) & right)
        self.sync += [
            If(tick,
                ui.eq(ui + 1),
                If(ui == 63,
                    right.eq(~right),
                    If(right,
                        If(frame == 191, frame.eq(0)).Else(frame.eq(frame + 1)),
                    ),
                ),
            ),
            # 止まっている間は位置を頭へ戻す。動き出すとブロックの頭(B)から送る
            If(~run,
                ui.eq(0),
                right.eq(0),
                frame.eq(0),
            ),
            If(end_of_frame | ~run,
                rsel.eq(self.rate_sel),
                bsel.eq(self.bits_sel),
            ),
        ]

        # 正弦波(左右で別の位相)。次のフレームの分を今のフレームのうちに作る
        if sine is None:
            sine = sine_table()
        mem = Memory(24, len(sine), init=sine)
        rp_l = mem.get_port()
        rp_r = mem.get_port()
        self.specials += mem, rp_l, rp_r
        ph_l = Signal(32)
        ph_r = Signal(32)
        nxt_l = Signal(24)
        nxt_r = Signal(24)
        self.comb += [
            rp_l.adr.eq(ph_l[32 - LUT_BITS:]),
            rp_r.adr.eq(ph_r[32 - LUT_BITS:]),
        ]
        self.sync += [
            nxt_l.eq(rp_l.dat_r & mask),
            nxt_r.eq(rp_r.dat_r & mask),
            If(end_of_frame,
                self.cur_l.eq(nxt_l),
                self.cur_r.eq(nxt_r),
                ph_l.eq(ph_l + step_l),
                ph_r.eq(ph_r + step_r),
            ),
        ]
        self.comb += self.frame_start.eq(end_of_frame)

        # チャネルステータス(左右とも同じ。40bit から先は 0)
        cs = Signal(40)
        self.comb += cs.eq(Cat(C(CS_BYTE0, 8), C(0, 8), C(0, 8),
                               fs_code, C(0, 4), wl_code))
        cbit = Signal()
        self.comb += cbit.eq(Mux(frame < 40, Array(cs[i] for i in range(40))[frame[:6]], 0))

        # サブフレームの中身(スロット 4..31 の 28bit)。UI 0 で組んで UI 8.. で送る
        audio = Signal(24)
        self.comb += audio.eq(Mux(right, self.cur_r, self.cur_l))
        payload = Signal(27)
        self.comb += payload.eq(Cat(audio, C(0, 1), C(0, 1), cbit))
        parity = Signal()
        self.comb += parity.eq(reduce(xor, [payload[i] for i in range(27)]))
        sh = Signal(28)
        pat = Signal(8)                  # 送るプリアンブル(UI 0 が bit7)
        base = Signal()                  # サブフレーム直前のレベル
        pre_b = Signal(8)
        pre_m = Signal(8)
        pre_w = Signal(8)
        for s, p in ((pre_b, PRE_B), (pre_m, PRE_M), (pre_w, PRE_W)):
            self.comb += s.eq(int("".join(map(str, p)), 2))
        level = Signal()
        # UI 0 の刻みで次のサブフレームを組む。right / frame / cur_* はその時点で
        # もう新しいサブフレームのもの
        self.sync += If(tick & (ui == 0), sh.eq(Cat(payload, parity)))
        # プリアンブルの種類はサブフレームの頭で決まっているので組合せで選ぶ
        self.comb += pat.eq(Mux(right, pre_w, Mux(frame == 0, pre_b, pre_m)))
        # ★pat の bit7 が UI 0。`7 - ui` を式の中に書かず 3bit の Signal に受ける
        #   (Verilog が式を広い方の幅で計算する)。3bit なら ~ui = 7 - ui
        pidx = Signal(3)
        pbit = Signal()
        self.comb += [pidx.eq(~ui[:3]), pbit.eq(Array(pat[i] for i in range(8))[pidx])]
        self.sync += [
            If(~run,
                level.eq(0),
            ).Elif(tick,
                If(ui == 0,
                    # 直前のレベル = 今の level(UI 63 の値)。UI 1..7 用に覚えておく
                    base.eq(level),
                    level.eq(pbit ^ level),
                ).Elif(ui < 8,
                    level.eq(pbit ^ base),
                ).Elif(~ui[0],
                    level.eq(~level),                    # セルの頭
                ).Else(
                    If(sh[0], level.eq(~level)),        # 1 ならセルの中央
                    sh.eq(sh[1:]),
                ),
            ),
        ]
        self.comb += self.out.eq(level)


class _FixedECP5PLL(Module):
    """分周比を決め打ちした EHXPLLL(出力1本 + 帰還専用1本)。

    LiteX の ECP5PLL は帰還専用の出力を作れず、44.1k 系の -118ppm の設定
    (25 / 7 × 3 × 59 / 14)を見つけられない(探せるのは +745ppm まで)。
    """

    def __init__(self, clkin, cd, clki_div, clkfb_div, fb_div, out_div, fin=25e6):
        vco = fin / clki_div * clkfb_div * fb_div
        assert 400e6 <= vco <= 800e6, vco
        self.freq = vco / out_div
        locked = Signal()
        fb = Signal()
        self.specials += Instance("EHXPLLL",
            attr=[("FREQUENCY_PIN_CLKI", str(fin / 1e6)),
                  ("FREQUENCY_PIN_CLKOS", str(self.freq / 1e6)),
                  ("ICP_CURRENT", "6"), ("LPF_RESISTOR", "16"),
                  ("MFG_ENABLE_FILTEROPAMP", "1"), ("MFG_GMCREF_SEL", "2")],
            i_RST=0, i_STDBY=0, i_CLKI=clkin, o_LOCK=locked,
            p_FEEDBK_PATH="INT_OP",
            p_CLKI_DIV=clki_div, p_CLKFB_DIV=clkfb_div,
            p_CLKOP_ENABLE="ENABLED", p_CLKOP_DIV=fb_div,
            p_CLKOP_CPHASE=fb_div - 1, p_CLKOP_FPHASE=0, o_CLKOP=fb,
            p_CLKOS_ENABLE="ENABLED", p_CLKOS_DIV=out_div,
            p_CLKOS_CPHASE=out_div - 1, p_CLKOS_FPHASE=0, o_CLKOS=cd.clk,
        )
        from migen.genlib.resetsync import AsyncResetSynchronizer
        self.specials += AsyncResetSynchronizer(cd, ~locked)


# 25MHz から1段で作れる一番近い設定(gateware/retrocastx_spdif_gen.py の docstring)
PLL_48K = dict(clki_div=2, clkfb_div=1, fb_div=59, out_div=15)     # 49.1667MHz
PLL_44K = dict(clki_div=7, clkfb_div=3, fb_div=59, out_div=14)     # 45.1531MHz


def build_top(modes, dwell_s=5.0):
    from litex.build.generic_platform import Pins, IOStandard, Misc
    from litex_boards.platforms import colorlight_i5

    platform = colorlight_i5.Platform(board="i5", revision="7.0", toolchain="trellis")
    platform.add_extension([
        # J7-23 dbg17。PLT133 の入力は CMOS で軽いので、速い立ち上がりを優先する
        ("spdif_out", 0, Pins("H17"), IOStandard("LVCMOS33"),
         Misc("SLEWRATE=FAST"), Misc("DRIVE=8")),
        # J7-25 dbg19。PLT133 の Vcc(最大 10mA)。一番強い 16mA で常に High
        ("spdif_vcc", 0, Pins("H16"), IOStandard("LVCMOS33"),
         Misc("SLEWRATE=SLOW"), Misc("DRIVE=16")),
        ("lan0_green", 0, Pins("R1"), IOStandard("LVCMOS33")),
    ])

    class Top(Module):
        def __init__(self):
            clk25 = platform.request("clk25")
            self.clock_domains.cd_sys = ClockDomain()      # 48k 系 = 制御も
            self.clock_domains.cd_a44 = ClockDomain()
            self.submodules.pll48 = p48 = _FixedECP5PLL(clk25, self.cd_sys, **PLL_48K)
            self.submodules.pll44 = p44 = _FixedECP5PLL(clk25, self.cd_a44, **PLL_44K)
            platform.add_period_constraint(self.cd_sys.clk, 1e9 / p48.freq)
            platform.add_period_constraint(self.cd_a44.clk, 1e9 / p44.freq)

            # モードの巡回(48k 系のクロックで数える)
            n = len(modes)
            idx = Signal(max=max(n, 2))
            dwell = int(dwell_s * p48.freq)
            t = Signal(max=dwell + 1)
            if n > 1:
                self.sync += If(t == dwell - 1,
                    t.eq(0),
                    If(idx == n - 1, idx.eq(0)).Else(idx.eq(idx + 1)),
                ).Else(t.eq(t + 1))
            rsel = Signal(3)
            bsel = Signal(2)
            fam = Signal()
            self.sync += Case(idx, {i: [
                rsel.eq(RATES.index(r)),
                bsel.eq(BITS.index(b)),
                fam.eq(FAMILY[r]),
            ] for i, (r, b) in enumerate(modes)})

            self.submodules.tx48 = tx48 = SpdifTx(family=0)
            self.submodules.tx44 = tx44 = ClockDomainsRenamer("a44")(SpdifTx(family=1))
            self.comb += [tx48.rate_sel.eq(rsel), tx48.bits_sel.eq(bsel)]
            # 44.1k 系へ。数秒に一度しか変わらないので MultiReg で足りる
            # (切り替わりの瞬間に1フレーム崩れても構わない)
            self.specials += [
                MultiReg(rsel, tx44.rate_sel, "a44"),
                MultiReg(bsel, tx44.bits_sel, "a44"),
            ]
            # 選んでいない側は active=0 で 0 を出している。OR で足せばよい
            # (切り替えの境目でだけ一瞬重なりうる)
            self.comb += platform.request("spdif_out").eq(tx48.out | tx44.out)
            self.comb += platform.request("spdif_vcc").eq(1)

            beat = Signal(25)
            self.sync += beat.eq(beat + 1)
            self.comb += platform.request("lan0_green").eq(beat[-1])

    return platform, Top()


def main():
    ap = argparse.ArgumentParser(description="S/PDIF の信号源(2枚目の基板 + PLT133/T10W)")
    ap.add_argument("--rate", type=int, choices=RATES, default=None,
                    help="レートを固定する(省略で全レートを巡回)")
    ap.add_argument("--bits", type=int, choices=BITS, default=None,
                    help="語長を固定する(省略で 16/20/24 を巡回)")
    ap.add_argument("--dwell", type=float, default=5.0, help="1モードの長さ[秒]")
    ap.add_argument("--build", action="store_true", help="付けなければ Verilog の生成まで")
    ap.add_argument("--seed", type=int, default=1)
    args = ap.parse_args()
    modes = mode_list(args.rate, args.bits)
    platform, top = build_top(modes, args.dwell)
    name = "spdif_gen_" + ("all" if args.rate is None else str(args.rate)) + \
        ("" if args.bits is None else f"_{args.bits}")
    platform.build(top, build_dir=f"build/{name}/gateware", build_name=name,
                   run=args.build, seed=args.seed)


if __name__ == "__main__":
    main()

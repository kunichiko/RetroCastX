#!/usr/bin/env python3
"""2枚目の基板を**デジタルRGB の信号源**にする専用ゲートウェア。

映像キャプチャの機能は入っていない。デバッグ端子 J7 から RGBI + HS/VS を出し、
ジャンパ線と10芯フラットケーブルで v1.0 基板の入力4(J6)へ送る。実機の PC が
無くても、取り込み(retrocastx_drgb_capture.py)を本物の配線で試せる。

    .venv/bin/python retrocastx_drgb_gen.py --build                    # CGA
    .venv/bin/python retrocastx_drgb_gen.py --build --mode pc6001mk2sr
    .venv/bin/python retrocastx_drgb_gen.py --build --mode pc6001mk2sr_320    # 320ドット
    openFPGALoader -b colorlight-i5 -c ch347_jtag build/drgb_gen_ibmcga/gateware/drgb_gen_ibmcga.bit

★**入力4(J6)からは出せない。** J6 と FPGA の間の SN74LVC2G17 は入力専用で、
  FPGA 側のピン(K3 J5 J4 H5 H3 F3)を出力にするとバッファの出力とぶつかる。
  このファイルはその6本に触らない。

## 配線(v0.9.0 / v1.0.x の J7 は同じ並び)

    ケーブル  信号  J7        ケーブル  信号  J7
    1(赤線) GND   11        6        I     16 (P16)
    2        R     13 (M4)   7        GND   21
    3        G     14 (L4)   8        HS    17 (J16)
    4        GND   12        9        VS    18 (J18)
    5        B     15 (L5)   10       GND   22

★J7 の30番は 3.3V。つながない。出力は 3.3V CMOS で、5V TTL の機種とは振幅が違う
(レベルの相性までは確かめられない)。

動いている間は LAN0 の緑LED が約1秒周期で点滅する。LAN には何も出さない
(Viewer からは見えない)。
"""
import argparse

from migen import *

# 14.31818MHz(= 315/22)。PC-6001mkIISR / PC-8801 / CGA で共通
DOT_HZ = 315e6 / 22
# インベーダーは 19.968MHz / 4
INVADERS_HZ = 19.968e6 / 4

# 値は client/devsim/src/machines.rs(デジタルRGB の機種)と同じ。
# neg_sync は取り込みの極性判定を両方通すため、CGA だけ正極性(実機どおり)にしてある
# invaders は MAME の mw8080bw.cpp(VSYNC は HSYNC の 16 ドット前に始まる)から。
# 複合同期の混ぜ方と極性は基板で違うので、--sync で xor / or を選べる
_COMMON = dict(vtotal=262, hactive=640, vactive=200, vstart=30, vs_width=3)
MODES = {
    "ibmcga":      (dict(htotal=912, hs_width=64, hstart=136, **_COMMON), False),
    "pc6001mk2sr": (dict(htotal=910, hs_width=68, hstart=150, **_COMMON), True),
    # 320ドット表示。クロックも1ラインのドット数も半分で、fH は 640 ドットと同じ
    "pc6001mk2sr_320": (dict(_COMMON, htotal=455, hactive=320, hs_width=34, hstart=75), True),
    "pc8801_15k":  (dict(htotal=912, hs_width=64, hstart=140, **_COMMON), True),
    "invaders":    (dict(htotal=320, vtotal=262, hactive=256, vactive=224, hstart=48,
                         vstart=26, hs_width=16, vs_width=4, vs_lead=16), True),
}


# ここに無いモードは DOT_HZ
MODE_HZ = {"invaders": INVADERS_HZ, "pc6001mk2sr_320": DOT_HZ / 2}


class DigitalRgbGen(Module):
    """擬似デジタルRGB の1フレームを繰り返し作る(出力は組合せ)。

    パターンは**2つの領域**に分ける:

      上半分  16色の縦カラーバー  → R/G/B/I の4bitが全部通るか
      下半分  1ドット幅の白黒縦縞  → ドットクロックの再生ができるか

    ★**1ドット縞を必ず入れる。** カラーバーだけだと、ドットクロックが2倍
      ずれていても「色は合っている」ように見えてしまう。細かい縞が潰れるか
      どうかが、位相とクロックが合っている唯一の証拠になる。

    寸法を引数にしてあるのは**シミュレーションを現実的な時間で回すため**。
    実寸(953×262×3 = 74万サイクル/フレーム)を Migen で回すと1フレームに
    数分かかり、試験として使えない。
    """

    def __init__(self, htotal, vtotal, hactive, vactive, hstart, vstart,
                 hs_width, vs_width, dot_div=1, vs_lead=0):
        self.htotal, self.vtotal = htotal, vtotal
        self.hactive, self.vactive = hactive, vactive
        self.hstart, self.vstart = hstart, vstart
        self.dot_div = dot_div

        # ★**「ピンの駆動」と「内部ロジック」を別々に止められるようにする。**
        #   同じビットストリームのまま両方を切り替えられれば、**配置が変わらない
        #   まま**「ピンを振ったせいか、論理を足したせいか」を切り分けられる。
        #   ビルドを分けると配置も変わってしまい、どちらの効果か分からなくなる。
        self.enable = Signal(reset=1)       # 0 = 6本とも Low に固定(駆動を止める)
        self.run = Signal(reset=1)          # 0 = 内部カウンタを止める(論理を静める)
        self.neg_sync = Signal(reset=1)     # 1 = アイドルHigh、パルスでLow

        self.r = Signal(); self.g = Signal(); self.b = Signal(); self.i = Signal()
        self.hs = Signal(); self.vs = Signal()
        self.hs_pulse = Signal(); self.vs_pulse = Signal()     # 極性を付ける前
        self.x = Signal(max=htotal)
        self.y = Signal(max=vtotal)

        # # #

        dot = Signal()
        if dot_div > 1:
            div = Signal(max=dot_div)
            self.sync += If(self.run,
                If(div == dot_div - 1, div.eq(0)).Else(div.eq(div + 1)))
            self.comb += dot.eq(self.run & (div == dot_div - 1))
        else:
            self.comb += dot.eq(self.run)

        self.sync += If(dot,
            If(self.x == htotal - 1,
                self.x.eq(0),
                If(self.y == vtotal - 1, self.y.eq(0)).Else(self.y.eq(self.y + 1)),
            ).Else(self.x.eq(self.x + 1)),
        )

        # ★**enable は6本すべてを止める。** 以前は色の4本しか見ておらず、
        #   HS/VS は出続けていた。そのため「生成器を切って切り分ける」が
        #   成立せず、原因究明を一度誤らせた(2026-09-10)。
        hs_pulse = Signal(); vs_pulse = Signal()
        self.comb += [
            hs_pulse.eq(self.x < hs_width),
            # VS は行 0 の頭より vs_lead ドット早く始まり、同じだけ早く終わる
            vs_pulse.eq(Mux(self.x >= htotal - vs_lead,
                            (self.y == vtotal - 1) | (self.y < vs_width - 1),
                            self.y < vs_width)),
            self.hs_pulse.eq(hs_pulse), self.vs_pulse.eq(vs_pulse),
            self.hs.eq(self.enable & (hs_pulse ^ self.neg_sync)),
            self.vs.eq(self.enable & (vs_pulse ^ self.neg_sync)),
        ]

        active = Signal()
        px = Signal(max=htotal)
        py = Signal(max=vtotal)
        self.comb += [
            active.eq((self.x >= hstart) & (self.x < hstart + hactive)
                      & (self.y >= vstart) & (self.y < vstart + vactive)),
            px.eq(self.x - hstart),
            py.eq(self.y - vstart),
        ]

        # ★**バー幅は2のべき乗にする。** 640/16 = 40 で割ると除算器が要る。
        #   幅をビットスライスで取れる値にして、余りは黒のままにする ─ 見たいのは
        #   色が通るかどうかで、バーの幅そのものではない。
        bar_shift = max(0, (hactive // 16).bit_length() - 1)
        bar_w = 1 << bar_shift
        self.bar_w = bar_w
        bar = Signal(4)
        in_bars = Signal()
        self.comb += [
            bar.eq(px[bar_shift:bar_shift + 4]),
            in_bars.eq(px < bar_w * 16),
        ]

        rgbi = Signal(4)
        self.comb += If(~active | ~self.enable | ~self.run,
            rgbi.eq(0),
        ).Elif(py < vactive // 2,
            If(in_bars, rgbi.eq(bar)).Else(rgbi.eq(0)),
        ).Else(
            rgbi.eq(Mux(px[0], 0b1111, 0b0000)),     # 1ドット幅の白黒縞
        )
        self.comb += [
            self.r.eq(rgbi[0]), self.g.eq(rgbi[1]),
            self.b.eq(rgbi[2]), self.i.eq(rgbi[3]),
        ]


class DigitalRgbSource(Module):
    """生成器 + 出力レジスタ。

    ★**ピンへはレジスタから出す。** 生成器の出力は組合せなので、そのまま出すと
      切り替わりのたびにひげが立ち、受け側の HS/VS の検出を乱す。6本とも同じ
      1段なので、互いの位置関係は変わらない。

    sync = "sep" は HS と VS を別々に出す。"or" / "xor" は HS の線へ複合同期を出し、
    VS の線は Low のまま(つながっていないのと同じ)にする。
    """

    def __init__(self, pads, geometry, neg_sync=True, sync="sep"):
        self.submodules.gen = gen = DigitalRgbGen(**geometry)
        self.comb += gen.neg_sync.eq(int(neg_sync))
        src = {n: getattr(gen, n) for n in ("r", "g", "b", "i", "hs", "vs")}
        if sync != "sep":
            mix = {"or": gen.hs_pulse | gen.vs_pulse,
                   "xor": gen.hs_pulse ^ gen.vs_pulse}[sync]
            src["hs"] = mix ^ int(neg_sync)
            src["vs"] = C(0)
        for n in src:
            q = Signal(name=f"drgb_{n}_q")
            self.sync += q.eq(src[n])
            self.comb += getattr(pads, n).eq(q)


def build_top(mode, drive=4, sync="sep"):
    from litex.build.generic_platform import Subsignal, Pins, IOStandard, Misc
    from litex.soc.cores.clock import ECP5PLL
    from litex_boards.platforms import colorlight_i5

    geometry, neg_sync = MODES[mode]
    platform = colorlight_i5.Platform(board="i5", revision="7.0", toolchain="trellis")
    platform.add_extension([
        ("drgb_out", 0,
            Subsignal("r",  Pins("M4")),    # J7-13 dbg09
            Subsignal("g",  Pins("L4")),    # J7-14 dbg10
            Subsignal("b",  Pins("L5")),    # J7-15 dbg11
            Subsignal("i",  Pins("P16")),   # J7-16 dbg12
            Subsignal("hs", Pins("J16")),   # J7-17 dbg13
            Subsignal("vs", Pins("J18")),   # J7-18 dbg14
            # ★**いちばん弱い 4mA にする。** 8mA では、色4本が一斉に切り替わる
            #   ときの雑音が HS/VS に乗る割合が増えた(2026-12-17、v0.9.0 → v1.0.0、
            #   ジャンパ + リボン。HS と VS が同時に High の割合が 4mA で 0.2〜0.7%、
            #   8mA で 2.3〜3.3%。雑音が無ければ 0.08%)。4mA でもゼロではない
            IOStandard("LVCMOS33"), Misc("SLEWRATE=SLOW"), Misc(f"DRIVE={drive}")),
        ("lan0_green", 0, Pins("R1"), IOStandard("LVCMOS33")),
    ])

    class Top(Module):
        def __init__(self):
            self.clock_domains.cd_sys = ClockDomain()
            clk25 = platform.request("clk25")
            self.submodules.pll = pll = ECP5PLL()
            pll.register_clkin(clk25, 25e6)
            # ★既定の許容 1% だと 14.318MHz から外れた分周を選びうる。25MHz から
            #   ちょうど作れる(25/2 × 63 / 55)ので絞る
            if mode == "invaders":
                # 25MHz から1段ではちょうど作れない(0.16% ずれる)ので、24MHz を挟む
                # (25 × 24/25 = 24、24 × 26/125 = 4.992)
                self.clock_domains.cd_mid = ClockDomain(reset_less=True)
                pll.create_clkout(self.cd_mid, 24e6, margin=1e-6, with_reset=False)
                self.submodules.pll2 = pll2 = ECP5PLL()
                self.comb += pll2.reset.eq(~pll.locked)
                pll2.register_clkin(self.cd_mid.clk, 24e6)
                pll2.create_clkout(self.cd_sys, MODE_HZ[mode], margin=1e-6)
            else:
                pll.create_clkout(self.cd_sys, MODE_HZ.get(mode, DOT_HZ), margin=1e-6)
            self.submodules.src = DigitalRgbSource(
                platform.request("drgb_out"), geometry, neg_sync, sync)
            beat = Signal(24)
            self.sync += beat.eq(beat + 1)
            self.comb += platform.request("lan0_green").eq(beat[-1])

    return platform, Top()


def main():
    ap = argparse.ArgumentParser(description="デジタルRGB の信号源(2枚目の基板用)")
    ap.add_argument("--mode", choices=sorted(MODES), default="ibmcga")
    ap.add_argument("--sync", choices=("sep", "xor", "or"), default="sep",
                    help="sep = HS と VS を別々に / xor, or = HS の線に複合同期")
    ap.add_argument("--build", action="store_true", help="付けなければ Verilog の生成まで")
    ap.add_argument("--drive", type=int, choices=(4, 8, 12, 16), default=4,
                    help="出力の駆動力[mA]")
    ap.add_argument("--seed", type=int, default=1)
    args = ap.parse_args()
    platform, top = build_top(args.mode, args.drive, args.sync)
    name = f"drgb_gen_{args.mode}" + ("" if args.sync == "sep" else f"_{args.sync}")
    platform.build(top, build_dir=f"build/{name}/gateware", build_name=name,
                   run=args.build, seed=args.seed)


if __name__ == "__main__":
    main()

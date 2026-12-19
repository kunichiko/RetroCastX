#!/usr/bin/env python3
"""デジタルRGB の取り込み(retrocastx_drgb_capture.py)をシミュレーションで確かめる。

生成器(retrocastx_drgb_gen.py。2枚目の基板に焼いて実機の試験にも使う)を
  別クロック(aud)で回し、取り込み(sys)へ直結する。2つのクロックは
  **割り切れない比**(3.66 サンプル/ドット)にする。整数比だとドット境界が
  毎ライン同じ位相に来て、分数の足し込みを試験できない。
  ★Migen の simulator は半周期で刻むので、周期は偶数にする(奇数は切り捨てられる)。

★**小さい寸法で回す。** 実寸を Migen で回すと1フレームに数分かかる。
  ライン長の平均も 256 本ではなく 16 本(avg_log2=4)にする。

確かめること:
1. 取り込み単体: 16色バーと1ドット縞が、HS から数えたドット位置どおりに
   ラインバッファへ入る(全有効ラインの全ドット)。行は VS の後の HS から数えた
   ライン × 2(半ライン単位のスロット)
2. 測定: 極性(負極性・正極性のどちらも測れて、絵が同じ)、vtotal、2フレームの組(クロック数とライン数)
   HS/VS に短いひげを乗せても、複合同期(OR / XOR)でも同じ絵になる
3. 送出部まで通す: video_src = 1 で LINE が pixfmt 6(RGBI4)になり、ライン全体
   (htotal を8の倍数へ切り上げた画素数)が1パケットで届き、中身が 1 と同じ。
   MODE も pixfmt 6
"""
import os, sys
sys.path.insert(0, os.path.dirname(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "host", "python"))
from migen import *
from litex.soc.interconnect import stream
from liteeth.common import eth_udp_user_description
from retrocastx import protocol as proto
from retrocastx_drgb_capture import DigitalRgbCapture, CaptureSel
from retrocastx_drgb_gen import DigitalRgbSource
from retrocastx_capture import TvpCapture
from retrocastx_stream import RetroCastXStreamer, convert_ip

# 生成器の幾何(小さい寸法)。htotal は8の倍数でない値にして、末尾の扱いも通す
G = dict(htotal=52, vtotal=20, hactive=32, vactive=12,
         hstart=12, vstart=4, hs_width=4, vs_width=1, dot_div=1)
SYS_PERIOD = 100
AUD_PERIOD = 366          # 3.66 サンプル/ドット(実機 45/14.318 = 3.14 と同じく分数)
LINE_SYS = G["htotal"] * AUD_PERIOD // SYS_PERIOD
FRAME_SYS = LINE_SYS * G["vtotal"]
AVG_LOG2 = 4
SENT = (G["htotal"] + 7) // 8 * 8      # 送る画素数(8の倍数へ切り上げ = 56)
W = 64                    # ラインバッファの幅
H = 64


def expect(x, y):
    """生成器(DigitalRgbGen)が HS から x ドット目、VS から y ライン目に出す色"""
    px, py = x - G["hstart"], y - G["vstart"]
    if not (0 <= px < G["hactive"] and 0 <= py < G["vactive"]):
        return 0
    if py < G["vactive"] // 2:
        bar_shift = max(0, (G["hactive"] // 16).bit_length() - 1)
        return (px >> bar_shift) & 0xF if px < (1 << bar_shift) * 16 else 0
    return 0xF if px & 1 else 0


class Pads(Module):
    def __init__(self):
        for n in ("r", "g", "b", "i", "hs", "vs"):
            setattr(self, n, Signal())


# ---------------- 1. 取り込み単体 ----------------

class CapDUT(Module):
    def __init__(self, phase=16, neg_sync=True, sync="sep", noise=False, geo=G,
                 stale=False, wobble=False):
        self.submodules.pads = out = Pads()
        pads = out
        if noise:
            # HS/VS へ幅1サンプルのひげを乗せる(14〜85サイクルおき。実機で見た幅と頻度)
            self.submodules.noisy = pads = Pads()
            lfsr = Signal(16, reset=0xACE1); wait = Signal(7); spike = Signal()
            self.sync += [
                lfsr.eq(Cat(lfsr[1:], lfsr[0] ^ lfsr[2] ^ lfsr[3] ^ lfsr[5])),
                spike.eq(0),
                If(wait == 0, wait.eq(13 + lfsr[:6] + lfsr[6:9]), spike.eq(1),
                ).Else(wait.eq(wait - 1)),
            ]
            self.comb += [getattr(pads, n).eq(getattr(out, n)) for n in "rgbi"]
            self.comb += [pads.hs.eq(out.hs ^ spike),
                          pads.vs.eq(out.vs ^ spike)]
        # ★実機で信号を出すビットストリームと同じ回路(出力レジスタまで)を使う
        self.submodules.src = ClockDomainsRenamer("aud")(
            DigitalRgbSource(out, geo, neg_sync, sync))
        if wobble:
            # 擬似乱数で、ラインの最後のドット(帰線期間)の間に生成器を何サイクルか
            # 止める = そのラインが少し長い。ライン長が揃わない信号の代わり。
            # dot_div 4 で回せば1回の停止は 1/4 ドット
            gen = self.src.gen
            st = Signal()
            lfsr = Signal(16, reset=0xACE1)
            last = Signal()
            self.comb += last.eq(gen.x == geo["htotal"] - 1)
            self.sync.aud += [
                st.eq(last & lfsr[0] & ~st),
                If(last & ~st,
                   lfsr.eq(Cat(lfsr[1:], lfsr[0] ^ lfsr[2] ^ lfsr[3] ^ lfsr[5]))),
            ]
            self.comb += gen.run.eq(~st)
        # 極性は取り込みが自分で測る(窓は1フレームより長く)
        self.submodules.cap = cap = DigitalRgbCapture(
            pads, width=W, height=H, sys_clk_freq=1e6,
            meas_clks=FRAME_SYS * 2, frame_timeout=FRAME_SYS * 4,
            avg_log2=AVG_LOG2, pol_clks=FRAME_SYS + 7, vs_lost_log2=5)
        self.comb += [cap.cfg_htotal.eq(G["htotal"]), cap.cfg_phase.eq(phase)]
        if stale:
            # 初めは大きい htotal で取り込み、ラインバッファの末尾まで縞で埋めてから
            # 本来の値にする(Viewer が端子と機種を選ぶときと同じ順)。
            # ★**絵のある行の途中で切り替える。** 4面のどれも黒い行で上書きされた
            #   後に切り替えると、古い絵が残らず、直す前のコードでも通ってしまう
            n = FRAME_SYS * 3 + FRAME_SYS // 2
            t = Signal(max=n + 1)
            self.sync += If(t != n, t.eq(t + 1))
            self.comb += If(t != n, cap.cfg_htotal.eq(W))


def run_capture(phase=16, frames=5, neg_sync=True, **kw):
    dut = CapDUT(phase, neg_sync, **kw)
    lines = {}          # (frame, row) -> [色 × 56]
    tss = {}            # (frame, row) -> timestamp
    res = {}
    n_words = (G["htotal"] + 7) // 8

    def reader():
        cap = dut.cap
        for _ in range(FRAME_SYS * frames):
            if (yield cap.line_valid):
                face = (yield cap.line_face)
                row = (yield cap.line_row)
                frame = (yield cap.line_frame)
                tss[(frame, row)] = (yield cap.line_ts)
                yield cap.line_ack.eq(1)
                yield
                yield cap.line_ack.eq(0)
                px = []
                for w in range(n_words):
                    yield cap.rd_face.eq(face)
                    yield cap.rd_word.eq(w)
                    yield
                    yield
                    d = (yield cap.rd_data) & 0xFFFFFFFF
                    px += [(d >> (4 * k)) & 0xF for k in range(8)]
                lines[(frame, row)] = px
            else:
                yield
        for k in ("meas_vtotal", "meas_vtotal_stable", "meas_frame_lines",
                  "meas_frame_clocks", "meas_hfreq", "out_vactive", "stat_hsum",
                  "stat_pol", "stat_hsw", "stat_vsw"):
            res[k] = (yield getattr(cap, k))

    run_simulation(dut, reader(), clocks={"sys": SYS_PERIOD, "aud": AUD_PERIOD})
    res["ts"] = tss
    return lines, res


def check_ts(tss, label, htotal=G["htotal"]):
    """timestamp がドットクロックの時計で進むこと。1ラインの差は htotal の前後に
    散ってよいが、合計は経過時間 ÷ ドットの長さに合う(時計としてずれない)"""
    keys = sorted(tss)
    frames = sorted({f for f, _ in keys})
    # 最初の2フレームは平均が決まる前。最後は途中かもしれない
    ks = [k for k in keys if frames[1] < k[0] < frames[-1]]
    assert len(ks) > G["vtotal"], f"{label}: ラインが足りない {len(ks)}"
    d = [(tss[b] - tss[a]) & 0xFFFFFFFF for a, b in zip(ks, ks[1:])]
    assert all(abs(x - htotal) <= 1 for x in d), f"{label}: 1ラインの差 {sorted(set(d))}"
    span = sum(d)
    want = len(d) * htotal
    assert abs(span - want) <= 1, f"{label}: {len(d)} ライン分の差の合計 {span}(期待 {want})"
    print(f"{label}: timestamp の1ラインの差 {sorted(set(d))}、{len(d)} ライン分の合計 {span}(期待 {want})")


def check_lines(lines, label, shift=0):
    """最後の完全なフレームの全行・全ドットを期待値と比べる。

    shift は行 0 が生成器の何ライン目か(複合同期は VSYNC と気づくのが遅れる)"""
    frames = sorted({f for f, _ in lines})
    assert len(frames) >= 3, f"{label}: フレームが足りない {frames}"
    f = frames[-2]                      # 最後は途中かもしれない
    rows = sorted(r for ff, r in lines if ff == f)
    assert rows == [2 * y for y in range(G["vtotal"])], f"{label}: 行 {rows}"
    bad = []
    for y in range(G["vtotal"]):
        got = lines[(f, 2 * y)]
        # 送る画素を全部比べる。8画素に満たない末尾(48〜51)も、切り上げた
        # ぶん(52〜55、黒)も
        for x in range(SENT):
            want = expect(x, (y + shift) % G["vtotal"])
            if got[x] != want:
                bad.append((y, x, got[x], want))
    assert not bad, f"{label}: {len(bad)} 画素が違う 例 {bad[:6]}"
    print(f"{label}: フレーム {f} の {G['vtotal']} 行 × {SENT} ドットが一致")


def check_noisy(lines, label, shift=0):
    """ひげを乗せたとき。HS の縁そのものにひげが重なったラインだけは、縁の位置が
    動いて横に 1〜2 ドットずれうる(4ラインに1本まで許す)。行の入れ替わりは許さない"""
    frames = sorted({f for f, _ in lines})
    f = frames[-2]
    assert sorted(r for ff, r in lines if ff == f) == [2 * y for y in range(G["vtotal"])]
    moved = []
    for y in range(G["vtotal"]):
        got = lines[(f, 2 * y)]
        yy = (y + shift) % G["vtotal"]
        near = all(got[x] in [expect(x + d, yy) for d in range(-2, 3)]
                   for x in range(2, SENT - 2))
        assert near, f"{label}: 行 {y} が別のラインの中身 {got}"
        if any(got[x] != expect(x, yy) for x in range(SENT)):
            moved.append(y)
    assert len(moved) <= G["vtotal"] // 4, f"{label}: ずれたラインが多い {moved}"
    print(f"{label}: 全行が正しい位置。横にずれた行 {moved}")


def check_ts_clock(frames=8):
    """★**ライン長が揃わない信号で、timestamp が時計として正しいこと。**

    擬似乱数でラインの長さを 0〜1 ドット弱振り、試験の側でも「平均のドット長で進む
    理想の時計」(取り込みと同じ hsum で毎サイクル step / hsum 進める)を回して、
    HS の縁の時刻で読む。timestamp と理想の時計の差は、整数への切り捨てと検出の
    遅れだけなので、**どのラインでも 1 ドット強の幅に収まる**。

    ★1ラインの差を比べる試験では見分けられない。timestamp は整数で、ここでの
      ずれは 1 ドット未満なので、切り捨てに隠れる(htotal を足すだけだった頃とも
      区別できなかった)。ずれが溜まっていくかどうかで見る。
    ★**1ドット単位では振れない。** 52 ドットのラインで1ドットは 2% で、はずみ車が
      本物の縁を待つ幅(±1/64)を超え、予想位置でラインを始めてしまう。生成器を
      1ドット = 4サイクルで回し、1/4 ドット単位で振る(910 ドットの機種なら
      1ドットは 0.1% で、幅に収まる)"""
    dut = CapDUT(wobble=True, geo=dict(G, dot_div=4))
    cap, gen = dut.cap, dut.src.gen
    step = G["htotal"] << AVG_LOG2
    tss = {}
    edges = []          # HS の縁(生成器の HS パルスの始まり)での理想の時計
    clock = [0.0]

    # ★**時計は読み取りと別の処理で進める。** 同じ処理に入れると、ラインを受け取る
    #   ときに待つサイクルで時計が止まり、理想の時計の方が遅れた
    def ticker():
        hs_d = 0
        for _ in range(FRAME_SYS * frames):
            hsum = (yield cap.stat_hsum)
            if hsum:
                clock[0] += step / hsum
            hs = (yield gen.hs_pulse)
            if hs and not hs_d:
                edges.append(clock[0])
            hs_d = hs
            yield

    def reader():
        for _ in range(FRAME_SYS * frames):
            if (yield cap.line_valid):
                tss[((yield cap.line_frame), (yield cap.line_row))] = (yield cap.line_ts)
                yield cap.line_ack.eq(1)
                yield
                yield cap.line_ack.eq(0)
            yield

    # 1ドット = 4 × 92 = 368(ほかの試験の 366 とほぼ同じ。周期は偶数にする)
    run_simulation(dut, [ticker(), reader()], clocks={"sys": SYS_PERIOD, "aud": 92})
    ks = sorted(tss)
    fs = sorted({f for f, _ in ks})
    ks = [k for k in ks if fs[2] <= k[0] < fs[-1]]
    ts = [tss[k] for k in ks]
    lens = [(b - a) & 0xFFFFFFFF for a, b in zip(ts, ts[1:])]
    assert len(set(lens)) > 1, f"ライン長を振ったのに timestamp の差が一定 {set(lens)}"
    # 取り込んだラインと HS の縁の対応を、差の並びが合う位置で決める
    best = None
    for j in range(len(edges) - len(ts)):
        e = edges[j:j + len(ts)]
        err = [t - x for t, x in zip(ts, e)]
        spread = max(err) - min(err)
        if best is None or spread < best[0]:
            best = (spread, j)
    spread, j = best
    assert spread < 1.5, f"timestamp と理想の時計の差の幅 {spread:.2f}(1.5 未満のはず)"
    print(f"ライン長を振った信号: {len(ts)} ラインで timestamp の差 {sorted(set(lens))}、"
          f"理想の時計との差の幅 {spread:.2f} ドット")


# ---------------- 3. 送出部まで ----------------

BOARD_MAC = bytes([0x02, 0x52, 0x43, 0x58, 0x00, 0x01])
SUBSCRIBER = (convert_ip("192.168.10.3"), proto.DEFAULT_PORT)


class _TvpPads:
    def __init__(self):
        self.r = Signal(8); self.g = Signal(8); self.b = Signal(8)
        self.hs = Signal(reset=1); self.vs = Signal(reset=1)


class _FakeUDPPort:
    def __init__(self, dw=32):
        self.sink = stream.Endpoint(eth_udp_user_description(dw))
        self.source = stream.Endpoint(eth_udp_user_description(dw))


class StreamDUT(Module):
    def __init__(self):
        self.clock_domains.cd_sys = ClockDomain()
        self.clock_domains.cd_pix = ClockDomain()
        self.clock_domains.cd_aud = ClockDomain()
        self.submodules.pads = pads = Pads()
        self.submodules.src = ClockDomainsRenamer("aud")(DigitalRgbSource(pads, G))
        self.port = _FakeUDPPort()
        # TVP 側は何も来ない(選ばれていない側)
        self.submodules.tvp = TvpCapture(_TvpPads(), width=W, height=H)
        self.submodules.drgb = DigitalRgbCapture(
            pads, C(0b11, 2), width=W, height=H, sys_clk_freq=1e6,
            meas_clks=FRAME_SYS * 2, frame_timeout=FRAME_SYS * 4,
            avg_log2=AVG_LOG2)
        self.submodules.sel = CaptureSel(self.tvp, self.drgb, C(1, 1))
        self.submodules.streamer = s = RetroCastXStreamer(
            self.port, 1_000_000, width=W, height=H, fps=200.0,
            announce_period=0.02, mode_period=0.01, sub_timeout=0.5,
            mtu_payload=1472, capture=self.sel, cfg_pll_divide=G["htotal"])
        self.comb += [
            self.drgb.cfg_htotal.eq(s.cfg_pll_divide),
            self.drgb.cfg_phase.eq(s.cfg_phase),
            s.video_src.eq(1),
        ]


def _send_datagram(ep, payload, ip, port):
    words = [int.from_bytes(payload[i:i + 4], "little")
             for i in range(0, len(payload), 4)]
    for i, w in enumerate(words):
        yield ep.data.eq(w); yield ep.ip_address.eq(ip)
        yield ep.src_port.eq(port); yield ep.last.eq(i == len(words) - 1)
        yield ep.valid.eq(1); yield
        while not ((yield ep.valid) and (yield ep.ready)):
            yield
    yield ep.valid.eq(0); yield ep.last.eq(0); yield


def run_stream(frames=5):
    dut = StreamDUT()
    grams = []
    n = FRAME_SYS * frames

    def subscriber():
        for _ in range(60):
            yield
        yield from _send_datagram(dut.port.source,
                                  proto.pack_subscribe(1, announce_only=False,
                                                       mac=BOARD_MAC), *SUBSCRIBER)

    def collector():
        words = []
        yield dut.port.sink.ready.eq(1)
        for _ in range(n):
            snk = dut.port.sink
            if (yield snk.valid) and (yield snk.ready):
                words.append((yield snk.data))
                if (yield snk.last):
                    grams.append(b"".join(w.to_bytes(4, "little") for w in words))
                    words = []
            yield

    run_simulation(dut, [subscriber(), collector()],
                   clocks={"sys": SYS_PERIOD, "aud": AUD_PERIOD, "pix": SYS_PERIOD})
    return grams


def check_stream(grams):
    sent_px = SENT
    lines = {}
    tss = {}
    modes = []
    for g in grams:
        ptype, pkt = proto.parse(g)
        if ptype == proto.TYPE_LINE:
            assert pkt.pixfmt == proto.PIXFMT_RGBI4, f"LINE の pixfmt {pkt.pixfmt}"
            assert pkt.offset_px == 0 and pkt.count_px == sent_px, \
                f"範囲 {pkt.offset_px}+{pkt.count_px}(期待 0+{sent_px})"
            px = [(b >> s) & 0xF for b in pkt.pixels for s in (0, 4)]
            lines[(pkt.frame, pkt.line)] = px
            tss[(pkt.frame, pkt.line)] = pkt.timestamp
        elif ptype == proto.TYPE_MODE:
            modes.append(pkt)
    assert lines, "LINE が1つも来ない"
    assert modes and modes[-1].pixfmt == proto.PIXFMT_RGBI4, "MODE の pixfmt が 6 でない"
    frames = sorted({f for f, _ in lines})
    f = frames[-2]
    bad = []
    for y in range(G["vtotal"]):
        got = lines.get((f, 2 * y))
        assert got is not None, f"送出: フレーム {f} の行 {2 * y} が無い"
        for x in range(SENT):
            if got[x] != expect(x, y):
                bad.append((y, x, got[x], expect(x, y)))
    assert not bad, f"送出: {len(bad)} 画素が違う 例 {bad[:6]}"
    # LINE の timestamp も取り込みの時計のまま届く(1ラインで htotal の前後)
    d = [(tss[(f, 2 * y + 2)] - tss[(f, 2 * y)]) & 0xFFFFFFFF for y in range(G["vtotal"] - 1)]
    assert all(abs(x - G["htotal"]) <= 1 for x in d), f"送出: timestamp の差 {sorted(set(d))}"
    m = modes[-1]
    print(f"送出: LINE pixfmt 6、{sent_px} 画素 = {sent_px // 2} バイトを1パケットで、"
          f"フレーム {f} の全行が一致。MODE htotal {m.htotal} vactive {m.vactive}")


def main():
    print(f"サンプル/ドット {AUD_PERIOD / SYS_PERIOD:.2f}(分数)、"
          f"htotal {G['htotal']}(8の倍数でない)")
    lines, res = run_capture()
    check_lines(lines, "取り込み(位相16)")
    check_ts(res["ts"], "取り込み(位相16)")

    check_ts_clock()
    assert res["stat_pol"] == 0b11, f"極性 {res['stat_pol']:#x}(期待 0x3 = HS/VS とも負極性)"
    assert res["meas_vtotal_stable"] == G["vtotal"], res
    assert res["meas_frame_lines"] == 2 * G["vtotal"], res
    fc = res["meas_frame_clocks"]
    exact = 2 * G["vtotal"] * G["htotal"] * AUD_PERIOD / SYS_PERIOD
    assert abs(fc - exact) <= 2, f"2フレームのクロック数 {fc}(期待 {exact:.1f})"
    assert res["out_vactive"] == 2 * G["vtotal"], res
    # 同期パルスの幅(タイミングチャート)。sys クロックで数える
    k = AUD_PERIOD / SYS_PERIOD
    hsw_exp = G["hs_width"] * k
    vsw_exp = G["vs_width"] * G["htotal"] * k
    assert abs(res["stat_hsw"] - hsw_exp) <= 1.5, f"HS 幅 {res['stat_hsw']}(期待 {hsw_exp:.1f})"
    assert abs(res["stat_vsw"] - vsw_exp) <= 1.5, f"VS 幅 {res['stat_vsw']}(期待 {vsw_exp:.1f})"
    print(f"同期の幅: HS {res['stat_hsw']}(期待 {hsw_exp:.1f}) / VS {res['stat_vsw']}(期待 {vsw_exp:.1f}) クロック")
    hs_exp = round(G["htotal"] * AUD_PERIOD / SYS_PERIOD * (1 << AVG_LOG2))
    assert abs(res["stat_hsum"] - hs_exp) <= (1 << AVG_LOG2), (res["stat_hsum"], hs_exp)
    print(f"測定: vtotal {res['meas_vtotal_stable']} / 2フレーム {fc} クロック "
          f"{res['meas_frame_lines']} ライン / ライン長の合計 {res['stat_hsum']}(期待 {hs_exp})")

    # 正極性の機種(CGA など)でも同じ絵になること
    lines, res = run_capture(neg_sync=False)
    assert res["stat_pol"] == 0b00, f"極性 {res['stat_pol']:#x}(期待 0 = HS/VS とも正極性)"
    check_lines(lines, "取り込み(正極性)")

    # ★8で割り切れない htotal の末尾に、前の設定で取り込んだ絵が残らないこと。
    #   以前は8ドット揃ったときしか書かず、910 ドットの機種で右端の6ドットに古い縞が
    #   残って、Viewer の解像度が 640 でなく 760 と出た(2026-12-17)
    lines, res = run_capture(frames=7, stale=True)
    check_lines(lines, "取り込み(前の設定の絵が残っている)")

    # 短いひげが乗っても同じ絵になること
    lines, res = run_capture(noise=True)
    check_noisy(lines, "取り込み(HS/VS にひげ)")
    assert res["meas_vtotal_stable"] == G["vtotal"], res

    # 複合同期(VS の線は来ない)。VS が行の頭と同時のとき(lead 0)と、インベーダーの
    # ように少し前から始まるとき(lead 4)。ライン数が欠けず、絵が同じこと
    # ★lead 2(4%)と 3(6%)はラインの始まりの許容の近くで、取り違えが起きやすい所
    for sync, neg, lead in (("xor", True, 2), ("xor", True, 3), ("xor", False, 0),
                            ("xor", True, 4), ("or", True, 3), ("or", True, 0)):
        label = f"複合同期 {sync}({'負' if neg else '正'}極性、VS {lead} ドット前)"
        lines, res = run_capture(frames=8, neg_sync=neg, sync=sync,
                                 geo=dict(G, vs_width=3, vs_lead=lead))
        assert res["stat_pol"] == 0b100 | int(neg), f"{label}: {res['stat_pol']:#x}"
        assert res["meas_vtotal_stable"] == G["vtotal"], (label, res)
        check_lines(lines, label, shift=1)
    lines, res = run_capture(frames=8, sync="xor", noise=True,
                             geo=dict(G, vs_width=3, vs_lead=3))
    assert res["meas_vtotal_stable"] == G["vtotal"], res
    check_noisy(lines, "複合同期 xor(ひげあり)", shift=1)

    check_stream(run_stream())
    print("\n[OK] デジタルRGB の取り込み: ドット位置 / 行 / 測定 / RGBI4 の送出 を確認")


if __name__ == "__main__":
    main()

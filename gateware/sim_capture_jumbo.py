#!/usr/bin/env python3
"""ジャンボフレームの検証(実機不要): fake TVP → TvpCapture → RetroCastXStreamer。

`sim_capture_stream.py` と同じ駆動で、SUBSCRIBE の max_payload(offset 14)で
断片の大きさが変わることを確かめる。

- 標準の上限を 60 バイト(RGB555 で 20 画素)、ジャンボの上限を 148 バイト(64 画素)にする
- max_payload = 0(古い Viewer)で購読 → 1ライン 64 画素が 20/20/20/4 の4断片
- max_payload = 148 で購読 → 1ラインが1パケット(64 画素)
- どちらも画素が一致し、全行が揃う

RGB符号化: r=xpix<<3, g=row<<3, b=0 → pix555 = xpix<<10 | row<<5。

実行: .venv/bin/python sim_capture_jumbo.py
"""
import collections, os, sys
sys.path.insert(0, os.path.dirname(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "host", "python"))
from migen import *
from litex.soc.interconnect import stream
from liteeth.common import eth_udp_user_description
from retrocastx import protocol as proto
from retrocastx_capture import TvpCapture
from retrocastx_stream import RetroCastXStreamer, convert_ip

SYS = 1_000_000
# H は「半ラインスロット数」。行位置が常に2倍グリッドになったので、有効行 NL 本を
# 収めるには H = 2*NL が要る(row_bits = log2(H) がスロット番号の幅で、これを
# 超えると折り返して上書きされる)。
W, NL, NF, VOFF = 64, 4, 8, 2
STD, JUMBO = 60, 148
H = 2 * NL
BOARD_MAC = bytes([0x02, 0x52, 0x43, 0x58, 0x00, 0x01])
SUBSCRIBER = (convert_ip("192.168.10.3"), proto.DEFAULT_PORT)


class _Pads:
    def __init__(self):
        self.r = Signal(8); self.g = Signal(8); self.b = Signal(8)
        self.hs = Signal(reset=1); self.vs = Signal(reset=1)


class _FakeUDPPort:
    def __init__(self, dw=32):
        self.sink = stream.Endpoint(eth_udp_user_description(dw))
        self.source = stream.Endpoint(eth_udp_user_description(dw))


class DUT(Module):
    def __init__(self, max_payload):
        self.max_payload = max_payload
        self.clock_domains.cd_sys = ClockDomain()
        self.clock_domains.cd_pix = ClockDomain()
        self.pads = _Pads()
        self.port = _FakeUDPPort()
        self.submodules.cap = TvpCapture(self.pads, width=W, height=H, nface=NF,
                                         hs_offset=1, vs_offset=VOFF)
        self.submodules.streamer = RetroCastXStreamer(
            self.port, SYS, width=W, height=H, fps=200.0,
            announce_period=0.02, mode_period=0.01, sub_timeout=0.05,
            mtu_payload=STD, jumbo_payload=JUMBO, capture=self.cap)


def expect_pix(x, row):
    return (((x << 3) & 0xFF) >> 3 << 10) | ((row & 0x1F) << 5)


def _send_datagram(ep, payload, ip, port):
    words = [int.from_bytes(payload[i:i+4], "little")
             for i in range(0, len(payload), 4)]
    for i, w in enumerate(words):
        yield ep.data.eq(w); yield ep.ip_address.eq(ip)
        yield ep.src_port.eq(port); yield ep.last.eq(i == len(words)-1)
        yield ep.valid.eq(1); yield
        while not ((yield ep.valid) and (yield ep.ready)):
            yield
    yield ep.valid.eq(0); yield ep.last.eq(0); yield


def subscriber(dut):
    for _ in range(60):
        yield
    yield from _send_datagram(dut.port.source,
                              proto.pack_subscribe(1, announce_only=False,
                                                   mac=BOARD_MAC,
                                                   max_payload=dut.max_payload),
                              *SUBSCRIBER)


def tvp_driver(dut):
    p = dut.pads
    for _ in range(120):
        yield
    for f in range(4):                         # 4フレーム
        yield p.vs.eq(0); yield
        yield p.vs.eq(1)
        for _ in range(4):
            yield
        first = VOFF - 1
        for L in range(first + NL + 1):
            yield p.hs.eq(0); yield
            yield p.hs.eq(1); yield
            yield
            row_eff = L - first
            if 0 <= row_eff < NL:
                for xp in range(W):
                    yield p.r.eq((xp << 3) & 0xFF)
                    yield p.g.eq((row_eff << 3) & 0xFF)
                    yield p.b.eq(0); yield
                yield p.r.eq(0); yield p.g.eq(0)
                for _ in range(20):            # ライン間ギャップ(TXが追いつく余裕)
                    yield
            else:
                for _ in range(W + 8):
                    yield
    for _ in range(400):
        yield


def collector(dut, out, n_cycles):
    cycle = 0
    words, meta = [], None
    yield dut.port.sink.ready.eq(1)
    while cycle < n_cycles:
        snk = dut.port.sink
        if (yield snk.valid) and (yield snk.ready):
            if not words:
                meta = ((yield snk.length),)
            words.append((yield snk.data))
            if (yield snk.last):
                payload = b"".join(w.to_bytes(4, "little") for w in words)
                out.append(payload)
                words, meta = [], None
        yield
        cycle += 1


def run(max_payload):
    dut = DUT(max_payload)
    grams = []
    run_simulation(
        dut,
        [subscriber(dut), tvp_driver(dut), collector(dut, grams, 60_000)],
        clocks={"sys": 10, "pix": 10})
    lines = [pkt for ptype, pkt in map(proto.parse, grams) if ptype == proto.TYPE_LINE]
    assert lines, "LINEパケットが1つも出ていない"
    by_line = collections.defaultdict(list)
    for pkt in lines:
        px = [int.from_bytes(pkt.pixels[2*j:2*j+2], "little") for j in range(pkt.count_px)]
        for j, v in enumerate(px):
            x = pkt.offset_px + j
            exp = expect_pix(x, pkt.line // 2)
            assert v == exp, (f"row{pkt.line} x{x}: got={v:#06x} exp={exp:#06x} "
                              f"(off={pkt.offset_px} cnt={pkt.count_px})")
        by_line[(pkt.frame, pkt.line)].append((pkt.offset_px, pkt.count_px))
    assert set(k[1] for k in by_line) == set(range(0, H, 2)), "全行が揃っていない"
    biggest = max(20 + 2 * c for p in lines for c in [p.count_px])
    return by_line, biggest


def main():
    std, big_std = run(0)
    jmb, big_jmb = run(JUMBO)
    full = [k for k, v in std.items() if sum(c for _, c in v) == W]
    assert full, "標準で1ライン丸ごと届いた行が無い"
    for k in full:
        assert std[k] == [(0, 20), (20, 20), (40, 20), (60, 4)], f"標準の断片: {std[k]}"
    assert big_std <= STD, f"標準なのに {big_std} バイトのパケットが出た"
    full_j = [k for k, v in jmb.items() if sum(c for _, c in v) == W]
    assert full_j, "ジャンボで1ライン丸ごと届いた行が無い"
    for k in full_j:
        assert jmb[k] == [(0, W)], f"ジャンボなのに割れた: {jmb[k]}"
    assert big_jmb <= JUMBO
    print(f"max_payload=0   : 1ライン = {std[full[0]]}(最大 {big_std} バイト)")
    print(f"max_payload={JUMBO}: 1ライン = {jmb[full_j[0]]}(最大 {big_jmb} バイト)")
    print("\n[OK] ジャンボフレーム: 頼んだ購読者だけ大きく切る / 頼まなければ標準 / 画素一致")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""複数の LINE を1つの UDP にまとめる機能の検証(実機不要)。

1. `LineBundler` 単体: 乱数の長さ・種別・宛先・間隔・ready で流し、中身と順序が
   保たれること、上限を超えないこと、LINE 以外と別の宛先を混ぜないこと
2. fake TVP → TvpCapture → RetroCastXStreamer: 頼めばまとまり、頼まなければ
   1ライン1パケット。画素は一致し、seq は1ラインに1つずつ連続する。
   フレームの終わりの行が次のフレームまで残らない

実行: .venv/bin/python sim_capture_bundle.py
"""
import multiprocessing, os, random, sys
sys.path.insert(0, os.path.dirname(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "host", "python"))
from migen import *
from litex.soc.interconnect import stream
from liteeth.common import eth_udp_user_description
from retrocastx import protocol as proto
from retrocastx_bundle import LineBundler
from retrocastx_capture import TvpCapture
from retrocastx_stream import RetroCastXStreamer
import sim_capture_jumbo as J

LIMIT = 400          # 64 画素の LINE(148 バイト)が2つ入り、3つは入らない


def unit():
    rnd = random.Random(5)
    # 深さ 128 ワード = 512 バイト。上限 400 が2つは入らないので、満杯で待つ経路も通る
    dut = LineBundler(eth_udp_user_description(32), 34600, LIMIT, depth=128, timeout_bits=7)
    sent, got = [], []          # (種別, 宛先, 中身)
    for i in range(400):
        line = rnd.random() < 0.8
        n = rnd.choice([5, 6, 20, 37, 60, 100])
        w = [0x52 | ((0 if line else rnd.choice([1, 2, 3, 5])) << 16), i] + \
            [rnd.getrandbits(32) for _ in range(n - 2)]
        dst = (1, 34600) if line or rnd.random() < 0.5 else (2, 999)
        sent.append((line, dst, w))

    def drive():
        yield dut.enable.eq(1); yield dut.limit.eq(LIMIT)
        s = dut.sink
        for line, (ip, port), w in sent:
            for k, v in enumerate(w):
                yield s.valid.eq(1); yield s.data.eq(v); yield s.last.eq(k == len(w) - 1)
                yield s.ip_address.eq(ip); yield s.dst_port.eq(port)
                yield s.length.eq(4 * len(w) if k == 0 else 77 * 4); yield
                while not (yield s.ready):
                    yield
                # 先頭を受け取った後は、宛先と長さが変わっても影響しないこと
                ip, port = 9, 9
            yield s.valid.eq(0); yield s.last.eq(0)
            for _ in range(rnd.choice([0, 0, 1, 3, 20, 300])):
                yield
        for _ in range(2000):
            yield

    @passive
    def sink():
        s, cur = dut.source, []
        while True:
            yield s.ready.eq(rnd.random() < 0.6); yield
            if (yield s.valid) and (yield s.ready):
                cur.append((yield s.data))
                hdr = ((yield s.ip_address), (yield s.dst_port), (yield s.length))
                if (yield s.last):
                    assert hdr[2] == 4 * len(cur), (hdr, len(cur))
                    got.append((hdr[:2], cur)); cur = []

    run_simulation(dut, [drive(), sink()])
    i = multi = 0
    for dst, words in got:
        assert 4 * len(words) <= LIMIT, "上限を超えた"
        k = 0
        while words:
            line, d, w = sent[i]
            assert d == dst and words[:len(w)] == w, f"{i} 番目の中身か宛先が違う"
            assert line or (k == 0 and len(words) == len(w)), "LINE 以外が混ざった"
            words = words[len(w):]; i += 1; k += 1
        multi += k > 1
    assert i == len(sent), f"{len(sent)} 個送って {i} 個しか出ていない"
    assert multi > 20
    print(f"[単体] {i} パケット → {len(got)} データグラム(うち {multi} 個が複数入り)")


class DUT(Module):
    def __init__(self):
        self.clock_domains.cd_sys = ClockDomain()
        self.clock_domains.cd_pix = ClockDomain()
        self.pads = J._Pads()
        self.port = J._FakeUDPPort()
        self.submodules.cap = TvpCapture(self.pads, width=J.W, height=J.H, nface=J.NF,
                                         hs_offset=1, vs_offset=J.VOFF)
        self.submodules.streamer = RetroCastXStreamer(
            self.port, J.SYS, width=J.W, height=J.H, fps=200.0,
            announce_period=0.02, mode_period=0.01, sub_timeout=0.05,
            mtu_payload=J.STD, jumbo_payload=LIMIT, bundle=True, capture=self.cap)


def stream_run(bundle):
    dut, grams = DUT(), []

    def subscriber():
        for _ in range(60):
            yield
        yield from J._send_datagram(
            dut.port.source,
            proto.pack_subscribe(1, mac=J.BOARD_MAC, max_payload=LIMIT, bundle=bundle),
            *J.SUBSCRIBER)

    run_simulation(dut, [subscriber(), J.tvp_driver(dut), J.collector(dut, grams, 5_000)],
                   clocks={"sys": 10, "pix": 10})
    counts, rows, last_seq = [], set(), None
    for g in grams:
        assert len(g) <= LIMIT
        parts = [proto.parse(p) for p in proto.split(g)]
        if parts[0][0] == proto.TYPE_LINE:
            counts.append(len(parts))
            assert len({p.frame for _, p in parts}) == 1, "フレームをまたいでまとめた"
        for t, p in parts:
            # 購読が始まる前の ANNOUNCE は seq を進めない
            if last_seq is None and t == proto.TYPE_INFO:
                continue
            if last_seq is not None:
                assert p.seq == (last_seq + 1) & 0xFFFF, f"seq が飛んだ {last_seq}→{p.seq}"
            last_seq = p.seq
            if t != proto.TYPE_LINE:
                continue
            for j in range(p.count_px):
                v = int.from_bytes(p.pixels[2*j:2*j+2], "little")
                assert v == J.expect_pix(p.offset_px + j, p.line // 2), "画素が違う"
            rows.add((p.frame, p.line))
    assert {r for _, r in rows} == set(range(0, J.H, 2)), "全行が揃っていない"
    return counts, rows


def main():
    # 3つは独立なので並べて回す
    with multiprocessing.get_context("spawn").Pool(3) as pool:
        u = pool.apply_async(unit)
        a, b = (pool.apply_async(stream_run, (k,)) for k in (False, True))
        u.get(); off, rows_off = a.get(); on, rows_on = b.get()
    assert max(off) == 1, "頼んでいないのにまとめた"
    assert max(on) == 2 and len(on) < len(off)
    assert rows_on == rows_off, "まとめたら行が減った"
    print(f"[全体] 頼まない: {sum(off)} ライン = {len(off)} データグラム / "
          f"頼む: {sum(on)} ライン = {len(on)} データグラム")
    print("\n[OK] まとめ送り: 順序・画素・seq が保たれ、頼んだ購読者だけに効く")


if __name__ == "__main__":
    main()

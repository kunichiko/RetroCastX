#!/usr/bin/env python3
"""RetroCastXStreamer のMigenシミュレーション(実機不要の検証)。

UDPポートを模したエンドポイントを直結し、2シナリオで検証する:

A) プログレッシブ + ライン断片化(小MTU):
   - SUBSCRIBE(ANNOUNCE_ONLY)への ANNOUNCE ユニキャスト返信
   - SUBSCRIBE でのストリーム送り先切替(MODE が LINE に先行)
   - 断片の offset/count が host 側 protocol.fragment_line と一致、
     LAST_FRAGMENT は最終断片のみ、断片タイムスタンプ = ライン先頭 + offset
   - 再構成フレームが pattern.make_frame と(RGB555量子化を除き)ビット一致
   - 購読タイムアウトでストリーム停止
D) 送り先の後勝ち(RENEW):
   - 後から来た通常 SUBSCRIBE が送り先を奪う
   - 奪われた側の RENEW では奪い返せず、ANNOUNCE で「送信中・宛先は別」と返る
   - 送り先の RENEW には「宛先はあなた」と返る
E) ANNOUNCE の「あなた宛」と宛先の食い違い:
   - 別の Viewer の発見の問いかけが送出中に挟まっても、送り先へ届く ANNOUNCE は
     必ず「あなた宛」、それ以外へ届くものは必ず「あなた宛でない」
   - 送り先に届く seq は飛ばない(購読者以外へのパケットは seq を消費しない)
B) インターレース:
   - MODE mflags bit0、vactive=フルフレーム行数
   - frame=フィールド毎+1、FIELD_ODD=フィールド極性、行番号の偶奇=極性
   - 受信側で自然に weave 合成(fill≈0.5/フィールド)、内容の行単位一致

実行: .venv/bin/python sim_stream.py
"""
import os
import random
import sys

import numpy as np

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "host", "python"))
from retrocastx import pattern, protocol as proto           # noqa: E402
from retrocastx.receiver import FrameAssembler              # noqa: E402

from migen import *                                         # noqa: E402
from migen.sim import run_simulation                        # noqa: E402
from litex.soc.interconnect import stream                   # noqa: E402
from liteeth.common import eth_udp_user_description         # noqa: E402

from retrocastx_stream import RetroCastXStreamer, convert_ip  # noqa: E402

SYS = 1_000_000
W, H = 64, 32
ANN_PERIOD, MODE_PERIOD, SUB_TIMEOUT = 0.004, 0.003, 0.020

PROBER = (convert_ip("192.168.10.2"), 40001)   # discover相当(ANNOUNCE_ONLY)
SUBSCRIBER = (convert_ip("192.168.10.3"), proto.DEFAULT_PORT)
STRANGER = (convert_ip("192.168.10.9"), 7000)  # 宛先MAC不一致の購読者(無視される)
SUBSCRIBE_AT = 600

BOARD_MAC = bytes([0x02, 0x52, 0x43, 0x58, 0x00, 0x01])
OTHER_MAC = bytes([0x02, 0x52, 0x43, 0x58, 0x00, 0x99])


class _FakeUDPPort:
    def __init__(self, dw=32):
        self.sink = stream.Endpoint(eth_udp_user_description(dw))
        self.source = stream.Endpoint(eth_udp_user_description(dw))


class DUT(Module):
    def __init__(self, fps, mtu_payload, interlace, n_audio=0, audio_nsamples=16):
        self.port = _FakeUDPPort()
        self.audio_eps = [stream.Endpoint([("data", 32)]) for _ in range(n_audio)]
        self.audio_rates = [48000, 44100, 32000, 48000][:n_audio]
        self.submodules.streamer = RetroCastXStreamer(
            self.port, SYS, width=W, height=H, fps=fps,
            announce_period=ANN_PERIOD, mode_period=MODE_PERIOD,
            sub_timeout=SUB_TIMEOUT, mtu_payload=mtu_payload,
            interlace=interlace,
            audio_sources=list(zip(self.audio_eps, self.audio_rates)),
            audio_nsamples=audio_nsamples)


def _send_datagram(ep, payload: bytes, ip: int, port: int):
    assert len(payload) % 4 == 0
    words = [int.from_bytes(payload[i:i + 4], "little")
             for i in range(0, len(payload), 4)]
    for i, w in enumerate(words):
        yield ep.data.eq(w)
        yield ep.ip_address.eq(ip)
        yield ep.src_port.eq(port)
        yield ep.last.eq(i == len(words) - 1)
        yield ep.valid.eq(1)
        yield
        while not ((yield ep.valid) and (yield ep.ready)):
            yield
    yield ep.valid.eq(0)
    yield ep.last.eq(0)
    yield


def driver(dut):
    for _ in range(100):
        yield
    # 発見プローブ(ワイルドカードMAC)
    yield from _send_datagram(dut.port.source,
                              proto.pack_subscribe(0, announce_only=True),
                              *PROBER)
    for _ in range(150):
        yield
    # 別ボード宛の本購読 → このボードは無視するはず
    yield from _send_datagram(dut.port.source,
                              proto.pack_subscribe(5, announce_only=False,
                                                   mac=OTHER_MAC),
                              *STRANGER)
    for _ in range(SUBSCRIBE_AT - 280):
        yield
    # 自ボードMACを指名した本購読
    yield from _send_datagram(dut.port.source,
                              proto.pack_subscribe(1, announce_only=False,
                                                   mac=BOARD_MAC),
                              *SUBSCRIBER)


def collector(dut, out, n_cycles, stall=0):
    """stall > 0 なら、ときどき最大 stall サイクル ready を落とす(実機の UDP
    送信側がヘッダを足したり前のパケットを送り出したりしている間に当たる)。"""
    rnd = random.Random(1)
    cycle = 0
    hold = 0
    words, meta = [], None
    while cycle < n_cycles:
        snk = dut.port.sink
        if (yield snk.valid) and (yield snk.ready):
            if not words:
                meta = (cycle, (yield snk.ip_address), (yield snk.dst_port),
                        (yield snk.length))
            words.append((yield snk.data))
            if (yield snk.last):
                payload = b"".join(w.to_bytes(4, "little") for w in words)
                start, ip, port, length = meta
                assert len(payload) == length, \
                    "length field %d != stream length %d" % (length, len(payload))
                out.append((start, ip, port, payload))
                words, meta = [], None
        if stall and not hold and rnd.random() < 0.05:
            hold = rnd.randrange(stall)
        if hold:
            hold -= 1
            yield snk.ready.eq(0)
        else:
            yield snk.ready.eq(int(rnd.random() < 0.8))
        yield
        cycle += 1


def run_dut(fps, mtu_payload, interlace, n_cycles, n_audio=0,
            audio_nsamples=16, extra_gens=(), drv=driver, stall=0):
    dut = DUT(fps, mtu_payload, interlace, n_audio, audio_nsamples)
    datagrams = []
    gens = [drv(dut), collector(dut, datagrams, n_cycles, stall)]
    gens += [g(dut) for g in extra_gens]
    run_simulation(dut, gens)
    return datagrams


def quantize(img):
    return pattern.rgb555_to_rgb888(pattern.rgb888_to_rgb555(img))


def scenario_a():
    """プログレッシブ + 断片化(MTUペイロード60B → 20px×3 + 4px)。"""
    fps, mtu, n_cycles = 300.0, 60, 30_000
    datagrams = run_dut(fps, mtu, False, n_cycles)
    htotal = int(W * 1.28)
    expected_frags = proto.fragment_line(W, proto.PIXFMT_RGB555, mtu)
    assert len(expected_frags) == 4

    ann_to_prober = 0
    modes, lines = [], []
    first_stream_types = []
    asm = FrameAssembler()
    completed = []
    for start, ip, port, payload in datagrams:
        ptype, pkt = proto.parse(payload)
        if ptype == proto.TYPE_INFO and (ip, port) == PROBER:
            ann_to_prober += 1
        if (ip, port) == SUBSCRIBER and ptype in (proto.TYPE_MODE, proto.TYPE_LINE):
            first_stream_types.append(ptype)
        if ptype == proto.TYPE_MODE:
            modes.append(pkt)
        if ptype == proto.TYPE_LINE:
            assert (ip, port) == SUBSCRIBER
            lines.append((start, pkt))
        completed += asm.feed(payload)
    completed += asm.flush()

    assert ann_to_prober >= 1
    assert first_stream_types and first_stream_types[0] == proto.TYPE_MODE
    m = modes[0]
    assert (m.hactive, m.vactive, m.mflags) == (W, H, 0)
    # MODE の末尾(caps bit3)。テストパターンは測っていないので組は 0、sys クロックは付く
    assert (m.frame_clocks, m.frame_lines, m.sys_clk_hz) == (0, 0, int(SYS)), \
        f"MODE の末尾が違う: {(m.frame_clocks, m.frame_lines, m.sys_clk_hz)}"

    # MAC不一致のSUBSCRIBEは完全に無視される(応答もストリームも無し)
    assert not any((ip, port) == STRANGER for _, ip, port, _ in datagrams), \
        "board responded to a SUBSCRIBE addressed to another MAC"
    first_line_at = min(start for start, _ in lines)
    assert first_line_at > SUBSCRIBE_AT, \
        "stream started before the MAC-matched SUBSCRIBE"

    # 断片構造: offset/countの列がhost実装と一致、LAST_FRAGMENTは最終断片のみ
    by_line = {}
    for _, pkt in lines:
        by_line.setdefault((pkt.frame, pkt.line), []).append(pkt)
    for key, frags in by_line.items():
        got = [(p.offset_px, p.count_px) for p in frags]
        assert got == expected_frags, "frag layout %s != %s at %s" % (
            got, expected_frags, key)
        assert [p.last_fragment for p in frags] == [False, False, False, True]
        # 断片タイムスタンプ = ライン先頭 + offset(ドットクロック)
        base = frags[0].timestamp
        for p in frags:
            assert (p.timestamp - base) & 0xFFFFFFFF == p.offset_px, \
                "fragment timestamp mismatch at %s" % (key,)
    # ライン間のタイムスタンプ歩進 = htotal
    for (f, y), frags in by_line.items():
        nxt = by_line.get((f, y + 1))
        if nxt:
            delta = (nxt[0].timestamp - frags[0].timestamp) & 0xFFFFFFFF
            assert delta == htotal

    assert asm.lost_packets == 0 and asm.orphan_lines == 0
    full = [(fidx, img) for fidx, img, fill in completed if fill == 1.0]
    assert len(full) >= 3, "too few complete frames: %d" % len(full)
    for fidx, img in full:
        assert np.array_equal(img, quantize(pattern.make_frame(W, H, fidx))), \
            "frame %d content mismatch" % fidx

    # 購読タイムアウト後の停止
    sub_expire = SUBSCRIBE_AT + int(SYS * SUB_TIMEOUT)
    last_line = max(start for start, _ in lines)
    assert last_line < sub_expire + 2000
    print("A(fragmentation): OK — %d frames bit-exact, %d LINE pkts "
          "(%d frags/line), stream stopped by %d" % (
              len(full), len(lines), len(expected_frags), last_line))


def scenario_b():
    """インターレース(フィールドレート300、16行/フィールド、単一断片)。"""
    fps, n_cycles = 300.0, 30_000
    datagrams = run_dut(fps, 1472, True, n_cycles)

    modes, lines = [], []
    asm = FrameAssembler()
    completed = []
    for start, ip, port, payload in datagrams:
        ptype, pkt = proto.parse(payload)
        if ptype == proto.TYPE_MODE:
            modes.append(pkt)
        if ptype == proto.TYPE_LINE:
            lines.append(pkt)
        completed += asm.feed(payload)
    completed += asm.flush()

    m = modes[0]
    assert m.mflags & proto.MFLAG_INTERLACE, "MODE interlace flag missing"
    assert (m.hactive, m.vactive) == (W, H)

    for pkt in lines:
        parity = pkt.frame & 1                    # フィールド極性(frame=フィールド毎+1)
        assert (pkt.flags >> 1) & 1 == parity, "FIELD_ODD mismatch"
        assert pkt.line & 1 == parity, "row parity mismatch"
        assert pkt.last_fragment

    # weave: 各フィールド完了時、当該極性の行=当フィールド、逆極性=前フィールドの内容。
    # fill=0.5 は「そのフィールドの行が全部来た」ことを意味する(1フィールド=全行の半分)。
    fields = {fidx: img for fidx, img, fill in completed
              if abs(fill - 0.5) < 1e-6}
    assert len(fields) >= 3, "too few complete fields: %d" % len(fields)
    checked = 0
    for fidx, img in sorted(fields.items()):
        # 逆極性の行の期待値は前フィールド由来なので、前フィールドが欠けていると
        # 検査できない。SUBSCRIBE はフィールドの途中で届くので最初のフィールドは
        # 必ず頭が欠ける(実測で field 0 は 16行中15行)。fidx>=1 で除けるのは
        # 「前フィールドが存在しない」場合だけで、「前フィールドが不完全」は
        # 除けていなかった。前フィールドが揃っているかで判定する。
        if fidx - 1 not in fields:
            continue
        cur = quantize(pattern.make_frame(W, H, fidx))
        prv = quantize(pattern.make_frame(W, H, fidx - 1))
        p = fidx & 1
        assert np.array_equal(img[p::2], cur[p::2]), \
            "field %d own-parity rows mismatch" % fidx
        assert np.array_equal(img[1 - p::2], prv[1 - p::2]), \
            "field %d previous-field rows mismatch" % fidx
        checked += 1
    assert checked >= 2
    assert asm.lost_packets == 0 and asm.orphan_lines == 0
    print("B(interlace): OK — %d fields verified (weave row-exact), "
          "%d LINE pkts" % (checked, len(lines)))


CONFIGURER = (convert_ip("192.168.10.4"), 5000)
NSAMP = 16
MASK_SET_AT = 8000


def scenario_c():
    """音声2ソース + CONFIG(マスク変更・ArgusXレジスタ・応答)。"""
    fps, n_cycles = 300.0, 24_000

    def audio_pusher(k, period):
        def gen(dut):
            ep = dut.audio_eps[k]
            for _ in range(700):
                yield
            # 注意: 無限ループにするとrun_simulationが終わらない(全ジェネレータ
            # 終了で完了する仕様)ため、サイクル数に見合う回数で打ち切る
            for i in range((n_cycles - 700) // period):
                yield ep.data.eq(((0xF000 | (k << 8) | (i & 0xFF)) << 16)
                                 | (k << 12) | (i & 0xFFF))
                yield ep.valid.eq(1)
                yield
                yield ep.valid.eq(0)
                for _ in range(period - 1):
                    yield
        return gen

    def config_sender(dut):
        for _ in range(MASK_SET_AT):
            yield
        # 他ボード宛のマスク変更 → 無視される(応答なし・マスク不変)はず
        yield from _send_datagram(dut.port.source,
                                  proto.pack_config(9, proto.CFG_TARGET_BOARD,
                                                    proto.CFG_OP_SET,
                                                    proto.CFG_KEY_AUDIO_ENABLE,
                                                    0b000, mac=OTHER_MAC),
                                  *STRANGER)
        for _ in range(300):
            yield
        # src1/src2 を無効化(src0 と v1.0 で足した src3 を残す)。
        # bit3 が4bit目まで届いていることもここで確かめる
        yield from _send_datagram(dut.port.source,
                                  proto.pack_config(10, proto.CFG_TARGET_BOARD,
                                                    proto.CFG_OP_SET,
                                                    proto.CFG_KEY_AUDIO_ENABLE,
                                                    0b1001, mac=BOARD_MAC),
                                  *CONFIGURER)
        for _ in range(3000):
            yield
        yield from _send_datagram(dut.port.source,
                                  proto.pack_config(11, proto.CFG_TARGET_ARGUSX,
                                                    proto.CFG_OP_SET,
                                                    proto.CFG_KEY_ARGUSX_INPUT,
                                                    0x1234, mac=BOARD_MAC),
                                  *CONFIGURER)
        for _ in range(2000):
            yield
        yield from _send_datagram(dut.port.source,
                                  proto.pack_config(12, proto.CFG_TARGET_ARGUSX,
                                                    proto.CFG_OP_GET,
                                                    proto.CFG_KEY_ARGUSX_INPUT,
                                                    mac=proto.WILDCARD_MAC),
                                  *CONFIGURER)

    # v1.0 基板と同じ4系統(アナログ3 + S/PDIF)
    datagrams = run_dut(fps, 1472, False, n_cycles, n_audio=4,
                        audio_nsamples=NSAMP,
                        extra_gens=(*(audio_pusher(k, 25) for k in range(4)),
                                    config_sender))

    audio = {0: [], 1: [], 2: [], 3: []}
    replies = []
    asm = FrameAssembler()
    for start, ip, port, payload in datagrams:
        ptype, pkt = proto.parse(payload)
        if ptype == proto.TYPE_AUDIO:
            assert (ip, port) == SUBSCRIBER, "AUDIO sent to non-subscriber"
            audio[pkt.source].append((start, pkt))
        if ptype == proto.TYPE_CONFIG:
            assert (ip, port) == CONFIGURER, "CONFIG reply to wrong sender"
            replies.append((start, pkt))
        # ★**購読者に届くものだけを組み立てに渡す**(Viewer の映像用ソケットと同じ)。
        #   以前は全部を渡していたので、別の送り元への CONFIG 応答が seq を消費しても
        #   飛びにならず、実機で出ていた見かけの lost を見逃していた
        if (ip, port) == SUBSCRIBER:
            asm.feed(payload)

    # AUDIOパケットの構造とペイロード連続性(FIFO経由でサンプル欠落なし)
    for k in range(4):
        assert audio[k], "no AUDIO packets for source %d" % k
        first = audio[k][0][1]
        assert first.nsamples == NSAMP and first.format == proto.AUDIO_FMT_PCM16
        assert first.rate_hz == (48000, 44100, 32000, 48000)[k]
        seqs = []
        for _, pkt in audio[k]:
            for i in range(pkt.nsamples):
                l = int.from_bytes(pkt.samples[4 * i:4 * i + 2], "little")
                r = int.from_bytes(pkt.samples[4 * i + 2:4 * i + 4], "little")
                assert (l >> 12) == k and (r >> 8) & 0xF == k, \
                    "source %d sample tagged wrong: %04x/%04x" % (k, l, r)
                seqs.append(l & 0xFFF)
        expect = list(range(seqs[0], seqs[0] + len(seqs)))
        assert seqs == [s & 0xFFF for s in expect], \
            "source %d sample continuity broken" % k

    # マスク変更後: src1/src2 のAUDIOは止まり、src0/src3 は続く
    slack = 2500  # 変更前に溜まった分+送出中の1パケット
    for k in (1, 2):
        last = max(start for start, _ in audio[k])
        assert last < MASK_SET_AT + slack, \
            "src%d still streaming after mask change" % k
    for k in (0, 3):
        assert max(start for start, _ in audio[k]) > MASK_SET_AT + slack, \
            "src%d stopped unexpectedly" % k

    # CONFIG応答: 値・エコー・REPLYフラグ・応答元MAC。
    # 他ボード宛(OTHER_MAC)は応答なし=3件のみ。ワイルドカードには応答する
    assert len(replies) == 3, "expected 3 CONFIG replies, got %d" % len(replies)
    vals = [(p.target, p.op, p.key, p.value, p.is_reply) for _, p in replies]
    assert vals[0] == (proto.CFG_TARGET_BOARD, proto.CFG_OP_SET,
                       proto.CFG_KEY_AUDIO_ENABLE, 0b1001, True)
    assert vals[1] == (proto.CFG_TARGET_ARGUSX, proto.CFG_OP_SET,
                       proto.CFG_KEY_ARGUSX_INPUT, 0x1234, True)
    assert vals[2] == (proto.CFG_TARGET_ARGUSX, proto.CFG_OP_GET,
                       proto.CFG_KEY_ARGUSX_INPUT, 0x1234, True)
    assert all(p.mac == BOARD_MAC for _, p in replies), \
        "CONFIG reply must carry the board's own MAC"

    assert asm.lost_packets == 0, "phantom loss with audio: %d" % asm.lost_packets
    print("C(audio+config): OK — %s AUDIO pkts (src0..3), samples "
          "contiguous, 3 CONFIG replies verified" % (
              "/".join(str(len(audio[k])) for k in range(4))))


VIEWER_A = (convert_ip("192.168.10.3"), 50001)
VIEWER_B = (convert_ip("192.168.10.4"), 50002)
TAKE_A, TAKE_B, RENEW_A, RENEW_B = 100, 1500, 3000, 4500


def scenario_d():
    """2つの Viewer: 後勝ちで奪え、奪われた側の延長(RENEW)では奪い返せない。"""
    fps, mtu, n_cycles = 300.0, 60, 6_500
    done = {}

    def drv(dut):
        steps = [(TAKE_A, False, VIEWER_A), (TAKE_B, False, VIEWER_B),
                 (RENEW_A, True, VIEWER_A), (RENEW_B, True, VIEWER_B)]
        t = 0
        for i, (at, renew, who) in enumerate(steps):
            while t < at:
                yield
                t += 1
            yield from _send_datagram(
                dut.port.source,
                proto.pack_subscribe(i, mac=BOARD_MAC, renew=renew), *who)
            t += 5
            done[at] = t

    datagrams = run_dut(fps, mtu, False, n_cycles, drv=drv)
    stream_types = (proto.TYPE_MODE, proto.TYPE_LINE)
    to_a = [s for s, ip, port, p in datagrams
            if (ip, port) == VIEWER_A and proto.parse(p)[0] in stream_types]
    to_b = [s for s, ip, port, p in datagrams
            if (ip, port) == VIEWER_B and proto.parse(p)[0] in stream_types]
    assert to_a and min(to_a) < TAKE_B, "A never got the stream"
    # B の SUBSCRIBE 以降は A に流れない(送出中だった1パケットの分だけ余裕を見る)
    late_a = [s for s in to_a if s > done[TAKE_B] + 40]
    assert not late_a, "stream still went to A after B took over: %s" % late_a[:5]
    # A の RENEW のあとも B に流れ続ける(奪い返していない)
    assert any(s > done[RENEW_A] + 200 for s in to_b), "A's RENEW stole the stream back"

    def first_ann(who, after):
        for s, ip, port, p in datagrams:
            if s > after and (ip, port) == who:
                ptype, pkt = proto.parse(p)
                if ptype == proto.TYPE_INFO:
                    return pkt.flags
        raise AssertionError("no ANNOUNCE to %r after %d" % (who, after))

    f_a = first_ann(VIEWER_A, done[RENEW_A])
    assert f_a == proto.ANN_FLAG_OWNER_INFO | proto.ANN_FLAG_STREAMING, hex(f_a)
    f_b = first_ann(VIEWER_B, done[RENEW_B])
    assert f_b == (proto.ANN_FLAG_OWNER_INFO | proto.ANN_FLAG_STREAMING
                   | proto.ANN_FLAG_YOURS), hex(f_b)
    f_take = first_ann(VIEWER_A, done[TAKE_A])
    assert f_take & proto.ANN_FLAG_YOURS, "reply to A's SUBSCRIBE lacks YOURS"
    print("D(take-over): OK — later SUBSCRIBE wins, RENEW does not steal back "
          "(A=%#x, B=%#x)" % (f_a, f_b))


def scenario_e():
    """送り先の延長と別 Viewer の発見の問いかけが入り乱れても、ANNOUNCE の
    「あなた宛」はその ANNOUNCE の宛先について正しい。

    ★**以前は宛先を送り始めに、フラグを先頭ワードを出す瞬間に決めていた。** その
    間に問いかけが返し先を書き換えると、送り先の Viewer に「あなた宛でない」が
    届き、使用中の Viewer が「他の Viewer が接続しました」で止まった(実機で一度)。
    """
    fps, mtu, n_cycles = 300.0, 60, 12_000
    rnd = random.Random(7)

    def drv(dut):
        yield from _send_datagram(
            dut.port.source, proto.pack_subscribe(0, mac=BOARD_MAC), *VIEWER_A)
        seq, t = 1, 0
        while t < n_cycles - 300:
            # 問いかけと延長を細かくずらして撃ち、送出中に挟まる回を作る
            gap = rnd.randrange(3, 40)
            for _ in range(gap):
                yield
            t += gap + 6
            if rnd.random() < 0.5:
                pkt = proto.pack_subscribe(seq, announce_only=True)
                who = VIEWER_B
            else:
                pkt = proto.pack_subscribe(seq, mac=BOARD_MAC, renew=True)
                who = VIEWER_A
            yield from _send_datagram(dut.port.source, pkt, *who)
            seq += 1

    datagrams = run_dut(fps, mtu, False, n_cycles, drv=drv, stall=60)
    anns = [(s, (ip, port), proto.parse(p)[1].flags) for s, ip, port, p in datagrams
            if proto.parse(p)[0] == proto.TYPE_INFO]
    to_a = [f for _, who, f in anns if who == VIEWER_A]
    to_b = [f for _, who, f in anns if who == VIEWER_B]
    assert len(to_a) > 20 and len(to_b) > 20, (len(to_a), len(to_b))
    bad_a = [hex(f) for f in to_a if not f & proto.ANN_FLAG_YOURS]
    bad_b = [hex(f) for f in to_b if f & proto.ANN_FLAG_YOURS]
    assert not bad_a, "owner got NOT-yours ANNOUNCE %d/%d" % (len(bad_a), len(to_a))
    assert not bad_b, "prober got YOURS ANNOUNCE %d/%d" % (len(bad_b), len(to_b))
    # ★**送り先に届く seq は飛ばない。** 別の Viewer への ANNOUNCE が挟まっても
    #   seq を消費しないこと(以前は消費していて、送り先には「落とした」に見えた)
    seqs = [proto.parse(p)[1].seq for _, ip, port, p in datagrams
            if (ip, port) == VIEWER_A]
    gaps = sum(((b - a) & 0xFFFF) - 1 for a, b in zip(seqs, seqs[1:]))
    assert len(seqs) > 100 and gaps == 0, \
        "seq gaps seen by the owner: %d in %d pkts" % (gaps, len(seqs))
    print("E(announce flags): OK — YOURS matches the destination "
          "(%d to owner, %d to prober), owner's seq has no gaps" % (len(to_a), len(to_b)))


def main():
    scenario_a()
    scenario_b()
    scenario_c()
    scenario_d()
    scenario_e()
    print("all scenarios passed")


if __name__ == "__main__":
    main()

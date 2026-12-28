#!/usr/bin/env python3
"""複数の LINE パケットを1つの UDP データグラムにまとめる(CAP_BUNDLE)。

Windows の NIC はバイト数ではなく**毎秒のパケット数**(5〜6万前後)で落とし始める。
ジャンボフレームで1ライン1パケットにしても1ラインは 1〜2KB しか無いので、
8972 バイトまで続けて詰めてパケット数をさらに減らす。

- 詰めるのは購読者宛の LINE だけ。**LINE パケットをそのまま連結する**(まとめ用の
  ヘッダは無い)。seq も1ラインに1つのままなので、受信側の lost の数え方は変わらない
- LINE 以外(AUDIO / MODE / INFO / CONFIG)は単独で送る。届いた順は入れ替えない
  (seq の順が崩れると受信側が欠落と数える)
- 閉じる条件: 次が入らない / LINE 以外が来た / 最後の LINE から約 91us 何も来ない
  (垂直帰線の手前の行を次のフレームまで持ち越さない)
- 購読者が替わった瞬間だけは、新しい宛先の LINE が前の宛先のデータグラムに続けて
  入ることがある(1データグラムだけ)。宛先の 48bit 比較を省くため

UDP の length は先頭ワードと一緒に出すので、1データグラムぶん溜めてから送る。
"""
from migen import *

from litex.gen import LiteXModule
from litex.soc.interconnect import stream


class LineBundler(LiteXModule):
    """sink の ip_address / dst_port / length は、先頭ワードが valid の間(受け取るまで)
    変わらないこと。長さは4の倍数。

    ★**小さく作る。** FPGA は LUT の9割を使っていて、少し足すだけで配線の収束が
      悪くなる(2026-12-28)。長さはワード単位、時間切れと満杯は比較器を使わない形
    """
    def __init__(self, description, src_port, max_payload, depth=4096, timeout_bits=12):
        self.sink = sink = stream.Endpoint(description)
        self.source = source = stream.Endpoint(description)
        self.enable = Signal()            # いまの購読者がまとめて受けられる
        self.limit = Signal(16)           # 1データグラムの上限 [バイト]

        assert depth == 2 ** log2_int(depth)
        ab = log2_int(depth)
        grain = ab - 5                    # 満杯の判定の刻み(深さの 1/32)
        # 上限いっぱいの1つが必ず収まること(収まらないと閉じられずに止まる)
        assert (depth - 2 ** grain) * 4 > max_payload

        # # #

        self.specials.mem = mem = Memory(32, depth)
        wp = mem.get_port(write_capable=True)
        rp = mem.get_port()
        self.specials += wp, rp
        wr = Signal(ab + 1)
        rd = Signal(ab + 1)
        # 書き込み先の区画に、1周前の読み残しがあるあいだ待つ
        full = Signal()
        self.comb += full.eq((wr[grain:ab] == rd[grain:ab]) & (wr[ab] != rd[ab]))

        lb = bits_for(max_payload // 4)   # 長さ [ワード] の幅
        # 閉じたデータグラムの札
        self.desc = desc = stream.SyncFIFO(
            [("ip", 32), ("port", 16), ("words", lb)], 4)

        # --- 書き込み側 ---
        open_ = Signal()                  # 溜めている途中のデータグラムがある
        open_line = Signal()              # その中身が LINE
        acc = Signal(lb)                  # 溜めたワード数
        ip = Signal(32)
        port = Signal(16)
        # 2^timeout_bits サイクル(45MHz で 91us)。15kHz の1ライン(64us)より長く、
        # 垂直帰線(1ms 前後)より短い
        timer = Signal(timeout_bits + 1)
        # 判定は1段レジスタに落とす(IDLE で取り、JUDGE で使う)。JUDGE の間は
        # sink を進めないので値は変わらない
        is_line = Signal()
        fits = Signal()
        total = Signal(lb + 1)
        self.comb += total.eq(acc + sink.length[2:2 + lb])
        self.sync += [
            is_line.eq(sink.data[16:24] == 0),
            fits.eq(total <= self.limit[2:]),
        ]
        self.comb += [
            desc.sink.ip.eq(ip),
            desc.sink.port.eq(port),
            desc.sink.words.eq(acc),
            wp.adr.eq(wr[:ab]),
            wp.dat_w.eq(sink.data),
        ]
        close = [
            desc.sink.valid.eq(1),
            If(desc.sink.ready, NextValue(open_, 0), NextValue(acc, 0)),
        ]
        self.wfsm = wfsm = FSM(reset_state="IDLE")
        wfsm.act("IDLE",
            NextValue(timer, timer + 1),
            If(sink.valid,
                NextState("JUDGE"),
            ).Elif(open_ & (~open_line | ~self.enable | timer[timeout_bits]),
                *close,
            ),
        )
        wfsm.act("JUDGE",
            If(open_ & ~(open_line & is_line & fits & self.enable),
                *close,
            ).Else(
                NextValue(open_line, is_line),
                NextValue(acc, total),
                # ★**宛先はここで取る。** COPY で待たされて最後のワードが残っている間に、
                #   送り元はもう次のパケットの宛先へ進んでいることがある
                NextValue(ip, sink.ip_address),
                NextValue(port, sink.dst_port),
                NextState("COPY"),
            ),
        )
        wfsm.act("COPY",
            sink.ready.eq(~full),
            NextValue(timer, 0),
            NextValue(open_, 1),
            If(sink.valid & sink.ready,
                wp.we.eq(1),
                NextValue(wr, wr + 1),
                If(sink.last, NextState("IDLE")),
            ),
        )

        # --- 読み出し側 ---
        # ★**UDP の ready を BRAM の番地まで組合せで繋がない。** 出口の1段
        #   (pipe_ready)で切る。繋ぐと sys のクリティカルパスになる
        self.out = out = stream.Buffer([("data", 32)], pipe_valid=True, pipe_ready=True)
        left = Signal(lb)                 # 残りワード数
        last = Signal()                   # left == 1
        rd_next = Signal(ab + 1)
        step = Signal()
        self.comb += [
            last.eq(left == 1),
            rd_next.eq(rd + step),
            rp.adr.eq(rd_next[:ab]),
            out.sink.data.eq(rp.dat_r),
            out.source.connect(source, keep={"valid", "ready", "last", "data"}),
            source.ip_address.eq(desc.source.ip),
            source.dst_port.eq(desc.source.port),
            source.src_port.eq(src_port),
            source.length.eq(Cat(C(0, 2), desc.source.words)),
            source.last_be.eq(0b1000),
        ]
        self.sync += rd.eq(rd_next)
        self.rfsm = rfsm = FSM(reset_state="IDLE")
        rfsm.act("IDLE",
            NextValue(left, desc.source.words),
            If(desc.source.valid, NextState("SEND")),
        )
        rfsm.act("SEND",
            out.sink.valid.eq(1),
            out.sink.last.eq(last),
            If(out.sink.ready,
                step.eq(1),
                NextValue(left, left - 1),
                If(last, NextState("DRAIN")),
            ),
        )
        # 札(宛先と長さ)は最後のワードが出るまで動かさない
        rfsm.act("DRAIN",
            If(source.valid & source.ready & source.last,
                desc.source.ready.eq(1),
                NextState("IDLE"),
            ),
        )

"""RetroCastX 音声キャプチャ: I2S(PCM1808×3) + S/PDIF(TOSLINK)。

基板仕様(hardware/adc-frontend):
- 12.288MHz XO(=256fs@48kHz)はFPGA(F1)へ入り、FPGAが出し直したMCLKが各ADCのSCKIへ → "aud"クロックドメイン
- FPGAはMCLKを分周して BCK(64fs)/LRCK(fs) を全ADCへ共通供給、DOUTのみ個別
- S/PDIFはTOSLINK受信モジュールのビットストリームがE4に直結 → 高速ドメイン
  ("spdif" = 3×sys = 135MHz)でオーバーサンプリングしてBMC(バイフェーズマーク)
  復号。32k〜192kHz

出力はいずれも sysドメインの stream.Endpoint(data[15:0]=L, [31:16]=R, s16)。
"""
from migen import *
from migen.genlib.cdc import MultiReg

from litex.gen import LiteXModule
from litex.soc.interconnect import stream


AUDIO_LAYOUT = [("data", 32)]  # L(s16le) | R(s16le)<<16


class I2sCapture(LiteXModule):
    """I2Sマスタークロック生成 + スレーブADC(PCM1808)のキャプチャ(複数DOUT共用)。

    audドメイン(=MCLK 256fs)で動作:
    - bck = MCLK/4 (64fs) 、lrck = MCLK/256 (fs, low=左ch)
    - I2S: LRCKエッジの1BCK後がMSB。BCK立ち上がりでDOUTをサンプル
    - 24bit中の上位16bit(スロット1..16)を取得
    """
    def __init__(self, bck_pad, lrck_pad, dout_pads):
        self.sources = []          # sysドメイン側 (dout_padsと同順)

        # # #

        cnt = Signal(8)            # 1サンプルフレーム = 256 MCLKサイクル
        self.cnt = cnt             # (シミュレーションのADCモデル用に公開)
        self.sync.aud += cnt.eq(cnt + 1)
        self.comb += [
            bck_pad.eq(cnt[1]),
            lrck_pad.eq(cnt[7]),
        ]

        for dout in dout_pads:
            shreg = Signal(16)
            left = Signal(16)
            pulse = stream.Endpoint(AUDIO_LAYOUT)
            slot = cnt[2:7]        # 半フレーム内のBCKスロット 0..31
            self.sync.aud += [
                pulse.valid.eq(0),
                # BCK立ち上がり近傍(スロット中央)でサンプル。MSB=スロット1
                If((cnt[0:2] == 3) & (slot >= 1) & (slot <= 16),
                    shreg.eq(Cat(dout, shreg[:15])),   # MSBファーストで左シフト
                ),
                If(cnt == 255,     # 右chスロット16取得後、フレーム確定
                    left.eq(left), # (leftはcnt==127時点で確定済み)
                    pulse.data.eq(Cat(left, shreg)),
                    pulse.valid.eq(1),
                ),
                If(cnt == 127,     # 左ch確定
                    left.eq(shreg),
                ),
            ]
            # aud → sys のCDC(数サンプル分のバッファで十分)
            cdc = stream.ClockDomainCrossing(AUDIO_LAYOUT, cd_from="aud",
                                             cd_to="sys", depth=8)
            self.submodules += cdc
            self.comb += pulse.connect(cdc.sink, omit={"ready"})
            self.sources.append(cdc.source)


class _SpdifCore(LiteXModule):
    """S/PDIF(BMC)復号の本体。"sys" ドメインで書き、SpdifDecoder が高速ドメインへ
    付け替える。clk_freq はそのドメインの周波数(ウォッチドッグの1秒に使う)。

    - パルス幅を 1UI/2UI/3UI に分類する。物差しは**直近256エッジで最も長かった
      パルス(=3UI)**で、High と Low で別々に持つ(下記)
    - 3UIパルス=プリアンブル開始。続く3パルスで左右を判別
    - 以降28セルをBMC復号(2UI=0, 1UI+1UI=1)。スロット12..27(16bit音声、
      LSBファースト)を取得。V/U/C/Pは無視
    - source はパルス(valid のみ。ready は見ない)。sys への受け渡しは
      SpdifDecoder がトグルで行う
    """
    def __init__(self, pad, clk_freq, watchdog_cycles=None):
        self.source = stream.Endpoint(AUDIO_LAYOUT)
        self.t2 = Signal(9, reset=0x1FF)         # 3UI(High) + 3UI(Low)。診断用
        self.resync = Signal()                   # ウォッチドッグ発火(1サイクル)
        self.locked = Signal()

        # # #

        # 入力同期化 + エッジ検出。lvl は「いま終わったパルス」のレベル
        sig = Signal(3)
        self.sync += sig.eq(Cat(pad, sig[0:2]))
        edge = Signal()
        lvl = Signal()
        self.comb += [edge.eq(sig[1] ^ sig[2]), lvl.eq(sig[2])]

        # パルス幅(前のエッジからのサイクル数。255で飽和)
        # w6 = 6×width。★**掛け算(加算器)を比較の前に置かない。** 135MHz では
        #   width → (4w+2w) → 比較 → is_d が 141MHz しか出ず、余裕が 4% だった。
        #   6 ずつ数えるカウンタを並べて持てば比較だけになる
        width = Signal(8)
        w6 = Signal(11)
        self.sync += If(edge,
            width.eq(1),
            w6.eq(6),
        ).Elif(width != 0xFF,
            width.eq(width + 1),
            w6.eq(w6 + 6),
        )

        # ★**物差しは「最長パルス = 3UI」から取る。**
        #   以前は 1UI パルスの EWMA で UI を追っていたが、更新条件 (幅 < 1.5UI)
        #   が UI 自身に依存するので、グリッチで UI が縮むと二度と戻れない罠が
        #   あった(2026-09-06 実機)。初期値も 32〜48kHz を前提にしていて、
        #   88.2k〜192k には届かない(初期値の 1.5UI が 192k の 3UI より長い)。
        #
        #   S/PDIF で一番長いパルスは 3UI で、左chのプリアンブル(B/M)には High と
        #   Low の 3UI が1本ずつ必ず入る。256エッジ(4サブフレーム分以上)の窓で
        #   それぞれの最大を取れば、レートが何であっても次の窓で 3UI に合う。
        #   グリッチ(短いパルス)では最大は動かないので罠も無い。
        #
        #   **High と Low で物差しを分ける**のは、受信モジュールのパルス幅の歪み
        #   (High が d 伸びて Low が d 縮む)を打ち消すため。各パルスを同じ極性の
        #   3UI と比べれば、d は物差しの側にも同じだけ乗る。シミュレーション
        #   (sim_audio.py)で 192kHz に入れられた歪みは
        #       High と Low の最大の平均を物差しにする  ±10ns(±12ns で落ちる)
        #       極性ごとに物差しを持つ(これ)          ±22ns(±26ns で落ちる)
        #   で(1UI は 40.7ns)、PLR135 のような 16Mbps 品を仕様外の 192kHz で
        #   使うときに効く。
        t_h = Signal(8, reset=0xFF)
        t_l = Signal(8, reset=0xFF)
        max_h = Signal(8)
        max_l = Signal(8)
        win = Signal(8)
        w_h = Signal(8)
        w_l = Signal(8)
        self.comb += [
            w_h.eq(Mux(lvl & (width > max_h), width, max_h)),
            w_l.eq(Mux(~lvl & (width > max_l), width, max_l)),
        ]
        self.sync += If(edge,
            win.eq(win + 1),
            If(win == 0xFF,
                t_h.eq(w_h),
                t_l.eq(w_l),
                max_h.eq(0),
                max_l.eq(0),
            ).Else(
                max_h.eq(w_h),
                max_l.eq(w_l),
            ),
        )

        # 分類(1段レジスタに置く。高速ドメインで比較器を FSM の前に直列にしない)
        #   t = いま終わったパルスと同じ極性の 3UI
        #   1UI: w < 1.5UI ⇔ 2w < t
        #   2UI: w < 2.5UI ⇔ 6w < 5t
        #   t と 5t はパルスの途中で(lvl が決まった時点で)選んでレジスタに置く
        t_sel = Signal(8)
        t5_sel = Signal(11)
        self.sync += [
            self.t2.eq(t_h + t_l),
            t_sel.eq(Mux(sig[1], t_h, t_l)),
            t5_sel.eq(Mux(sig[1], (t_h << 2) + t_h, (t_l << 2) + t_l)),
        ]
        ev = Signal()
        is_s = Signal()
        is_d = Signal()
        is_t = Signal()
        lt_s = Signal()
        lt_d = Signal()
        # ★**シフトは幅を広げた Signal に受けてから比べる。** migen が出す Verilog は
        #   `(width <<< 1) < t_sel` を両辺の広い方(8bit)で計算するので、128 以上の
        #   幅が切り詰められる(migen のシミュレーションは Python の整数で計算する
        #   ので気付けない)
        w2 = Signal(9)
        self.comb += [
            w2.eq(width << 1),
            lt_s.eq(w2 < t_sel),
            lt_d.eq(w6 < t5_sel),
        ]
        self.sync += [
            ev.eq(edge),
            is_s.eq(lt_s),
            is_d.eq(~lt_s & lt_d),
            is_t.eq(~lt_d),
        ]

        # プリアンブル判別: 3UI の後の1本目が W(右)だけ 2UI
        pre_idx = Signal(2)
        pre_ch_right = Signal()                  # 判別結果: 1=右ch(W)
        slot = Signal(6)                         # 4..31
        cell_open = Signal()                     # 1UI消費済み(bit=1の前半)
        audio = Signal(16)
        left = Signal(16)
        have_left = Signal()
        resync = self.resync

        self.fsm = fsm = FSM(reset_state="HUNT")
        fsm.act("HUNT",
            If(resync, NextState("HUNT")).Elif(ev & is_t,
                NextValue(pre_idx, 0),
                NextState("PREAMBLE"),
            ),
        )
        fsm.act("PREAMBLE",
            If(resync, NextState("HUNT")).Elif(ev,
                NextValue(pre_idx, pre_idx + 1),
                If(pre_idx == 0,
                    NextValue(pre_ch_right, is_d),           # W(右)のみ2UI
                ),
                If(pre_idx == 2,                             # 3パルス消費完了
                    NextValue(slot, 4),
                    NextValue(cell_open, 0),
                    NextState("DATA"),
                ),
                If(is_t & (pre_idx != 2) & (pre_idx != 0),
                    NextState("HUNT"),                       # 想定外の3UI
                ),
            ),
        )
        self.comb += self.source.data.eq(Cat(left, audio))
        fsm.act("DATA",
            If(resync, NextState("HUNT")).Elif(ev,
                If(is_t,
                    NextValue(pre_idx, 0),
                    NextState("PREAMBLE"),
                ).Elif(cell_open,
                    # 1UIパルスの後半 → bit=1(2UI幅ならビット境界ずれ: 再同期)
                    If(is_s,
                        NextValue(cell_open, 0),
                    ).Else(
                        NextState("HUNT"),
                    ),
                ).Elif(is_s,
                    NextValue(cell_open, 1),
                ),
            ),
        )
        # ★**ビットの確定は1サイクル遅らせて、スロットの比較もレジスタに置く。**
        #   ev → is_d → (slot >= 12) & (slot <= 27) → 16bit シフトの許可、と組合せで
        #   つなぐと 135MHz で配置次第に落ちた(seed 7 で 127.7MHz、配線 5.9ns)。
        #   エッジは 192kHz でも 5 サイクル以上離れているので、1サイクル遅れて
        #   シフトしても次のエッジや FSM の slot=4 の設定とはぶつからない。
        bit_done = Signal()
        bit_val = Signal()
        in_audio = Signal()                      # slot が 12..27
        at_end = Signal()                        # slot が 31
        self.sync += [
            bit_done.eq(ev & fsm.ongoing("DATA") &
                        ((cell_open & is_s) | (~cell_open & is_d))),
            bit_val.eq(cell_open & is_s),
            in_audio.eq((slot >= 12) & (slot <= 27)),
            at_end.eq(slot == 31),
        ]
        self.sync += [
            self.source.valid.eq(0),
            If(bit_done,
                If(in_audio,
                    audio.eq(Cat(audio[1:], bit_val)),             # LSBファースト
                ),
                If(at_end,
                    If(~pre_ch_right,
                        left.eq(audio),
                        have_left.eq(1),
                    ).Elif(have_left,
                        self.source.valid.eq(1),                   # L/Rペア確定
                        have_left.eq(0),
                    ),
                ).Else(
                    slot.eq(slot + 1),
                ),
            ),
        ]

        # ウォッチドッグ: 約1秒フレームが出なければ HUNT から立て直す。
        #   物差しの罠は無くなったが、FSM や have_left が中途半端な状態で信号が
        #   途切れたときの後始末として残す(信号が無いあいだは1秒ごとに数える)。
        if watchdog_cycles is None:
            watchdog_cycles = int(clk_freq)
        wd = Signal(max=watchdog_cycles)
        self.sync += [
            resync.eq(0),
            If(self.source.valid,
                wd.eq(0),
            ).Elif(wd == watchdog_cycles - 1,
                wd.eq(0),
                resync.eq(1),
            ).Else(
                wd.eq(wd + 1),
            ),
            If(resync,
                cell_open.eq(0),
                have_left.eq(0),
            ),
            self.locked.eq(fsm.ongoing("DATA") | fsm.ongoing("PREAMBLE")),
        ]


class SpdifDecoder(LiteXModule):
    """S/PDIF(BMC)デコーダ。高速ドメインでオーバーサンプリングし、sys へ渡す。

    ★**sys(45MHz)では 96kHz 以上を測れない。** 1UI は 1/(128·fs) で、45MHz だと
      48kHz で 7.3、96kHz で 3.7、192kHz で 1.8 サイクルしかない。復号の本体
      (_SpdifCore)だけを fast_cd(既定 "spdif" = 135MHz)で動かす。135MHz なら
      192kHz でも 1UI ≒ 5.5 サイクルあり、今まで 45MHz で 48kHz を受けていた
      ときと同じくらいの余裕になる。32kHz の 3UI(≒99 サイクル)も 8bit に収まる。

    出力(いずれも sys ドメイン):
    - source: L/R ペア(AUDIO_LAYOUT)。1サイクルのパルスで、ready は見ない
      (受け側の FIFO は常に受ける)
    - rate_hz: 1秒間(sys で数える)に出たフレーム数 = 実サンプルレート
    - ui_now: UI 長 ×16(fast_cd のサイクル数。診断用)
    - resyncs: ウォッチドッグで立て直した回数(診断用)
    """
    def __init__(self, pad, sys_clk_freq, fast_clk_freq, fast_cd="spdif",
                 watchdog_cycles=None):
        self.source = stream.Endpoint(AUDIO_LAYOUT)
        self.rate_hz = Signal(32)
        self.ui_now = Signal(12)
        self.resyncs = Signal(16)

        # # #

        self.core = core = ClockDomainsRenamer(fast_cd)(
            _SpdifCore(pad, fast_clk_freq, watchdog_cycles))

        # ★**sys への受け渡しはトグルで行う(非同期FIFOを置かない)。**
        #   最初は stream.ClockDomainCrossing と BusSynchronizer で渡していたが、
        #   135MHz 側のクリティカルパスが非同期FIFOのグレイカウンタになり
        #   (配線 5.8ns / 論理 1.7ns の配置運)、通ったり落ちたりした。
        #   フレームは 192kHz でも 5.2µs(sys 234 サイクル)おきにしか来ないので、
        #   高速側は「データを保持してトグルを反転する」だけにし、sys 側が
        #   2段で同期したトグルの変化を見て、そのとき止まっている保持値を読む。
        #   保持値はトグルと同時に書かれ、次のフレームまで 5µs 以上動かない。
        hold = Signal(32)
        hold_t2 = Signal(9, reset=0x1FF)
        tog = Signal()
        tog_rs = Signal()
        fast = getattr(self.sync, fast_cd)
        fast += [
            If(core.source.valid,
                hold.eq(core.source.data),
                hold_t2.eq(core.t2),
                tog.eq(~tog),
            ),
            If(core.resync, tog_rs.eq(~tog_rs)),
        ]
        tog_s = Signal()
        tog_rs_s = Signal()
        self.specials += [
            MultiReg(tog, tog_s, "sys"),
            MultiReg(tog_rs, tog_rs_s, "sys"),
        ]
        tog_d = Signal()
        tog_rs_d = Signal()
        t2_sys = Signal(9, reset=0x1FF)
        self.sync += [
            tog_d.eq(tog_s),
            tog_rs_d.eq(tog_rs_s),
            self.source.valid.eq(tog_s ^ tog_d),
            If(tog_s ^ tog_d,
                self.source.data.eq(hold),
                t2_sys.eq(hold_t2),
            ),
            If(tog_rs_s ^ tog_rs_d, self.resyncs.eq(self.resyncs + 1)),
        ]
        # UI×16 = t2×16/6 = t2×8/3。/3 は ×21846>>16(x < 32768 で切り捨てと一致)
        # ★**積は幅を広げた Signal に受ける。** 式のまま `(t2 <<< 3) * 15'd21846 >>> 16`
        #   と書くと、Verilog は式全体を一番広い被演算子(15bit)で計算するので上位が
        #   切れて常に 0 になる。シミュレーションでは 1362 と出て、実機は 0 だった
        prod = Signal(28)
        self.comb += prod.eq(t2_sys * (8 * 21846))
        self.sync += self.ui_now.eq(prod[16:])

        # サンプルレート実測(sys の1秒窓で、sys へ渡ったフレームを数える)
        frames = Signal(32)
        sec = Signal(max=int(sys_clk_freq))
        self.sync += [
            If(self.source.valid & self.source.ready, frames.eq(frames + 1)),
            If(sec == int(sys_clk_freq) - 1,
                sec.eq(0),
                self.rate_hz.eq(frames),
                frames.eq(0),
            ).Else(sec.eq(sec + 1)),
        ]

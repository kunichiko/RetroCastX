"""RetroCastX 音声キャプチャ: I2S(PCM1808×3) + S/PDIF(TOSLINK)。

基板仕様(hardware/adc-frontend):
- 12.288MHz XO(=256fs@48kHz)はFPGA(F1)へ入り、FPGAが出し直したMCLKが各ADCのSCKIへ → "aud"クロックドメイン
- FPGAはMCLKを分周して BCK(64fs)/LRCK(fs) を全ADCへ共通供給、DOUTのみ個別
- S/PDIFはTOSLINK受信モジュールのビットストリームがE4に直結 → 高速ドメイン
  ("spdif" = 3×sys = 135MHz)でオーバーサンプリングしてBMC(バイフェーズマーク)
  復号。32k〜176.4kHz(192kHz も復号はできるが、光部品が 16Mbps 品なので非対応)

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
        # パルス幅の分布(_SpdifHist)に渡す口。使わなければ合成で消える
        self.tap_edge = Signal()                 # エッジ(width/lvl が確定)
        self.tap_lvl = Signal()                  # いま終わったパルスのレベル
        self.tap_width = Signal(8)               # いま終わったパルスの幅
        self.tap_pre = Signal()                  # 3UI を見てプリアンブルへ入った
        self.tap_sub = Signal()                  # サブフレームを最後まで復号した
        self.tap_e_cell = Signal()               # 1UI の後半が 1UI でなかった
        self.tap_e_pre = Signal()                # プリアンブル2本目が 3UI だった
        self.tap_t_h = Signal(8)
        self.tap_t_l = Signal(8)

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
        fsm_data = fsm.ongoing("DATA")
        fsm_pre = fsm.ongoing("PREAMBLE")
        fsm_hunt = fsm.ongoing("HUNT")
        self.comb += [
            self.tap_edge.eq(edge),
            self.tap_lvl.eq(lvl),
            self.tap_width.eq(width),
            self.tap_pre.eq(ev & is_t & (fsm_hunt | fsm_data) & ~resync),
            self.tap_sub.eq(bit_done & at_end),
            self.tap_e_cell.eq(ev & fsm_data & ~is_t & cell_open & ~is_s &
                               ~resync),
            self.tap_e_pre.eq(ev & fsm_pre & is_t & (pre_idx == 1) & ~resync),
            self.tap_t_h.eq(t_h),
            self.tap_t_l.eq(t_l),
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


class _SpdifHist(LiteXModule):
    """パルス幅の分布(診断用)。"sys" ドメインで書き、高速ドメインへ付け替える。

    192kHz で取りこぼすとき、原因が受信モジュールの歪み(1UI と 2UI の山が
    判定の境目を越えて重なる)なのか、デコーダ(山は離れているのに落とす)なのかを
    分けるために、**レベル別・幅別のパルス数**を数える。

    - arm のトグルが変わるたびに、表を0にして N_EDGES 本のエッジを数え、止まる
    - 表は 128 語: 番地 = {lvl, min(幅, 63)}。幅は高速ドメインのサイクル数
    - 同じ窓で、プリアンブルに入った回数 / 復号し切ったサブフレーム数 /
      エラーで HUNT に戻った回数(2種)も数える
    - 止まっている間は idx 番地を読み出せる(値は動かないので sys で読んでよい)
    """
    N_EDGES = (1 << 18) - 1                 # 192kHz で約20ms

    def __init__(self, core, n_edges=None):
        if n_edges is not None:
            self.N_EDGES = n_edges
        self.arm = Signal()                      # トグル(MultiReg 済みで渡す)
        self.idx = Signal(7)
        self.count = Signal(18)
        self.done = Signal()
        self.n_pre = Signal(18)
        self.n_sub = Signal(18)
        self.e_cell = Signal(18)
        self.e_pre = Signal(18)
        self.t_h = Signal(8)
        self.t_l = Signal(8)

        # # #

        mem = Memory(18, 128)
        # ★**BRAM に置かない(非同期読み出しにして LUT RAM に置く)。** BRAM は
        #   clk-to-q が 5.8ns あり、そこから加算につなぐと 135MHz で 90MHz しか
        #   出なかった。出力をレジスタに受けても、別ポート同士の同時読み書きの
        #   結果を決めるために yosys が BRAM の後ろに LUT を足し、122MHz止まり
        #   だった。128語×18bit なら LUT RAM で足りる
        rd = mem.get_port(async_read=True)
        wr = mem.get_port(write_capable=True)
        self.specials += mem, rd, wr

        arm_d = Signal()
        state = Signal(2)                        # 0=止まっている 1=消去 2=計数
        clr = Signal(7)
        n = Signal(18)
        self.sync += arm_d.eq(self.arm)

        # 読み-足し-書き(3段)。c0 でエッジの番地をレジスタに受け、c1 でその番地を
        #   読んでレジスタに受け、c2 で +1 して書く。c1 の読みには c0 の終わりまでの
        #   書き込みが入っているが、c1 の終わりの書き込み(直前のエッジ)はまだ
        #   入っていない。同じ番地ならそちらを使う
        # ★**番地の比較は c1 で済ませてレジスタ(hit)に置く。** c2 で比較 → 選択 →
        #   18bit 加算とつなぐと、LUT 91% の混んだ配置で 94MHz しか出なかった
        addr = Signal(7)
        self.comb += addr.eq(Cat(Mux(core.tap_width > 63, 63, core.tap_width[:6]),
                                 core.tap_lvl))
        v1 = Signal()
        a1 = Signal(7)
        v2 = Signal()
        a2 = Signal(7)
        d2 = Signal(18)
        hit = Signal()
        fa_d = Signal(18)
        new = Signal(18)
        counting = Signal()
        self.comb += [
            counting.eq(state == 2),
            rd.adr.eq(Mux(counting, a1, self.idx)),
            new.eq(Mux(hit, fa_d, d2) + 1),
            If(state == 1,
                wr.adr.eq(clr),
                wr.dat_w.eq(0),
                wr.we.eq(1),
            ).Else(
                wr.adr.eq(a2),
                wr.dat_w.eq(new),
                wr.we.eq(v2),
            ),
            self.count.eq(rd.dat_r),
            self.done.eq(state == 0),
        ]
        self.sync += [
            v1.eq(counting & core.tap_edge & (n != self.N_EDGES)),
            a1.eq(addr),
            v2.eq(v1),
            a2.eq(a1),
            d2.eq(rd.dat_r),
            hit.eq(v2 & (state != 1) & (a2 == a1)),     # c2 の書き込みが同じ番地
            fa_d.eq(new),
            If(self.arm != arm_d,
                state.eq(1),
                clr.eq(0),
            ).Elif(state == 1,
                clr.eq(clr + 1),
                If(clr == 127,
                    state.eq(2),
                    n.eq(0),
                    self.n_pre.eq(0),
                    self.n_sub.eq(0),
                    self.e_cell.eq(0),
                    self.e_pre.eq(0),
                ),
            ).Elif(state == 2,
                If(core.tap_edge, n.eq(n + 1)),
                If(core.tap_pre, self.n_pre.eq(self.n_pre + 1)),
                If(core.tap_sub, self.n_sub.eq(self.n_sub + 1)),
                If(core.tap_e_cell, self.e_cell.eq(self.e_cell + 1)),
                If(core.tap_e_pre, self.e_pre.eq(self.e_pre + 1)),
                If(n == self.N_EDGES,
                    state.eq(0),
                    self.t_h.eq(core.tap_t_h),
                    self.t_l.eq(core.tap_t_l),
                ),
            ),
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
                 watchdog_cycles=None, hist=False, hist_edges=None):
        self.source = stream.Endpoint(AUDIO_LAYOUT)
        self.rate_hz = Signal(32)
        self.ui_now = Signal(12)
        self.resyncs = Signal(16)

        # # #

        self.core = core = ClockDomainsRenamer(fast_cd)(
            _SpdifCore(pad, fast_clk_freq, watchdog_cycles))
        if hist:
            self._add_hist(core, fast_cd, hist_edges)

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

    def _add_hist(self, core, fast_cd, n_edges):
        """パルス幅の分布(_SpdifHist)を付ける。いずれも sys ドメイン:
        - hist_arm(入力): 1サイクルのパルスで数え直す
        - hist_idx(入力): 読む番地 {lvl, 幅}
        - hist_count / hist_stat / hist_n_pre / hist_n_sub / hist_e_cell /
          hist_e_pre(出力)。hist_stat = done | t_h<<8 | t_l<<16
        止まっている間しか値は意味を持たない(done を見てから読む)。
        """
        self.hist_arm = Signal()
        self.hist_idx = Signal(7)
        self.hist_count = Signal(18)
        self.hist_stat = Signal(32)
        self.hist_n_pre = Signal(18)
        self.hist_n_sub = Signal(18)
        self.hist_e_cell = Signal(18)
        self.hist_e_pre = Signal(18)
        self.hist = h = ClockDomainsRenamer(fast_cd)(_SpdifHist(core, n_edges))
        arm_tog = Signal()
        self.sync += If(self.hist_arm, arm_tog.eq(~arm_tog))
        done = Signal()
        self.specials += [
            MultiReg(arm_tog, h.arm, fast_cd),
            MultiReg(self.hist_idx, h.idx, fast_cd),
            MultiReg(h.done, done, "sys"),
            MultiReg(h.count, self.hist_count, "sys"),
            MultiReg(h.n_pre, self.hist_n_pre, "sys"),
            MultiReg(h.n_sub, self.hist_n_sub, "sys"),
            MultiReg(h.e_cell, self.hist_e_cell, "sys"),
            MultiReg(h.e_pre, self.hist_e_pre, "sys"),
        ]
        t_h = Signal(8)
        t_l = Signal(8)
        self.specials += [MultiReg(h.t_h, t_h, "sys"),
                          MultiReg(h.t_l, t_l, "sys")]
        self.comb += self.hist_stat.eq(Cat(done, C(0, 7), t_h, t_l))

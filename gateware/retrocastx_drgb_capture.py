#!/usr/bin/env python3
"""デジタルRGB(RGBI + HS/VS)を**絵として取り込む**(sys ドメイン)。

HSYNC からドットを作り直してラインバッファに書き、送出部(RetroCastXStreamer)へ
渡す。極性・fH・fV などの測定もここで行う(CONFIG 0x70〜0x75)。

★**本物の PC では未確認。** 2枚目の基板を信号源にした試験
  (`retrocastx_drgb_gen.py`、`docs/TODO.md` §0b)では映った(2026-12-17)。

## 送り方(`docs/protocol-v0.md`)

- CONFIG 0x003A `video_src` = 1 で、TvpCapture の代わりにこちらを送出部へ繋ぐ
  (`CaptureSel`)。ANNOUNCE の caps bit5(CAP_DRGB)で取り込めることを知らせる
- 1ライン = `pll_divide`(0x0012)ドット、ドット内の位置は `phase`(0x001F)
- LINE は pixfmt 6(RGBI4)。1バイトに2画素、下位ニブルが先、bit0=R 1=G 2=B 3=I。
  ライン全体を送る
- 色はボードで決めない(8色 / 16色は Viewer が機種で決める)
"""
from migen import *
from litex.soc.interconnect import stream


class DigitalRgbCapture(Module):
    """TvpCapture と**同じ sys 側の口**(line_valid / line_row / … / rd_word /
    rd_data と MODE 用の meas_*)を持つ。

    ## ドットの作り直し

    外からドットクロックは来ない。sys(45MHz)でオーバーサンプリングし、
    HS から HS までを `cfg_htotal`(= Viewer が書く pll_divide)等分する。
    除算器は置かず、分数の足し込みで数える:

        acc += htotal × 256 ;  acc >= hsum なら { acc -= hsum ; ドットを1つ拾う }

    `hsum` は**256ライン分の HS 間隔の合計**。1ラインの長さだけで割ると、
    sys の量子化(±1 サンプル = 実機で ±0.32 ドット)がライン端まで積もるので、
    平均で消す(`docs/TODO.md` §0b の「1. ライン長を256ライン平均」)。

    ドット内の拾う位置は `cfg_phase`(0〜31)。各ラインの acc の初期値を
    `hsum − hsum × (2·phase + 1) / 64` にすると、ドットの頭から
    (2·phase + 1)/64 の位置で拾う。16 でほぼ中央(既定)。

    ★**HS から数えたドット 0 がラインの先頭。** TVP の取り込み(hs_offset=0)と
      同じで、有効映像の位置は Viewer の管面(H位置)で合わせる。

    ★**ドットクロックが sys より速い機種は取れない**(htotal が1ラインの sys
      クロック数を超えると1サイクルに2ドットが要る)。45MHz に対して
      14.3MHz(3.1 サンプル/ドット)は取れる。28.6MHz 級は §0b の IDDR の案が要る。

    ## ラインバッファ

    1画素4bit、1語(32bit)に8画素(下位ニブルが先 = RGBI4 の並びそのまま)。
    送出部は語をそのまま LINE のペイロードに載せる。
    width 2048 × 4面 = 1024語 × 32bit(EBR 2個)。
    htotal が8の倍数でないときは最後の語の端数も書き、残りは黒にする(送出部は
    8の倍数へ切り上げて送る)。

    ## 行の位置

    TvpCapture と同じく**半ライン単位のスロット**で、プログレッシブなので
    偶数スロットだけを使う(行 n → スロット 2n)。VS の後の最初の HS で始まる
    ラインが行 0。★**インターレースは未対応**(フィールドを見分けていない)。

    ## 極性

    HS/VS が正極性か負極性かは機種による。決め打ちせず**測る**(パルスは1ラインの
    ごく一部なので、約20ms の窓で Low の時間が半分未満なら正極性)。
    `pol` を外から渡したときはそちらを使う(シミュレーション用)。

    ## 短いノイズ

    HS/VS は **4サンプル(89ns)続けて同じ値になったときだけ**変わったとみなす。
    色4本が一斉に切り替わるときに幅1サンプルのひげが乗り、ライン数が数えられなく
    なることがあった(2026-12-17、`docs/TODO.md` §0b)。色も同じだけ遅らせるので、
    ドットの位置は変わらない。

    ## 複合同期(HS の線に HSYNC と VSYNC が混ざって来る機種)

    VS の線が 1024 ライン動かなければ、自動で HS の線から VSYNC を取り出す。
    **アクティブが 1/4 ラインより長く続いたら VSYNC の中**、それより短いパルスが
    1つ終わったら VSYNC の外。OR 型(VSYNC の間ずっとアクティブ)でも XOR 型
    (VSYNC の間は波形が反転する)でも同じ判定で取れる。

    VSYNC の間は HS の縁が消えたり(OR)、HS の幅だけずれたり(XOR)する。そこで
    ラインの始まりは**平均のライン長から予想した位置の縁だけ**を採り、来なければ
    予想位置で1本数える(はずみ車)。これは VS が別の機種でも同じに働く。
    予想位置の縁が 32 ライン続けて来なければ予想を捨て、どの縁も採るところから
    やり直す。

    ★**VSYNC と気づくのは始まりから 1/4 ライン後。** VS が別の線で来るときと、
      行の数え始めが1ライン違うことがある(管面の V 位置で合わせる)。

    ## 診断(CONFIG 0x70〜0x75 で読む)

    stat_fh / stat_fv / stat_lines / stat_hlen / stat_level / stat_pol。
    ★以前は別の測定器(DigitalRgbProbe)が同じキーで出していたが、ループバック
      試験用の生成器と一緒に外した(2026-11-23、ロジック使用率を下げるため)。
      キーの意味は同じ。測定器の覗き窓(0x76/0x77、0x79〜0x7D)は無くなった。
    """

    def __init__(self, pads, pol=None, width=2048, height=2048, nface=4, fifo_depth=2,
                 sys_clk_freq=45e6, meas_clks=None, frame_timeout=None,
                 avg_log2=8, vs_lost_log2=10, pol_clks=None):
        # avg_log2: ライン長を平均する本数(2のべき乗の指数)。実機は 8(256本)。
        #   シミュレーションでは小さくして、平均が確定するまでの時間を縮める
        assert width % 8 == 0 and (width & (width - 1)) == 0, "width は2のべき乗"
        AVG_N = 1 << avg_log2
        assert nface >= fifo_depth + 2 and (nface & (nface - 1)) == 0
        meas_clks = int(meas_clks or sys_clk_freq)
        frame_timeout = int(frame_timeout or sys_clk_freq * 3 // 2)   # 約1.5秒
        pol_clks = int(pol_clks or sys_clk_freq // 50)               # 約20ms(1フレーム超)
        entries = width // 8
        entry_bits = log2_int(entries)
        nface_bits = log2_int(nface)
        row_bits = log2_int(height)
        self.width = width
        self.height = height

        # --- 設定(sys) ---
        self.cfg_htotal = Signal(12)          # 1ラインのドット数(pll_divide)
        self.cfg_phase = Signal(5, reset=16)  # ドット内の拾う位置(16 = 中央)

        # --- 送出部への口(TvpCapture と同じ名前と意味) ---
        self.line_valid = Signal()
        self.line_row = Signal(row_bits)
        self.line_frame = Signal(16)
        self.line_field = Signal()
        self.line_face = Signal(nface_bits)
        self.line_ts = Signal(32)
        self.line_first = Signal(entry_bits)  # RGBI4 はライン全体を送るので使わない
        self.line_last = Signal(entry_bits)
        self.line_ack = Signal()
        self.rd_face = Signal(nface_bits)
        self.rd_word = Signal(entry_bits)
        self.rd_data = Signal(64)             # 下位32bit = 8画素
        self.il_slot1 = Signal()              # インターレースは未対応(常に0)
        self.out_vactive = Signal(max=2 * height + 1)

        self.meas_dotclk = Signal(32)         # 拾ったドットの数/秒 [Hz]
        self.meas_hfreq = Signal(32)          # [Hz]
        self.meas_vfreq = Signal(32)          # [mHz](1秒窓なので 1Hz 刻み)
        self.meas_htotal = Signal(16)
        self.meas_vtotal = Signal(16)
        self.meas_vtotal_stable = Signal(16)
        self.meas_frame_clocks = Signal(32)   # 直近2フレームの sys クロック数
        self.meas_frame_lines = Signal(16)    # 同じ2フレームのライン数
        self.meas_frame_new = Signal()

        # 診断
        self.stat_hsum = Signal(24)           # 256ライン分の HS 間隔の合計(0 = 未確定)
        self.stat_drops = Signal(16)          # 送出が間に合わず捨てたライン
        self.stat_fh = self.meas_hfreq        # 0x70 [Hz]
        self.stat_fv = self.meas_vfreq        # 0x71 [mHz]
        self.stat_lines = self.meas_vtotal    # 0x72 VS 間のライン数
        self.stat_hlen = Signal(16)           # 0x73 1ラインの sys クロック数(平均)
        self.stat_level = Signal(8)           # 0x74 いまの生レベル {vs,hs,i,b,g,r}
        self.stat_pol = Signal(8)             # 0x75 bit0=HS 負 bit1=VS 負 bit2=複合同期

        # # #

        # 非同期入力なので2段で受ける
        raw = Signal(6); s1 = Signal(6); s2 = Signal(6)
        self.comb += raw.eq(Cat(pads.r, pads.g, pads.b, pads.i, pads.hs, pads.vs))
        self.sync += [s1.eq(raw), s2.eq(s1)]
        self.comb += self.stat_level.eq(s2)

        # --- 極性を測る ---
        pol_meas = Signal(2)
        if pol is None:
            pol_cnt = Signal(max=pol_clks + 1)
            hs_low = Signal(max=pol_clks + 1)
            vs_low = Signal(max=pol_clks + 1)
            self.sync += If(pol_cnt == pol_clks - 1,
                pol_cnt.eq(0),
                pol_meas.eq(Cat(hs_low < (pol_clks >> 1),
                                vs_low < (pol_clks >> 1))),
                hs_low.eq(0), vs_low.eq(0),
            ).Else(
                pol_cnt.eq(pol_cnt + 1),
                If(~s2[4], hs_low.eq(hs_low + 1)),
                If(~s2[5], vs_low.eq(vs_low + 1)),
            )
            pol = pol_meas
        # --- 短いノイズを捨てる ---
        # 4サンプル続けて同じなら採る。縁は4サイクル遅れるので色も4段遅らせる
        hist = [s2] + [Signal(6) for _ in range(4)]
        self.sync += [b.eq(a) for a, b in zip(hist, hist[1:])]
        sync_f = Signal(2)
        for k in range(2):
            same = [h[4 + k] for h in hist[:4]]
            self.sync += If(Cat(*same) == 0b1111, sync_f[k].eq(1),
                         ).Elif(Cat(*same) == 0, sync_f[k].eq(0))

        # ★**HS と色を VS より 12 サイクル(0.27us)遅らせる。** HS と VS が同時に
        #   変わる機種では、ノイズで縁が数サンプル動くだけで「VS の後の最初の HS」が
        #   次のラインになり、絵が1ライン上下に揺れる。VS を必ず先に見せて防ぐ
        late = [Cat(hist[4][0:4], sync_f[0])] + [Signal(5) for _ in range(12)]
        self.sync += [b.eq(a) for a, b in zip(late, late[1:])]

        color = Signal(4)
        hs_act = Signal(); vs_act = Signal(); vs_pin = Signal()
        vs_sep = Signal()                           # 複合同期から取り出した VSYNC
        vs_idle = Signal(vs_lost_log2 + 1, reset=1 << vs_lost_log2)
        csync = Signal()                            # VS の線が動いていない
        self.comb += [
            color.eq(late[-1][0:4]),
            hs_act.eq(late[-1][4] ^ pol[0]),
            vs_pin.eq(sync_f[1] ^ pol[1]),
            csync.eq(vs_idle[vs_lost_log2]),
            vs_act.eq(Mux(csync, vs_sep, vs_pin)),
            self.stat_pol.eq(Cat(pol, csync)),
        ]
        vs_pin_d = Signal()
        self.sync += vs_pin_d.eq(vs_pin)
        hs_d = Signal(); vs_d = Signal()
        hs_edge = Signal(); vs_edge = Signal()
        self.sync += [hs_d.eq(hs_act), vs_d.eq(vs_act)]
        self.comb += [hs_edge.eq(hs_act & ~hs_d), vs_edge.eq(vs_act & ~vs_d)]

        # --- 同期パルスの幅(Viewer のタイミングチャート。0x87 / 0x88)---
        # アクティブの間の sys クロック数を、終わったところで出す。ラインの頭
        # (ドット0)は HS のアクティブ開始なので、位置は測らなくてよい。
        # Viewer は stat_hlen(1ラインの sys クロック数)との比でドット・ラインに直す。
        # sys は余裕が小さいので、飽和の比較は付けない(VS の 24bit は 45MHz で
        # 0.37 秒、HS の 16bit は 1.4ms。どちらも1周期より十分長い)
        self.stat_hsw = Signal(16)
        self.stat_vsw = Signal(24)
        hs_run = Signal(16); vs_run = Signal(24)
        broad = Signal(16, reset=0xFFFF)  # これより長いアクティブは VSYNC(1/4 ライン)
        self.sync += [
            If(hs_act, hs_run.eq(hs_run + 1)).Else(hs_run.eq(0)),
            If(hs_d & ~hs_act,
                # VSYNC の中の長いアクティブは HS の幅ではない
                If(hs_run < broad, self.stat_hsw.eq(hs_run), vs_sep.eq(0)),
            ),
            If(hs_act & (hs_run == broad), vs_sep.eq(1)),
            If(vs_act, vs_run.eq(vs_run + 1)).Else(vs_run.eq(0)),
            If(vs_d & ~vs_act, self.stat_vsw.eq(vs_run)),
        ]

        # --- 1ラインの長さ(256ライン平均) ---
        #
        # ★**外れたラインは足さない。** VSYNC 期間に等化パルスや切り込みを持つ機種
        #   では HS 間隔が半分になる。混ぜると平均がずれて全ラインのドット位置が
        #   崩れる。平均から ±1/16 を外れたラインは捨て、255本続けて外れたら
        #   モードが変わったとみて平均を作り直す。
        hcnt = Signal(16)
        hsum = Signal(24)          # 確定した 256 ライン分の合計(0 = まだ無い)
        hsum_acc = Signal(24)
        hsum_n = Signal(8)
        hrej = Signal(8)
        href = Signal(16)
        hok = Signal()
        ref = Signal(16); prev_len = Signal(16)
        seen_hs = Signal()
        self.comb += [
            href.eq(hsum[avg_log2:]),
            # ★平均がまだ無いときは**直前のラインの長さ**と比べる。何でも足すと、
            #   複合同期の VSYNC 前後の乱れたラインが最初の平均に混ざってずれ、
            #   正しいラインの方が外れ扱いになって抜け出せなかった(シミュレーション)
            ref.eq(Mux(hsum == 0, prev_len, href)),
            hok.eq((hcnt > ref - (ref >> 4)) & (hcnt < ref + (ref >> 4))),
            self.stat_hsum.eq(hsum),
            self.stat_hlen.eq(href),
        ]
        # --- ラインの始まり(はずみ車) ---
        lo = Signal(16); hi = Signal(16)
        free = Signal(reset=1)      # 予想がまだ無い(どの縁も採る)
        real_d = Signal()           # 前のラインは本物の縁で始まった
        virt_n = Signal(5)          # 縁が来ないまま数えたライン
        start_real = Signal(); start_virt = Signal(); start = Signal()
        # ★**予想の位置がずれたまま固まらないようにする。** XOR の複合同期で VSYNC が
        #   HSYNC の少し前(インベーダーは 5%)から始まると、その縁を次のラインの
        #   始まりと取り違え、以後の本物の縁がすべて「早すぎる」扱いになった
        #   (実機で 262 → 263 ライン、2026-12-17)。**縁どうしの間隔**が1ラインちょうど
        #   なら本物とみなし、ラインを増やさずに位置だけ合わせ直す
        ecnt = Signal(16)           # 直前の縁から(ラインの数え方とは無関係)
        good = Signal(); rephase = Signal()
        self.comb += [
            good.eq(hs_edge & ~vs_sep & ~free & (ecnt >= lo) & (ecnt <= hi)),
            rephase.eq(good & (hcnt < (href >> 1))),
            start_real.eq(hs_edge & (free | (hcnt >= lo)
                                     | (good & (hcnt >= (href >> 1))))),
            start_virt.eq(~hs_edge & ~free & (hcnt == hi)),
            start.eq(start_real | start_virt),
        ]
        self.sync += [
            lo.eq(href - (href >> 6)),
            If(hs_edge, ecnt.eq(1)).Elif(ecnt != 0xFFFF, ecnt.eq(ecnt + 1)),
            hi.eq(href + (href >> 6)),
            broad.eq(Mux(hsum == 0, 0xFFFF, href >> 2)),
            If(start, real_d.eq(start_real)).Elif(rephase, real_d.eq(1)),
            If(start_real, prev_len.eq(hcnt)),
            If(start_real, virt_n.eq(0)).Elif(start_virt, virt_n.eq(virt_n + 1)),
            If((hsum == 0) | (start_virt & (virt_n == 31)),
                free.eq(1),
            ).Elif(start_real & real_d & hok,
                free.eq(0),
            ),
            # VS の線が動いているか(ライン数で数える)
            If(vs_pin & ~vs_pin_d, vs_idle.eq(0),
            ).Elif(start & ~csync, vs_idle.eq(vs_idle + 1)),
        ]
        self.sync += If(start_virt,
            hcnt.eq((href >> 6) + 1),
        ).Elif(rephase,
            hcnt.eq(1),
        ).Elif(start_real,
            hcnt.eq(1),
            seen_hs.eq(1),
            If(real_d,
                If(hok,
                    hrej.eq(0),
                    If(hsum_n == AVG_N - 1,
                        hsum.eq(hsum_acc + hcnt),
                        hsum_acc.eq(0),
                        hsum_n.eq(0),
                    ).Else(
                        hsum_acc.eq(hsum_acc + hcnt),
                        hsum_n.eq(hsum_n + 1),
                    ),
                ).Else(
                    If(hrej == 255,
                        hsum.eq(0), hsum_acc.eq(0), hsum_n.eq(0), hrej.eq(0),
                    ).Else(hrej.eq(hrej + 1)),
                ),
            ),
        ).Elif(hcnt != 0xFFFF, hcnt.eq(hcnt + 1))

        # --- ドットの位置(分数の足し込み) ---
        step = Signal(12 + avg_log2)
        phase_mul = Signal(30)
        acc0 = Signal(25)
        self.sync += [
            step.eq(Cat(C(0, avg_log2), self.cfg_htotal)),
            # hsum は256ラインに1回しか変わらないので、2段のレジスタに分けてよい
            phase_mul.eq(hsum * Cat(C(1, 1), self.cfg_phase)),   # hsum × (2p+1)
            # ★**検出の遅れを 2 サイクル分取り戻す**(+ step × 2)。
            #   HS の本当の縁は検出したサイクルより前で、acc を入れ直すのにも
            #   1サイクルかかる。補わないと拾う位置が後ろへずれ、位相16 が
            #   ドットの中央ではなく次のドットとの境目になった(シミュレーションで
            #   縞の半分が隣のドットの色になった)。1.5 サイクルでは 3.14 サンプル/
            #   ドットで正しく取れる位相が 6〜16(中央 11)と、まだ遅れていた
            acc0.eq(hsum - phase_mul[6:] + Cat(C(0, 1), step)),
        ]
        acc = Signal(25)
        dotn = Signal(13)
        dot = Signal()
        ready = Signal()
        self.comb += ready.eq((hsum != 0) & (self.cfg_htotal != 0))
        self.sync += [
            dot.eq(0),
            If(~ready,
                acc.eq(0), dotn.eq(0x1FFF),
            ).Elif(start | rephase,
                acc.eq(acc0),
                dotn.eq(0x1FFF),       # 次に拾うドットが 0
            ).Elif(acc >= hsum,
                acc.eq(acc - hsum + step),
                If(dotn != 0x1FFE, dotn.eq(dotn + 1)),
                dot.eq(1),
            ).Else(
                acc.eq(acc + step),
            ),
        ]
        # dot が立ったサイクルの dotn が拾ったドットの番号。色は判定したサイクルの
        # ものを1段遅らせて dot と同じ段に揃える
        color_d = Signal(4)
        self.sync += color_d.eq(color)

        # --- ラインバッファ ---
        mem = Memory(32, nface * entries)
        wr = mem.get_port(write_capable=True)
        rd = mem.get_port(async_read=False)
        self.specials += mem, wr, rd
        wface = Signal(nface_bits)
        pack = Signal(32)
        word = Signal(32)
        # ★**ドットごとに語を書き直す。** 8ドット揃うのを待つと、htotal が8で割り
        #   切れない機種(910)でラインの最後の端数が書かれず、前の設定で取り込んだ
        #   古い絵が送られる(2026-12-17)。語の先頭で pack を空にするので、まだ来て
        #   いないドットは黒になる
        for k in range(8):
            self.comb += word[4*k:4*k + 4].eq(
                Mux(dotn[:3] == k, color_d,
                    Mux(dotn[:3] == 0, 0, pack[4*k:4*k + 4])))
        self.sync += If(dot, pack.eq(word))
        self.comb += [
            wr.adr.eq(Cat(dotn[3:3 + entry_bits], wface)),
            wr.dat_w.eq(word),
            wr.we.eq(dot & (dotn < width)),
            rd.adr.eq(Cat(self.rd_word, self.rd_face)),
            self.rd_data.eq(Cat(rd.dat_r, C(0, 32))),
        ]

        # --- 行・フレーム・ts。ラインの始まりごとに1本を閉じる ---
        line = Signal(16)
        frame = Signal(16)
        ts_line = Signal(32)
        # ★**timestamp はドットクロックの時計で数える。** 以前は始まりごとに htotal を
        #   足すだけで、ラインの長さの揺れが消えていた(TVP の経路は DATACLK の自走
        #   カウンタを HS の縁で読む)。
        #   ★**拾ったドット(dot)を数えてはいけない。** 拾う位置はラインの始まりごとに
        #   合わせ直すので、端数のドットがラインごとに切り捨て・切り上げられ、時計と
        #   してずれていく(シミュレーションで 20 ライン 6 ドット)。ここでは同じ
        #   平均のドット長で、**合わせ直さない**分数の足し込みを別に回す
        clk_acc = Signal(25)
        dot_cnt = Signal(32)
        self.sync += If(~ready,
            clk_acc.eq(0),
        ).Elif(clk_acc >= hsum,
            clk_acc.eq(clk_acc - hsum + step),
            dot_cnt.eq(dot_cnt + 1),
        ).Else(
            clk_acc.eq(clk_acc + step),
        )
        vs_pend = Signal()
        vs_now = Signal()
        self.comb += vs_now.eq(vs_pend | vs_edge)
        meta = stream.SyncFIFO([("face", nface_bits), ("row", row_bits),
                                ("frame", 16), ("ts", 32)], fifo_depth)
        self.submodules += meta
        push_ok = Signal()
        self.comb += [
            push_ok.eq(start & ready & seen_hs & (line < (height >> 1))),
            meta.sink.valid.eq(push_ok),
            meta.sink.face.eq(wface),
            meta.sink.row.eq(Cat(C(0, 1), line)),
            meta.sink.frame.eq(frame),
            meta.sink.ts.eq(ts_line),
        ]
        self.sync += [
            If(push_ok,
                If(meta.sink.ready,
                    wface.eq(wface + 1),
                ).Else(self.stat_drops.eq(self.stat_drops + 1)),
            ),
            If(vs_edge & ~start, vs_pend.eq(1)),
            # 縁が予想より遅れて来たら(はずみ車が先に数えたライン)、本物の縁で
            # 読み直す。timestamp はそのラインを送るときに使うので間に合う
            If(rephase, ts_line.eq(dot_cnt)),
            If(start,
                ts_line.eq(dot_cnt),
                If(vs_now,
                    vs_pend.eq(0),
                    line.eq(0),
                    frame.eq(frame + 1),
                ).Elif(line != 0xFFFF, line.eq(line + 1)),
            ),
        ]
        self.comb += [
            self.line_valid.eq(meta.source.valid),
            self.line_face.eq(meta.source.face),
            self.line_row.eq(meta.source.row),
            self.line_frame.eq(meta.source.frame),
            self.line_ts.eq(meta.source.ts),
            self.line_first.eq(0),
            self.line_last.eq(entries - 1),
            meta.source.ready.eq(self.line_ack),
        ]

        # --- 測定(MODE 用) ---
        # 1秒窓: fH / fV / ドットの数
        # ★カウンタは必要な幅だけにする(ロジック使用率が厳しい)。1秒窓で
        #   HS は 20万回(200kHz)、VS は 1000回、ドットは sys の数を超えない
        tick = Signal(max=meas_clks)
        hs_n = Signal(18); vs_n = Signal(10); dot_n = Signal(max=meas_clks + 1)
        self.sync += If(tick == meas_clks - 1,
            tick.eq(0),
            self.meas_hfreq.eq(hs_n),
            self.meas_vfreq.eq(vs_n * 1000),
            self.meas_dotclk.eq(dot_n),
            hs_n.eq(0), vs_n.eq(0), dot_n.eq(0),
        ).Else(
            tick.eq(tick + 1),
            If(start, hs_n.eq(hs_n + 1)),
            If(vs_edge, vs_n.eq(vs_n + 1)),
            If(dot, dot_n.eq(dot_n + 1)),
        )
        self.comb += self.meas_htotal.eq(self.cfg_htotal)

        # フレームの組: 行 0 が始まる HS から次の行 0 の HS まで。
        # 直近2フレームの合計を出し、同じ値が続いたときだけ更新する
        # (TvpCapture の meas_frame_* と同じ意味。MEAS_FRAME_VSYNCS = 2)
        fclk = Signal(max=frame_timeout + 1)
        prev_clk = Signal(max=frame_timeout + 1); prev_lines = Signal(16)
        last_pair = Signal(16)
        cur_lines = Signal(16)
        pair_clk = Signal(32); pair_lines = Signal(16)
        self.comb += [
            cur_lines.eq(line + 1),
            pair_clk.eq(prev_clk + fclk),
            pair_lines.eq(prev_lines + cur_lines),
        ]
        self.sync += [
            self.meas_frame_new.eq(0),
            If(start & vs_now,
                fclk.eq(1),
                prev_clk.eq(fclk),
                prev_lines.eq(cur_lines),
                self.meas_vtotal.eq(cur_lines),
                last_pair.eq(pair_lines),
                If((pair_lines == last_pair) & (prev_lines == cur_lines)
                   & (prev_lines != 0),
                    self.meas_vtotal_stable.eq(cur_lines),
                    self.meas_frame_clocks.eq(pair_clk),
                    self.meas_frame_lines.eq(pair_lines),
                    If(self.meas_frame_lines != pair_lines,
                       self.meas_frame_new.eq(1)),
                ),
            ).Elif(fclk >= frame_timeout,
                # VS が来なくなったら組を消す(受信側は1秒窓の値に戻る)
                self.meas_frame_clocks.eq(0),
                self.meas_frame_lines.eq(0),
                prev_lines.eq(0),
            ).Else(fclk.eq(fclk + 1)),
        ]
        vact = Signal(16)
        self.comb += [
            vact.eq(Mux(self.meas_vtotal_stable > (height >> 1),
                        height >> 1, self.meas_vtotal_stable)),
            self.out_vactive.eq(Cat(C(0, 1), vact)),
        ]


class CaptureSel(Module):
    """TvpCapture と DigitalRgbCapture を `sel` で切り替えて送出部へ渡す。

    送出部が読むラインと MODE の口だけを切り替え、それ以外(TVP の診断・設定
    `cfg_*` / `stat_*`)は TvpCapture のものをそのまま見せる。
    sel = 1 でデジタルRGB(CONFIG 0x003A video_src)。

    ★**選ばれていない側のラインは pop しない**ので、その側のメタ FIFO は
      満杯になってラインを捨て続ける(どちらも捨てたラインを数えるだけで害は無い)。
    """

    OUTS = ("line_valid", "line_row", "line_frame", "line_field", "line_face",
            "line_ts", "line_first", "line_last", "rd_data", "il_slot1",
            "out_vactive", "meas_dotclk", "meas_hfreq", "meas_vfreq",
            "meas_htotal", "meas_vtotal", "meas_vtotal_stable",
            "meas_frame_clocks", "meas_frame_lines", "meas_frame_new")

    def __init__(self, tvp, drgb, sel):
        self._tvp = tvp
        self.width = tvp.width
        self.height = tvp.height
        for n in self.OUTS:
            t = getattr(tvp, n)
            o = Signal(len(t), name="sel_" + n)
            setattr(self, n, o)
            self.comb += o.eq(Mux(sel, getattr(drgb, n), t))
        self.line_ack = Signal()
        self.rd_face = Signal(len(tvp.rd_face))
        self.rd_word = Signal(len(tvp.rd_word))
        self.comb += [
            tvp.line_ack.eq(self.line_ack & ~sel),
            drgb.line_ack.eq(self.line_ack & sel),
            tvp.rd_face.eq(self.rd_face), drgb.rd_face.eq(self.rd_face),
            tvp.rd_word.eq(self.rd_word), drgb.rd_word.eq(self.rd_word),
        ]

    def __getattr__(self, name):
        try:
            return Module.__getattr__(self, name)
        except AttributeError:
            if name.startswith("_"):
                raise
            return getattr(self.__dict__["_tvp"], name)

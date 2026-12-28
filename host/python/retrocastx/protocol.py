"""RetroCastX protocol v0: packet pack/unpack.

See docs/protocol-v0.md. All fields little-endian.
"""
import struct
from dataclasses import dataclass
from typing import Optional, Tuple

MAGIC = 0x52
VERSION = 0
DEFAULT_PORT = 34600

TYPE_LINE = 0
TYPE_MODE = 1
TYPE_AUDIO = 2
TYPE_INFO = 3       # ANNOUNCE: ボード→ブロードキャスト(発見用)
TYPE_SUBSCRIBE = 4  # アプリ→ボード: 映像の送り先を自分に向ける
TYPE_CONFIG = 5     # アプリ→ボード: 設定読み書き(ボードはREPLYを返す)

# AUDIO sources / formats
AUDIO_SRC_RGB = 0        # D-SUB15(RGB端子)の音声
AUDIO_SRC_MSX = 1        # ミニDIN8(MSX/第2入力)の音声
AUDIO_SRC_SPDIF = 2      # 光デジタル
AUDIO_SRC_COMPOSITE = 3  # 小亀基板(コンポジット/S端子)の音声
AUDIO_FMT_PCM16 = 0  # s16le 2ch インターリーブ

# CONFIG
CFG_TARGET_BOARD = 0
CFG_TARGET_ARGUSX = 1
CFG_OP_SET = 0
CFG_OP_GET = 1
CFG_FLAG_REPLY = 0x01
CFG_KEY_AUDIO_ENABLE = 0x0001   # board: bit0=RGB音声, bit1=LINE, bit2=S/PDIF
CFG_KEY_ARGUSX_INPUT = 0x0001   # ArgusX: 映像入力選択
# 画枠パラメータ(board)。gateware/retrocastx_stream.py と client/src/protocol.rs と対応
CFG_KEY_VBP = 0x0010            # キャプチャ窓の先頭をVSYNCの何行後にするか
CFG_KEY_HS_OFFSET = 0x0011      # 水平バックポーチ[DATACLK]
CFG_KEY_PLL_DIVIDE = 0x0012     # H-PLL帰還分周比=1ライン当たりDATACLK数
CFG_KEY_INTERLACE = 0x0013      # インターレース(ウィーブ)
CFG_KEY_F2_ROW = 0x0014         # 第2フィールドが始まる row(0=vtotal/2)
CFG_KEY_FIELD_SWAP = 0x0015     # フィールドの偶奇を入れ替える
CFG_KEY_FIELD_SRC = 0x0016      # 方式2の極性の取得元 0=位相 1=FIDOUT
CFG_KEY_VIDEO_BW = 0x0017       # TVPのアナログ映像帯域 0=最大 〜 15=最小
CFG_KEY_FINE_CLAMP = 0x0018     # TVPのファインクランプ制御(レジスタ0x2A)
CFG_KEY_PLL_CTL = 0x0019        # TVPのPLL設定(レジスタ0x03 VCOレンジ+チャージポンプ)
CFG_KEY_CLAMP_START = 0x001A    # TVPのクランプ開始位置(レジスタ0x05)
CFG_KEY_CLAMP_WIDTH = 0x001B    # TVPのクランプ幅(レジスタ0x06)
CFG_KEY_GAIN_B = 0x001C         # 細ゲイン Blue (レジスタ0x08) Gain=1+N/256
CFG_KEY_GAIN_G = 0x001D         # 細ゲイン Green(レジスタ0x09)
CFG_KEY_GAIN_R = 0x001E         # 細ゲイン Red  (レジスタ0x0A)
CFG_KEY_PHASE = 0x001F          # サンプリング位相 0..31 (レジスタ0x04 bit[7:3])
CFG_KEY_SYNC_CTL = 0x0022       # TVP同期制御(レジスタ0x0E) 下記 SYNC_* を入れる
CFG_KEY_FULL_LINE = 0x0030      # 1ラインまるごと送る(非黒範囲の最適化を切る)
# TVPの同期スライサ/セパレータ調整(レジスタ10h/11h/12h/13h)。C-SYNC入力や
# SOG入力を実機で追い込むための足回り。0x23〜0x26 は診断キーに使われているので
# 0x50 から取っている(retrocastx_stream.py の reply_cases と対応)
CFG_KEY_SOG_THRESH = 0x0050     # レジスタ10h bit[7:3] SOGスライス閾値(5bit値)
                                #   下位3bitはクランプ選択なのでボード側が保持する
CFG_KEY_SEP_THRESH = 0x0051     # レジスタ11h 同期セパレータ閾値
CFG_KEY_PRECOAST = 0x0052       # レジスタ12h プリコースト[ライン] 最低1が必要
CFG_KEY_POSTCOAST = 0x0053      # レジスタ13h ポストコースト[ライン] 最低1が必要
# TVP自身が測った値(読み取り専用)。キャプチャロジックに依存しない絶対値なので、
# 「H/Vが入力にロックしているか」の判定はこれで行う。SOG(C-SYNC)運用では生同期
# ピンが無信号で 0x2A〜0x2C が使えないため、これが唯一の絶対測定になる
CFG_KEY_SYNCDET = 0x0054        # レジスタ14h 同期検出ステータス
CFG_KEY_LINES_PER_FRAME = 0x0055  # レジスタ37h:38h TVPが測ったライン数/フレーム
CFG_KEY_CLOCKS_PER_LINE = 0x0056  # レジスタ39h:3Ah TVPが測ったDATACLK数/ライン
CFG_KEY_LPF_MSBS = 0x0057       # レジスタ38h 生値。bit5=P/I detect(0=インターレース)
# TVPのHSOUT/VSOUTを sysクロック基準で測った絶対値(読み取り専用)。SOG(C-SYNCのみの
# 機種)では 0x002A〜0x002C が無信号で0になるため、ロック判定はこちらで行う。
# DATACLK基準の測定はPLL出力自身を測る循環参照になり常に pll_divide を返す
CFG_KEY_FH_TVP = 0x0058         # TVP HSOUT周波数 [Hz]
CFG_KEY_FV_TVP = 0x0059         # TVP VSOUT周波数 [mHz]
CFG_KEY_LINES_TVP = 0x005A      # VSOUT間のHSOUT数(=vtotal)
# SOGOUT(同期スライサ直後)から測ったコンポジット同期の内訳(読み取り専用)。
# TVP経由のHSOUT/VSOUTはインターレースの半ライン位相を失う(実測でLINEのtsが
# 全フィールド同位相、フィールド間隔も整数ライン)ので、C-SYNCのみの機種で
# 織り込みを成立させるにはこちらから位相を取るしかない
CFG_KEY_SOG_HLEN = 0x0060       # SOGOUTの水平周期[pixクロック]
CFG_KEY_SOG_LOWMAX = 0x0061     # 直近で見た最長Low期間[pixクロック]
CFG_KEY_SOG_VPHASE = 0x0062     # 垂直区間開始時の、直前水平エッジからの経過 = 半ライン位相
CFG_KEY_SOG_VLINES = 0x0063     # 垂直区間の間隔[水平エッジ数]
CFG_KEY_SOG_VTH = 0x0064        # 垂直とみなすLow期間の閾値[pixクロック] 既定400
CFG_KEY_FIELD_INVERT = 0x0066   # インターレースのフィールド極性を入れ替える(0/1)
CFG_KEY_SYNC_CTL2 = 0x005B      # レジスタ22h 同期処理制御。bit0=VS Bypass bit1=VS Select
                                #   bit0=1 で VSOUT を同期セパレータ直結にする。既定0x08 では
                                #   セパレータ非活動時にハーフライン積算器がVSOUTを作り、
                                #   progressive 262ライン機では2フレームに1回になる
CFG_KEY_SYNC_BYPASS = 0x005C    # レジスタ36h bit0=HS BP bit1=VS BP(生同期を素通し。診断用)
CFG_KEY_IN_MUX2 = 0x005D        # レジスタ1Ah bit[7:6]=SOG LPF bit[5:4]=クランプLPF
                                #   既定C2hはSOG LPFバイパス+クランプ4.8MHz(HDTV向け)。
                                #   15kHz機は 0x12 (SOG 2.5MHz + クランプ 0.5MHz) が適正
# --- コンポジット(緑ピンにCVBS)用のアナログ前段。3つセットで動かす ---
# ミッドレベルクランプだけ入れると白が飽和する(ブランキングが512に座るので
# +100 IRE に使えるのが残り512コードだけ)。粗ゲインを必ず一緒に下げる。
CFG_KEY_CLAMP_SEL = 0x005E      # レジスタ10h bit[2:0] bit2=Blue bit1=Green bit0=Red
                                #   0=ボトムレベル 1=ミッドレベル
                                #   RGB入力は 0b000 / CVBSは 0b010(Greenのみミッド)
CFG_KEY_COARSE_GAIN_GB = 0x005F # レジスタ1Bh [7:4]=Green [3:0]=Blue、Gain=0.5+N/10
                                #   RGB入力は 0x77(1.2倍) / CVBSは 0x07(Green 0.5倍)
CFG_KEY_COARSE_OFF_G = 0x0065   # レジスタ1Fh bit[5:0] 粗アナログオフセット Green
                                #   10h=+64コード(既定) 1Fh=+124コード 3Fh=-124コード
                                #   ボトムレベルのままバーストを救う逃げ道に使う
CFG_KEY_COARSE_GAIN_R = 0x0067  # レジスタ1Ch 粗アナログゲイン Red。**1Bhとビット割りが
                                #   違う**: [7:4]=Reserved [3:0]=N、Gain=0.5+N/10。
                                #   同じ1.2倍でも 1Bh=0x77 / 1Ch=0x07。S端子のCで使う
CFG_KEY_COARSE_OFF_R = 0x0068   # レジスタ20h bit[5:0] 粗アナログオフセット Red
CFG_KEY_NO_RAW_PHASE = 0x006A   # 1=生同期の位相をフィールド極性に使わない
CFG_KEY_RAW_CSYNC = 0x006F      # 1=生HSYNC の複合同期から V を分離して生VSYNC の代わりにする(4線)
CFG_KEY_KOKAME_SEL = 0x0096     # 小亀基板の入力切替 0=コンポジット/コンポーネント 1=S端子
CFG_KEY_KLED_IDLE = 0x0097      # 小亀のLEDの切断中の動作 0=そのまま 1=呼吸 2=消灯(0x004C に 2 でこれだけ焼ける)
                                #   ★生同期を繋がない方式(コンポジット/S端子/MSX)
                                #     では 1。未接続の同期入力が自己発振して
                                #     raw_ok が誤って立ち、極性が決まらなくなる
CFG_KEY_IN_MUX1 = 0x0069        # レジスタ19h [7:6]=SOG [5:4]=R [3:2]=G [1:0]=B
                                #   00=_1 / 01=_2 / 10=_3(Gのみ 11=_4)
                                #   v0.9.0 は入力ごとに系統が分かれているので全ビット
                                #   同じ値: 0x00=J5(S端子/コンポジット) /
                                #   0x55=aux 2x5(第2入力) / 0xAA=D-SUB
                                #   ★入力方式の切替に必須。以前はビルド時定数だった
CFG_KEY_FRAME_SKIP = 0x0035     # フレーム間引き 0=毎フレーム / 1=2回に1回 …
CFG_KEY_PIXFMT = 0x0036         # 伝送ピクセル形式。1=RGB555(既定) / 3=YC8(生8bit)
CFG_KEY_VIDEO_SRC = 0x003A      # 映像の出どころ 0=TVP(既定) / 1=デジタルRGB(RGBI4 で送る。caps bit5)
                                #   YC8にすると「黒でない範囲」の最適化は自動で切れる
                                #   (ライン全体が中身なので範囲の概念が成立しない)
# ARP学習の診断(読み取り専用)。gateware/retrocastx_net.py の ArpLearner。
# 相手がARP要求に応答しない環境(別サブネットのWindows)で、ボードが宛先MACを
# 受信パケットから学習できているかを見る
CFG_KEY_ARP_LEARNS = 0x0040       # 学習した回数
CFG_KEY_ARP_HITS = 0x0041         # 学習した表で即答した回数
CFG_KEY_ARP_MISSES = 0x0042       # 本物のARPへ委譲した回数
CFG_KEY_ARP_LAST_IP = 0x0043      # 最後に学習した相手のIP(ネットワークバイト順の整数)
CFG_KEY_ARP_LAST_MAC_LO = 0x0044  # 同 MACの下位4バイト
CFG_KEY_ARP_LAST_MAC_HI = 0x0045  # 同 MACの上位2バイト
# LAN ポートの状態(読み取り専用)。gw は LAN0/LAN1 の両方から受け、相手が見えた
# ポートへ返す(gateware/retrocastx_net.py の DualPortMAC)
#   bit0 = 宛先の分からないフレームを出すポート(最後に自分宛が来たポート)
#   bit4 = LAN0 のリンク / bit5 = LAN1 のリンク
#   bit8 = LAN0 の EUI-48 を読めた / bit9 = LAN1 の EUI-48 を読めた
CFG_KEY_NET_PORTS = 0x004E
# ポートごとのフレーム数(読み取り専用、8bit で一周)
#   [7:0] LAN0 受信 / [15:8] LAN1 受信 / [23:16] LAN0 送信 / [31:24] LAN1 送信
CFG_KEY_NET_FRAMES = 0x004F
# MDIO の覗き窓。[4:0]=PHYAD [12:8]=REGAD [19:16]=リンクのビット位置。
# PHYAD の bit0 は、0x006D / 0x006E / 0x007F をどちらの LAN ポートの値として
# 返すかも兼ねる
CFG_KEY_MDIO_SEL = 0x006C
# 個体設定(ボード名 / 静的IP)。実体は基板のEUI-48 EEPROMの空き領域(0x00..0x1F)。
# SETは即座に効き、0x004C で焼くまでは電源で消える(試してから決められる)。
CFG_KEY_NET_MODE = 0x0046         # bit0=静的IPを使う(0=MAC由来のリンクローカル)
CFG_KEY_STATIC_IP = 0x0047        # 静的IP(ネットワークバイト順の整数)
CFG_KEY_NAME0 = 0x0048            # ボード名 バイト0..3(UTF-8, NUL詰め16B)
CFG_KEY_NAME1 = 0x0049            # 同 4..7
CFG_KEY_NAME2 = 0x004A            # 同 8..11
CFG_KEY_NAME3 = 0x004B            # 同 12..15
CFG_KEY_IDENT_SAVE = 0x004C       # SET 1=EEPROMへ焼く / GET 0=未実行 1=実行中 2=成功 3=失敗
CFG_KEY_IDENT_EE = 0x004D         # bit0=妥当な設定ページがあった bit2:1=読出結果(RO)
                                  #   1=未設定 2=壊れている 3=EEPROMが応答しない
# 生同期(TVPを通らない経路)の実測値。pll_divide に依存しない絶対値
CFG_KEY_FH_RAW = 0x002A         # 生HSYNC周波数 [Hz]
CFG_KEY_LINE_ALT = 0x006B       # 1行おきに送る(擬似インターレース)0/1
CFG_KEY_FV_RAW = 0x002B         # 生VSYNC周波数 [mHz]
CFG_KEY_LINES_RAW = 0x002C      # 生VSYNC間の生HSYNC数(=vtotal)

# CFG_KEY_SYNC_CTL に入れる値(TVP7002 レジスタ0x0E)。
# 5線=HSYNC/VSYNC端子から個別に取る(X68000などRGB+HS+VS機)
# 4線=HSYNC端子に来たTTL C-SYNCからVを内部分離する
# SOG =SOGIN端子の映像レベル同期からH/V両方を内部分離する(MSXなどC-SYNCのみの機)
SYNC_5WIRE = 0x52
SYNC_4WIRE_CSYNC = 0x53
SYNC_SOG = 0x5B

# アプリ→ボードのパケット(SUBSCRIBE/CONFIG)の宛先MACワイルドカード。
# 同一LANの全ボードが反応するため、複数ボード環境では実MACを指名すること
WILDCARD_MAC = b"\xff" * 6

# LINE flags
FLAG_LAST_FRAGMENT = 0x01
FLAG_FIELD_ODD = 0x02

# MODE mflags
MFLAG_INTERLACE = 0x0001
MFLAG_HSYNC_NEG = 0x0002
MFLAG_VSYNC_NEG = 0x0004

PIXFMT_RGB888 = 0
PIXFMT_RGB555 = 1
PIXFMT_RGB565 = 2
# YC8: 2B/px の生ADC値。byte0 = 緑ch 8bit / byte1 = 赤ch 8bit。
# コンポジットを緑ピンに入れる運用では byte0 が CVBS そのもの(byte1は未使用≒0)、
# 将来のS-Videoでは byte0=Y / byte1=C になる。RGB555の5bitではカラーバーストが
# 数コードしか無くて副搬送波の位相を推定できないので、復調用には8bitが要る。
# 2B/px は RGB555 と同じなので、断片化・MTU計算・受信バッファは共通のまま。
PIXFMT_YC8 = 3
# YCC422: コンポーネント用 2B/px。2画素で Y0 Cb0 Y1 Cr0(色差は偶数画素の値)。
# CVBS8 : コンポジット用 1B/px。緑ch(CVBS)だけ。どちらも ANNOUNCE caps bit1
#         (CAP_COMPACT)を持つボードだけが送れる
PIXFMT_YCC422 = 4
PIXFMT_CVBS8 = 5
# RGBI4: デジタルRGB 用 4bit/px。1バイト2画素で下位4bitが先。bit0=R bit1=G bit2=B bit3=I。
#        ANNOUNCE caps bit5(CAP_DRGB)を持つボードが video_src=1 のときに送る
PIXFMT_RGBI4 = 6
CAP_COMPACT = 1 << 1
# caps bit2: 小亀のLEDの切断中の動作(CONFIG 0x0097)に対応している(gw-v1.4.0 以降)
CAP_LED_IDLE = 1 << 2
# caps bit3: MODE の末尾に、1フレームの sys クロック数・ライン数・sys クロック周波数が
# 付く(gw-v1.5.0 以降)。同じフレームの組なので fH = lines × sys_clk_hz / frame_clocks
CAP_FRAME_CLOCKS = 1 << 3
# caps bit4: 表示遅延の計測(フォトトランジスタ、CONFIG 0x00A0〜0x00A6)に対応している
CAP_PHOTO_LAT = 1 << 4
# caps bit5: デジタルRGB(入力4)の映像を取り込める(CONFIG 0x003A)
CAP_DRGB = 1 << 5
# caps bit6: ジャンボフレームで送れる。SUBSCRIBE の max_payload がボードのジャンボの
# 大きさ(8972)以上なら、映像をその大きさで切る(gw-v1.13.0 以降)
CAP_JUMBO = 1 << 6
# caps bit7(gw-v1.17.0 以降): SUBSCRIBE の flags bit2 で頼むと、複数の LINE を1つの UDP に連結して送る
CAP_BUNDLE = 1 << 7

BYTES_PER_PX = {PIXFMT_RGB888: 3, PIXFMT_RGB555: 2, PIXFMT_RGB565: 2,
                PIXFMT_YC8: 2, PIXFMT_YCC422: 2, PIXFMT_CVBS8: 1}


def payload_len(pixfmt: int, count_px: int) -> int:
    """count_px 画素ぶんの中身のバイト数(RGBI4 は1バイト2画素)"""
    if pixfmt == PIXFMT_RGBI4:
        return (count_px + 1) // 2
    return count_px * BYTES_PER_PX[pixfmt]

_COMMON = struct.Struct("<BBBBHH")        # magic, version, type, flags, frame, seq
_LINE = struct.Struct("<HHHBBI")          # line, offset_px, count_px, pixfmt, mode_id, timestamp
_MODE = struct.Struct("<BBHHHHHIII")      # mode_id, pixfmt, mflags, hactive, htotal,
                                          # vactive, vtotal, dotclk_hz, hfreq_mhz, vfreq_mhz
_MODE_TAIL = struct.Struct("<IHHI")       # frame_clocks, frame_lines, frame_vsyncs, sys_clk_hz
                                          # (caps bit3。無いボードの MODE はここで終わる)
_INFO = struct.Struct("<6s4sHHH16s")      # mac, ip, udp_port, fw_version, caps, name
_AUDIO = struct.Struct("<BBHII")          # source, format, nsamples, rate_hz, timestamp
_SUB = struct.Struct("<6sH")              # 宛先mac + 受けられる UDP ペイロードの最大(0=標準)
_CONFIG = struct.Struct("<6s2xBBHI")      # 宛先mac(応答時=ボード自身), 予約2B,
                                          # target, op, key, value

COMMON_SIZE = _COMMON.size               # 8
LINE_HDR_SIZE = _LINE.size               # 12
MODE_HDR_SIZE = _MODE.size               # 24
MODE_TAIL_SIZE = _MODE_TAIL.size         # 12
INFO_SIZE = _INFO.size                   # 32
AUDIO_HDR_SIZE = _AUDIO.size             # 12
SUB_SIZE = _SUB.size                     # 8
CONFIG_SIZE = _CONFIG.size               # 16


@dataclass
class Mode:
    mode_id: int
    pixfmt: int
    mflags: int
    hactive: int
    htotal: int
    vactive: int
    vtotal: int
    dotclk_hz: int
    hfreq_mhz_x1000: int
    vfreq_mhz_x1000: int
    # 末尾(caps bit3)。1フレームの sys クロック数とライン数(同じフレームの組)、
    # sys クロック周波数。0 = 付いていない/測れていない
    frame_clocks: int = 0
    frame_lines: int = 0
    frame_vsyncs: int = 0
    sys_clk_hz: int = 0
    # From the common header; filled in by parse(), unused by pack().
    frame: int = 0
    seq: int = 0

    def pack(self, frame: int, seq: int) -> bytes:
        p = _COMMON.pack(MAGIC, VERSION, TYPE_MODE, 0, frame & 0xFFFF, seq & 0xFFFF) + _MODE.pack(
            self.mode_id & 0xFF, self.pixfmt, self.mflags,
            self.hactive, self.htotal, self.vactive, self.vtotal,
            self.dotclk_hz, self.hfreq_mhz_x1000, self.vfreq_mhz_x1000)
        if self.sys_clk_hz:
            p += _MODE_TAIL.pack(self.frame_clocks, self.frame_lines, self.frame_vsyncs,
                                 self.sys_clk_hz)
        return p

    def frame_hfreq_hz(self) -> float:
        """末尾の組から出した fH [Hz]。付いていなければ 0"""
        if not (self.frame_clocks and self.sys_clk_hz):
            return 0.0
        return self.frame_lines * self.sys_clk_hz / self.frame_clocks


@dataclass
class Line:
    frame: int
    seq: int
    flags: int
    line: int
    offset_px: int
    count_px: int
    pixfmt: int
    mode_id: int
    timestamp: int
    pixels: bytes

    @property
    def last_fragment(self) -> bool:
        return bool(self.flags & FLAG_LAST_FRAGMENT)


@dataclass
class Announce:
    """ボードが毎秒ブロードキャストする自己紹介(発見用)。

    受信側はデータグラムの送信元アドレスを正とすべき(ip フィールドは参考値。
    ボードが自IPを知らない構成では 0.0.0.0 になり得る)。
    """
    mac: bytes           # 6 bytes
    ip: str              # dotted quad
    udp_port: int
    fw_version: int
    caps: int
    name: str
    seq: int = 0
    flags: int = 0       # ANN_FLAG_*(送り先の状態)

    def pack(self, seq: int) -> bytes:
        import socket as _s
        return _COMMON.pack(MAGIC, VERSION, TYPE_INFO, 0, 0, seq & 0xFFFF) + _INFO.pack(
            self.mac, _s.inet_aton(self.ip), self.udp_port,
            self.fw_version, self.caps, self.name.encode("ascii")[:16].ljust(16, b"\0"))


@dataclass
class Audio:
    """音声サンプル。timestamp は映像LINEと同一のドットクロックカウンタ(A/V同期用)。"""
    frame: int
    seq: int
    source: int          # AUDIO_SRC_*
    format: int          # AUDIO_FMT_*
    nsamples: int        # サンプルフレーム数(L+Rで1)
    rate_hz: int
    timestamp: int
    samples: bytes       # s16le L/R interleaved


@dataclass
class Config:
    """設定読み書き(app→board)/応答(board→app、flags bit0=REPLY)。

    mac: 要求時=宛先ボードMAC(WILDCARD_MACで全ボード)、
         応答時=ボード自身のMAC(静的IP衝突環境でも応答元を判別できる)。
    """
    seq: int
    flags: int
    mac: bytes           # 6 bytes
    target: int          # CFG_TARGET_*
    op: int              # CFG_OP_*
    key: int
    value: int

    @property
    def is_reply(self) -> bool:
        return bool(self.flags & CFG_FLAG_REPLY)


@dataclass
class Subscribe:
    """アプリ→ボード(発見/購読)。mac=宛先ボード(WILDCARD_MACで全ボード)。"""
    seq: int
    flags: int
    mac: bytes


def pack_audio(frame: int, seq: int, source: int, rate_hz: int,
               timestamp: int, samples: bytes, fmt: int = AUDIO_FMT_PCM16) -> bytes:
    if fmt == AUDIO_FMT_PCM16:
        nsamples, rem = divmod(len(samples), 4)  # s16le * 2ch
        if rem:
            raise ValueError("sample buffer not a multiple of 4 bytes")
    else:
        raise ValueError("unknown audio format %d" % fmt)
    return (_COMMON.pack(MAGIC, VERSION, TYPE_AUDIO, 0, frame & 0xFFFF, seq & 0xFFFF)
            + _AUDIO.pack(source, fmt, nsamples, rate_hz, timestamp & 0xFFFFFFFF)
            + samples)


def pack_config(seq: int, target: int, op: int, key: int, value: int = 0,
                reply: bool = False, mac: bytes = WILDCARD_MAC) -> bytes:
    flags = CFG_FLAG_REPLY if reply else 0
    return (_COMMON.pack(MAGIC, VERSION, TYPE_CONFIG, flags, 0, seq & 0xFFFF)
            + _CONFIG.pack(mac, target, op, key, value & 0xFFFFFFFF))


# SUBSCRIBE flags
SUB_FLAG_ANNOUNCE_ONLY = 0x01  # 発見のみ(ストリーム送り先は変更しない)
SUB_FLAG_RENEW = 0x02          # 延長専用(いまの送り先から来たときだけ効く。奪わない)
SUB_FLAG_BUNDLE = 0x04         # 複数の LINE を1つの UDP に連結してよい(caps bit7)

# ANNOUNCE の共通ヘッダ flags。送り先の状態を、ANNOUNCE の宛先から見て返す
ANN_FLAG_OWNER_INFO = 0x01     # 下の2ビットが有効(古いゲートウェアは 0)
ANN_FLAG_STREAMING = 0x02      # 映像をどこかへ送っている(購読が生きている)
ANN_FLAG_YOURS = 0x04          # その送り先が、この ANNOUNCE の宛先


def pack_subscribe(seq: int, announce_only: bool = False,
                   mac: bytes = WILDCARD_MAC, renew: bool = False,
                   max_payload: int = 0, bundle: bool = False) -> bytes:
    """アプリ→ボード。ブロードキャスト可。

    macで宛先ボードを指名する(WILDCARD_MACで全ボード)。一致したボードは
    ANNOUNCEを送信元へユニキャストで返し、announce_only=False なら
    以後の映像ストリームの送り先もこのパケットの送信元に切り替える。
    ワイルドカードでの本購読は単一ボードLAN専用(全ボードがストリームを向けてくる)。
    renew=True は延長専用で、送信元がいまの送り先のときだけ効く(奪わない)。
    max_payload は受けられる UDP ペイロードの最大(0 = 標準の 1472)。ボードが
    ジャンボフレームに対応していて(caps bit6)、この値がボードのジャンボの大きさ
    以上なら、映像をその大きさで切って送る。
    bundle=True は、複数の LINE を1つの UDP に連結してよいという申告(caps bit7)。
    頼んだら受けた UDP を split() で分けてから parse すること。
    """
    flags = (SUB_FLAG_ANNOUNCE_ONLY if announce_only else 0) | \
        (SUB_FLAG_RENEW if renew else 0) | \
        (SUB_FLAG_BUNDLE if bundle else 0)
    return (_COMMON.pack(MAGIC, VERSION, TYPE_SUBSCRIBE, flags, 0, seq & 0xFFFF)
            + _SUB.pack(mac, max_payload & 0xFFFF))


def pack_line(frame: int, seq: int, line: int, offset_px: int, pixfmt: int,
              mode_id: int, timestamp: int, pixels: bytes,
              last_fragment: bool = True, field_odd: bool = False) -> bytes:
    if pixfmt == PIXFMT_RGBI4:
        count_px = len(pixels) * 2  # 1バイト2画素(奇数画素は渡さない)
    else:
        bpp = BYTES_PER_PX[pixfmt]
        count_px, rem = divmod(len(pixels), bpp)
        if rem:
            raise ValueError("pixel buffer not a multiple of bytes-per-pixel")
    flags = (FLAG_LAST_FRAGMENT if last_fragment else 0) | (FLAG_FIELD_ODD if field_odd else 0)
    return (_COMMON.pack(MAGIC, VERSION, TYPE_LINE, flags, frame & 0xFFFF, seq & 0xFFFF)
            + _LINE.pack(line, offset_px, count_px, pixfmt, mode_id & 0xFF, timestamp & 0xFFFFFFFF)
            + pixels)


def split(datagram: bytes):
    """1つの UDP に連結された LINE を1つずつ返す。LINE 以外と単独の LINE はそのまま。"""
    while (len(datagram) > COMMON_SIZE + LINE_HDR_SIZE and datagram[2] == TYPE_LINE
           and datagram[0] == MAGIC and datagram[1] == VERSION):
        count_px = int.from_bytes(datagram[12:14], "little")
        pixfmt = datagram[14]
        if pixfmt not in BYTES_PER_PX and pixfmt != PIXFMT_RGBI4:
            break
        n = COMMON_SIZE + LINE_HDR_SIZE + payload_len(pixfmt, count_px)
        if n >= len(datagram):
            break
        yield datagram[:n]
        datagram = datagram[n:]
    yield datagram


def parse(datagram: bytes) -> Tuple[int, object]:
    """Parse a datagram. Returns (type, Line|Mode). Raises ValueError on malformed input."""
    if len(datagram) < COMMON_SIZE:
        raise ValueError("short datagram")
    magic, version, ptype, flags, frame, seq = _COMMON.unpack_from(datagram, 0)
    if magic != MAGIC or version != VERSION:
        raise ValueError("bad magic/version")
    body = datagram[COMMON_SIZE:]
    if ptype == TYPE_LINE:
        if len(body) < LINE_HDR_SIZE:
            raise ValueError("short LINE packet")
        line, offset_px, count_px, pixfmt, mode_id, timestamp = _LINE.unpack_from(body, 0)
        pixels = body[LINE_HDR_SIZE:]
        known = pixfmt in BYTES_PER_PX or pixfmt == PIXFMT_RGBI4
        if not known or len(pixels) != payload_len(pixfmt, count_px):
            raise ValueError("LINE payload size mismatch")
        return ptype, Line(frame, seq, flags, line, offset_px, count_px,
                           pixfmt, mode_id, timestamp, pixels)
    if ptype == TYPE_MODE:
        if len(body) < MODE_HDR_SIZE:
            raise ValueError("short MODE packet")
        tail = (_MODE_TAIL.unpack_from(body, MODE_HDR_SIZE)
                if len(body) >= MODE_HDR_SIZE + MODE_TAIL_SIZE else (0, 0, 0, 0))
        return ptype, Mode(*_MODE.unpack_from(body, 0), *tail, frame=frame, seq=seq)
    if ptype == TYPE_INFO:
        if len(body) < INFO_SIZE:
            raise ValueError("short INFO packet")
        import socket as _s
        mac, ip4, port, fw, caps, name = _INFO.unpack_from(body, 0)
        return ptype, Announce(mac, _s.inet_ntoa(ip4), port, fw, caps,
                               name.rstrip(b"\0").decode("ascii", "replace"), seq=seq,
                               flags=flags)
    if ptype == TYPE_AUDIO:
        if len(body) < AUDIO_HDR_SIZE:
            raise ValueError("short AUDIO packet")
        source, fmt, nsamples, rate_hz, timestamp = _AUDIO.unpack_from(body, 0)
        samples = body[AUDIO_HDR_SIZE:]
        if fmt == AUDIO_FMT_PCM16 and len(samples) != nsamples * 4:
            raise ValueError("AUDIO payload size mismatch")
        return ptype, Audio(frame, seq, source, fmt, nsamples, rate_hz,
                            timestamp, samples)
    if ptype == TYPE_CONFIG:
        if len(body) < CONFIG_SIZE:
            raise ValueError("short CONFIG packet")
        mac, target, op, key, value = _CONFIG.unpack_from(body, 0)
        return ptype, Config(seq, flags, mac, target, op, key, value)
    if ptype == TYPE_SUBSCRIBE:
        if len(body) < SUB_SIZE:
            raise ValueError("short SUBSCRIBE packet")
        (mac, _max_payload) = _SUB.unpack_from(body, 0)
        return ptype, Subscribe(seq, flags, mac)
    raise ValueError("unknown packet type %d" % ptype)


def fragment_line(hactive: int, pixfmt: int, mtu_payload: int) -> list:
    """Split a line of hactive pixels into (offset_px, count_px) fragments that fit
    in mtu_payload bytes of UDP payload (header included)."""
    room = mtu_payload - COMMON_SIZE - LINE_HDR_SIZE
    # RGBI4 は1バイト2画素。断片の境目を偶数画素にそろえる
    max_px = room * 2 if pixfmt == PIXFMT_RGBI4 else room // BYTES_PER_PX[pixfmt]
    if max_px <= 0:
        raise ValueError("MTU too small")
    frags = []
    off = 0
    while off < hactive:
        n = min(max_px, hactive - off)
        frags.append((off, n))
        off += n
    return frags

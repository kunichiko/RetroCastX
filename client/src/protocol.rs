//! RetroCastX protocol v0 (little-endian).
//! Mirror of `host/python/retrocastx/protocol.py` — that file is the reference.

pub const MAGIC: u8 = 0x52;
pub const VERSION: u8 = 0;
pub const DEFAULT_PORT: u16 = 34600;

pub const TYPE_LINE: u8 = 0;
pub const TYPE_MODE: u8 = 1;
#[allow(dead_code)]
pub const TYPE_AUDIO: u8 = 2;
pub const TYPE_INFO: u8 = 3;
pub const TYPE_SUBSCRIBE: u8 = 4;
pub const TYPE_CONFIG: u8 = 5;

pub const PIXFMT_RGB888: u8 = 0;
pub const PIXFMT_RGB555: u8 = 1;
pub const PIXFMT_RGB565: u8 = 2;
/// 生ADC値 2B/px。byte0 = 緑ch 8bit / byte1 = 赤ch 8bit。
///
/// コンポジットを D-SUB の緑ピンに入れる運用では byte0 が CVBS そのもの
/// (byte1 は未接続の赤chなので≒0)。将来のS-Videoでは byte0=Y / byte1=C。
/// RGB555 の5bitではカラーバーストが9コードp-pしか無く副搬送波の位相を
/// 推定できないので、復調するには8bitのまま運ぶ必要がある。
/// 2B/px は RGB555 と同じなので断片化もバッファ確保も共通。
pub const PIXFMT_YC8: u8 = 3;
/// コンポーネント用 2B/px。2画素で Y0 Cb0 Y1 Cr0(色差は偶数画素の値)。
///
/// RGB888 の 2/3 の大きさで、送出範囲の固定(0x38/0x39)と組み合わせると
/// 480i の1ラインが1パケット(724画素)に収まる。8bit のまま運ぶので
/// RGB555 のような階調の段差は出ない。受信側は RGB888(Pr/Y/Pb)に展開してから
/// 既存のコンポーネント処理へ渡す。ボードの caps に CAP_COMPACT があるときだけ使う
pub const PIXFMT_YCC422: u8 = 4;
/// コンポジット用 1B/px。緑ch(CVBS)だけ。
///
/// YC8 の赤ch(S端子の C)はコンポジットでは未接続でほぼ0なので、捨てても絵は
/// 変わらない。1ラインが3パケット→2パケットに減る。受信側は YC8 に展開してから
/// 既存の復調へ渡す。ボードの caps に CAP_COMPACT があるときだけ使う
pub const PIXFMT_CVBS8: u8 = 5;
/// デジタルRGB(TTL RGBI)用 4bit/px。1バイトに2画素で、**下位4bitが先(偶数画素)**。
/// 各画素は bit0=R / bit1=G / bit2=B / bit3=I。
///
/// デジタルRGB は1ドットが RGBI の4本の線の 0/1 でしかないので、8bit に広げて
/// 送るのは無駄(RGB555 の 1/4)。ボードは HSYNC からドットクロックを作り直し、
/// 1ライン = `pll_divide` ドットをライン全体で送る(YC8 と同じく「黒でない範囲」の
/// 判定はしない)。`offset_px` と `count_px` は画素単位で、断片の境目は偶数画素。
/// 受信側は機種の色(8色 / 16色)で RGB888 に展開してから既存の処理へ渡す。
/// ボードの caps に CAP_DRGB があるときだけ届く
pub const PIXFMT_RGBI4: u8 = 6;

/// ANNOUNCE caps bit1: YCC422 / CVBS8、送出範囲の固定、間引きの対モードに対応
pub const CAP_COMPACT: u16 = 1 << 1;
/// ANNOUNCE caps bit2: 小亀のLEDの「Viewer が居ないあいだ」の動作(CONFIG 0x0097)に
/// 対応している(gw-v1.4.0 以降)
pub const CAP_LED_IDLE: u16 = 1 << 2;
/// ANNOUNCE caps bit3: MODE の末尾に、1フレームの sys クロック数・ライン数・sys クロック
/// 周波数が付く(gw-v1.5.0 以降)。同じフレームの組なので、そこから出した fH・fV は
/// 前後のモードが混ざらない。parse がそれで `hfreq_mhz_x1000` などを出し直す。
/// これがあれば、届いたラインと合う MODE を1回で信用してよい(modeswitch.rs)
pub const CAP_FRAME_CLOCKS: u16 = 1 << 3;
/// ANNOUNCE caps bit4: 表示遅延の計測(フォトトランジスタ、CONFIG 0x00A0〜0x00A6)に
/// 対応している
pub const CAP_PHOTO_LAT: u16 = 1 << 4;
/// ANNOUNCE caps bit5: デジタルRGB(入力4)の映像を取り込める。CONFIG 0x003A
/// (`video_src`)を 1 にすると、TVP の代わりにデジタルRGB を RGBI4 で送る
pub const CAP_DRGB: u16 = 1 << 5;
/// ANNOUNCE caps bit6: ジャンボフレームで送れる(gw-v1.13.0 以降)。SUBSCRIBE の
/// max_payload が `JUMBO_PAYLOAD` 以上なら、映像をその大きさで切って送る
pub const CAP_JUMBO: u16 = 1 << 6;
/// ANNOUNCE caps bit7(gw-v1.17.0 以降): SUBSCRIBE の `SUB_FLAG_BUNDLE` で頼むと、複数の LINE を1つの
/// UDP に連結して送る。受けたら `split` で分ける
pub const CAP_BUNDLE: u16 = 1 << 7;
/// ジャンボフレームで頼む UDP ペイロードの上限(MTU 9000 − IP 20 − UDP 8)
pub const JUMBO_PAYLOAD: u16 = 8972;
/// これを超える UDP を受けたら、ジャンボフレームで届いている(標準 MTU の上限)
pub const STD_PAYLOAD: usize = 1472;
/// 受信バッファの大きさ(ジャンボを頼んでいるとき)。標準のときは 2048
pub const MAX_DGRAM: usize = 9216;

/// `count_px` 画素ぶんの中身のバイト数。未知の形式は None
pub fn payload_len(pixfmt: u8, count_px: usize) -> Option<usize> {
    match pixfmt {
        PIXFMT_RGB888 => Some(count_px * 3),
        PIXFMT_RGB555 | PIXFMT_RGB565 | PIXFMT_YC8 | PIXFMT_YCC422 => Some(count_px * 2),
        PIXFMT_CVBS8 => Some(count_px),
        PIXFMT_RGBI4 => Some(count_px.div_ceil(2)),
        _ => None,
    }
}

/// 生の ADC 値を運ぶ形式(コンポジット/S端子の復調に回すもの)か
pub fn is_raw8(pixfmt: u8) -> bool {
    matches!(pixfmt, PIXFMT_YC8 | PIXFMT_CVBS8)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mode {
    pub mode_id: u8,
    pub pixfmt: u8,
    /// bit0 = MFLAG_INTERLACE。織り込み済みかどうかで1VSYNC周期あたりの
    /// スロット数が変わる(織り込み時は1ラインが1スロット、そうでなければ2スロット)
    pub mflags: u16,
    pub hactive: u16,
    pub htotal: u16,
    pub vactive: u16,
    pub vtotal: u16,
    pub dotclk_hz: u32,
    pub hfreq_mhz_x1000: u32,
    pub vfreq_mhz_x1000: u32,
    /// 末尾(caps bit3)。1フレームの sys クロック数と、同じフレームのライン数。
    /// 0 = 付いていない/測れていない(VSYNC が来ない等)
    pub frame_clocks: u32,
    pub frame_lines: u16,
    /// 上の2つが何回分の VSYNC 間の合計か(実機は 2。0 は 1 とみなす)。
    /// インターレースは VSYNC 間の HSYNC 数が 260/261 と交互になるので、2回分を
    /// 足さないと fH が ±0.2% 揺れる
    pub frame_vsyncs: u16,
    /// ボードの sys クロック[Hz]。0 = 末尾が付いていない
    pub sys_clk_hz: u32,
    pub seq: u16,
}

impl Mode {
    /// 垂直周波数[Hz]。1フレームの組があれば、mHz に丸める前の値(1〜2ppm)
    pub fn fv_exact(&self) -> f64 {
        if self.frame_clocks != 0 && self.sys_clk_hz != 0 {
            self.sys_clk_hz as f64 * self.frame_vsyncs.max(1) as f64 / self.frame_clocks as f64
        } else {
            self.vfreq_mhz_x1000 as f64 / 1000.0
        }
    }

    /// 末尾の組から fH・fV・dotclk を出し直す。組が無ければ何もしない
    /// (1秒窓で測った値のまま)。
    ///
    /// ★**1秒窓の fH は、モードを切り替えた直後に前後が混ざる。** 窓の途中で
    ///   切り替わると 15.98kHz と 31.5kHz の間の約24kHz になり、ライン数だけ
    ///   新しく fH は古い MODE も届いた(2026-11-10 実機)。組は同じフレームから
    ///   取っているので、ライン数と fH・fV が必ず合う
    fn apply_frame_clocks(&mut self) {
        if self.frame_clocks == 0 || self.sys_clk_hz == 0 || self.frame_lines == 0 {
            return;
        }
        let (clk, sys) = (self.frame_clocks as u64, self.sys_clk_hz as u64);
        let lines = self.frame_lines as u64;
        let fh_mhz = lines * sys * 1000 / clk;
        self.hfreq_mhz_x1000 = fh_mhz.min(u32::MAX as u64) as u32;
        let n = self.frame_vsyncs.max(1) as u64;
        self.vfreq_mhz_x1000 = (sys * 1000 * n / clk).min(u32::MAX as u64) as u32;
        if self.htotal > 0 {
            self.dotclk_hz = (self.htotal as u64 * fh_mhz / 1000).min(u32::MAX as u64) as u32;
        }
    }
}

#[derive(Debug)]
pub struct Line<'a> {
    pub frame: u16,
    pub seq: u16,
    /// bit0 = LAST_FRAGMENT(この断片でラインが完結), bit1 = FIELD_ODD
    pub flags: u8,
    pub line: u16,
    pub offset_px: u16,
    pub count_px: u16,
    pub pixfmt: u8,
    pub mode_id: u8,
    #[allow(dead_code)]
    pub timestamp: u32,
    pub pixels: &'a [u8],
}

/// AUDIO(type=2): s16le L/R interleaved。timestamp は映像LINEと同一の
/// ドットクロックカウンタ(A/V同期用)。
#[derive(Debug)]
pub struct Audio<'a> {
    pub source: u8,          // 0=RGB端子音声, 1=MSX(ミニDIN8), 2=S/PDIF, 3=コンポジット
    pub format: u8,          // 0=PCM16
    pub nsamples: u16,       // サンプルフレーム数(L+Rで1)
    pub rate_hz: u32,
    pub timestamp: u32,
    pub samples: &'a [u8],
    pub seq: u16,
}

pub const AUDIO_FMT_PCM16: u8 = 0;

#[derive(Debug, Clone)]
pub struct Announce {
    /// 共通ヘッダの flags(ANN_FLAG_*)。送り先の状態を、この ANNOUNCE の宛先から見て返す
    pub flags: u8,
    pub mac: [u8; 6],
    pub udp_port: u16,
    pub fw_version: u16,
    pub caps: u16,
    pub name: String,
    pub seq: u16,
}

#[derive(Debug)]
pub enum Packet<'a> {
    Line(Line<'a>),
    Mode(Mode),
    Audio(Audio<'a>),
    Announce(Announce),
    /// CONFIG応答等(共通seq空間の追跡に必要な範囲のみ保持)
    Other { ptype: u8, flags: u8, seq: u16 },
}

fn u16le(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([d[o], d[o + 1]])
}

fn u32le(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

/// 1つの UDP に連結された LINE(CAP_BUNDLE)を1つずつ返す。
///
/// まとめ用のヘッダは無く、区切りは LINE のヘッダ(形式と画素数)から出す。
/// 後ろに何か続くのは LINE だけなので、それ以外と、長さの合わないものは
/// 残りをそのまま1つとして返す(`parse` が弾く)
pub fn split(d: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = Some(d);
    std::iter::from_fn(move || {
        let d = rest.take()?;
        if d.len() > 20 && d[0] == MAGIC && d[1] == VERSION && d[2] == TYPE_LINE {
            if let Some(n) = payload_len(d[14], u16le(d, 12) as usize) {
                if 20 + n < d.len() {
                    let (a, b) = d.split_at(20 + n);
                    rest = Some(b);
                    return Some(a);
                }
            }
        }
        Some(d)
    })
}

pub fn parse(d: &[u8]) -> Result<Packet<'_>, &'static str> {
    if d.len() < 8 {
        return Err("short datagram");
    }
    if d[0] != MAGIC || d[1] != VERSION {
        return Err("bad magic/version");
    }
    let (ptype, flags, frame, seq) = (d[2], d[3], u16le(d, 4), u16le(d, 6));
    let body = &d[8..];
    match ptype {
        TYPE_LINE => {
            if body.len() < 12 {
                return Err("short LINE packet");
            }
            let count_px = u16le(body, 4);
            let pixfmt = body[6];
            let pixels = &body[12..];
            let len = payload_len(pixfmt, count_px as usize).ok_or("unknown pixfmt")?;
            if pixels.len() != len {
                return Err("LINE payload size mismatch");
            }
            Ok(Packet::Line(Line {
                frame,
                seq,
                flags,
                line: u16le(body, 0),
                offset_px: u16le(body, 2),
                count_px,
                pixfmt,
                mode_id: body[7],
                timestamp: u32le(body, 8),
                pixels,
            }))
        }
        TYPE_MODE => {
            if body.len() < 24 {
                return Err("short MODE packet");
            }
            // 末尾(caps bit3)。古いボードの MODE は 24 バイトで終わる
            let tail = body.len() >= 36;
            let mut m = Mode {
                mode_id: body[0],
                pixfmt: body[1],
                mflags: u16le(body, 2),
                hactive: u16le(body, 4),
                htotal: u16le(body, 6),
                vactive: u16le(body, 8),
                vtotal: u16le(body, 10),
                dotclk_hz: u32le(body, 12),
                hfreq_mhz_x1000: u32le(body, 16),
                vfreq_mhz_x1000: u32le(body, 20),
                frame_clocks: if tail { u32le(body, 24) } else { 0 },
                frame_lines: if tail { u16le(body, 28) } else { 0 },
                frame_vsyncs: if tail { u16le(body, 30) } else { 0 },
                sys_clk_hz: if tail { u32le(body, 32) } else { 0 },
                seq,
            };
            m.apply_frame_clocks();
            Ok(Packet::Mode(m))
        }
        TYPE_AUDIO => {
            if body.len() < 12 {
                return Err("short AUDIO packet");
            }
            let format = body[1];
            let nsamples = u16le(body, 2);
            let samples = &body[12..];
            if format != AUDIO_FMT_PCM16 {
                return Err("unknown audio format");
            }
            // s16le × 2ch = 4B/フレーム
            if samples.len() != nsamples as usize * 4 {
                return Err("AUDIO payload size mismatch");
            }
            Ok(Packet::Audio(Audio {
                source: body[0],
                format,
                nsamples,
                rate_hz: u32le(body, 4),
                timestamp: u32le(body, 8),
                samples,
                seq,
            }))
        }
        TYPE_INFO => {
            if body.len() < 32 {
                return Err("short INFO packet");
            }
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&body[0..6]);
            let name_raw = &body[16..32];
            let name_end = name_raw.iter().position(|&b| b == 0).unwrap_or(16);
            Ok(Packet::Announce(Announce {
                flags,
                mac,
                udp_port: u16le(body, 10),
                fw_version: u16le(body, 12),
                caps: u16le(body, 14),
                name: String::from_utf8_lossy(&name_raw[..name_end]).into_owned(),
                seq,
            }))
        }
        t => Ok(Packet::Other { ptype: t, flags, seq }),
    }
}

pub const CFG_FLAG_REPLY: u8 = 0x01;
/// LINE の flags bit0: この断片でラインが完結する(docs/protocol-v0.md)
pub const LINE_FLAG_LAST_FRAGMENT: u8 = 0x01;
pub const CFG_OP_SET: u8 = 0;
pub const CFG_OP_GET: u8 = 1;

/// 全ボードに向けるワイルドカード宛先MAC(発見用/単一ボードLAN専用)。
pub const WILDCARD_MAC: [u8; 6] = [0xFF; 6];

/// CONFIG(24B): 共通ヘッダ8B + 宛先MAC 6B + 予約2B + target/op/key 4B + value 4B。
/// op: 0=SET(値を書いて現在値を返す), 1=GET(現在値を返す)。
/// target 0 = ボード本体の設定。key は gateware 側と対応:
///   0x0001 音声ソース有効マスク / 0x0010 vbp / 0x0011 hs_offset / 0x0012 pll_divide
pub fn pack_config(
    seq: u16, target: u8, op: u8, key: u16, value: u32, mac: &[u8; 6],
) -> [u8; 24] {
    let mut p = [0u8; 24];
    p[0] = MAGIC;
    p[1] = VERSION;
    p[2] = TYPE_CONFIG;
    p[6..8].copy_from_slice(&seq.to_le_bytes());
    p[8..14].copy_from_slice(mac);
    p[16] = target;
    p[17] = op;
    p[18..20].copy_from_slice(&key.to_le_bytes());
    p[20..24].copy_from_slice(&value.to_le_bytes());
    p
}

/// ビルド元コミットの短縮SHA(読み取り専用)。往復時間の問い合わせにも使う(rtt.rs)
pub const CFG_KEY_BUILD_ID: u16 = 0x0009;
pub const CFG_KEY_VBP: u16 = 0x0010;
pub const CFG_KEY_HS_OFFSET: u16 = 0x0011;
pub const CFG_KEY_PLL_DIVIDE: u16 = 0x0012;
/// インターレース方式。0=なし / 1=1回のVSYNCにフィールドが2枚 /
/// 2=フィールドごとにVSYNC(標準的なインターレース)
pub const CFG_KEY_INTERLACE: u16 = 0x0013;
/// 第2フィールドが始まる row。0 なら vtotal/2 を使う
pub const CFG_KEY_F2_ROW: u16 = 0x0014;
/// フィールドの偶奇を入れ替える(どちらが偶数ラインかは信号から分からない)
pub const CFG_KEY_FIELD_SWAP: u16 = 0x0015;
/// 方式2のフィールド極性の取得元。0=VSYNCの水平位相 / 1=TVP7002のFIDOUT
pub const CFG_KEY_FIELD_SRC: u16 = 0x0016;
/// TVP7002のアナログ映像帯域(レジスタ0x3F)。0=最大(既定) 〜 15=最小(約95MHz)
pub const CFG_KEY_VIDEO_BW: u16 = 0x0017;
/// サンプリング位相 0..31(TVPの04h bit[7:3])。1ドット周期の1/32刻みで、
/// ADCがドットのどこを掴むかを決める。ずれると全画素が一様にぼける。
/// 最適値はモードごとに変わる(遅延は固定[ns]だがこの刻みはドット周期に比例)。
pub const CFG_KEY_PHASE: u16 = 0x001F;
/// 1ラインまるごと送る(非黒範囲の最適化を切る)。0=通常 / 1=全ライン。
///
/// 診断用に入れたが、実用上の回避策にもなっている。全黒行が続いた直後の数行の
/// 範囲判定が壊れて行が欠ける不具合があり、これを1にすると範囲を使わないので
/// 完全に消える。帯域は 1ライン=htotal画素ぶんに増える(31kHzで約555Mbps)。
/// 個体設定(ボード名 / 静的IP)。実体は基板のEUI-48 EEPROMの空き領域。
/// **SETは即座に効き、`IDENT_SAVE` で焼くまでは電源で消える**(試してから決められる)。
pub const CFG_KEY_NET_MODE: u16 = 0x0046;   // bit0=静的IPを使う(0=リンクローカル)
pub const CFG_KEY_STATIC_IP: u16 = 0x0047;  // ネットワークバイト順の整数
/// ボード名16バイトを4語に分けたもの(UTF-8, NUL詰め, 各語リトルエンディアン)。
pub const CFG_KEY_NAME0: u16 = 0x0048;
pub const CFG_KEY_NAME1: u16 = 0x0049;
pub const CFG_KEY_NAME2: u16 = 0x004A;
pub const CFG_KEY_NAME3: u16 = 0x004B;
/// SET 1=EEPROMへ焼く / GET 0=未実行 1=実行中 2=成功 3=失敗
pub const CFG_KEY_IDENT_SAVE: u16 = 0x004C;
/// 0x004C に書く値。LED の欄(0x0097)だけを焼き、名前・IP は EEPROM にある値のまま
/// にする(CAP_LED_IDLE を持つボードだけ。1 はすべて焼く)
pub const IDENT_SAVE_LED_ONLY: u32 = 2;
/// bit0=妥当な設定ページがあった bit2:1=1未設定/2破損/3EEPROM無応答(読専)
pub const CFG_KEY_IDENT_EE: u16 = 0x004D;

pub const CFG_KEY_FULL_LINE: u16 = 0x0030;
/// 送出範囲の固定: 開始画素 / 画素数(0 なら従来の「黒でない範囲」の自動判定)。
/// コンポーネントは色差の無信号が中間値で黒にならず、範囲がライン全体に広がる
/// ので、有効画素とバックポーチの終わりだけを決め打ちで送る。CAP_COMPACT が要る
pub const CFG_KEY_WIN_START: u16 = 0x0038;
pub const CFG_KEY_WIN_LEN: u16 = 0x0039;
/// フレーム間引き。0=毎フレーム / 1=2フレームに1回 / 2=3回に1回…
///
/// 低スペックな受信機で取りこぼす場合の保険。映像(LINE)だけを間引き、音声は
/// 間引かないので、同じ受信キューを共有している音声の取りこぼしも減る。
/// ボード側では push の段階で落とすので、FIFOにも面にも載らない。
pub const CFG_KEY_FRAME_SKIP: u16 = 0x0035;

/// 1行おきに送る(擬似インターレース)。0/1。
///
/// プログレッシブの信号で、フレームごとに偶数ライン・奇数ラインを交互に送る。
/// フレームを間引いても送るフレームの中の瞬間の帯域は減らないので、SXGA の
/// ように1ラインが速い信号(1280x1024@60 で約 1Gbps)は、間引いても送出待ちが
/// 溢れて横縞になる。こちらは瞬間の帯域を半分にする。受信側からは「フレーム単位の
/// 織り込み」(mflags bit0 = 1、スロット = ライン番号)に見え、前のフレームの行と
/// 織り込んで表示する。本物のインターレースでは効かない。gw-v1.8.0 より後のボード
pub const CFG_KEY_LINE_ALT: u16 = 0x006B;
/// 伝送ピクセル形式。1=RGB555(既定) / 3=YC8(生8bit。コンポジット/S-Video用)。
/// YC8にするとボード側で「黒でない範囲」の最適化が自動的に切れ、
/// 1ライン=htotal画素まるごと届く(ブランキングもバーストも中身なので)。
pub const CFG_KEY_PIXFMT: u16 = 0x0036;
/// 取り込む映像の出どころ。0 = TVP(入力1〜3、既定)/ 1 = デジタルRGB(入力4)。
/// 1 のときボードは HSYNC からドットクロックを作り直し、`pll_divide`(0x0012)を
/// 1ラインのドット数、`phase`(0x001F)をドット内の位相(0..31)として使い、
/// RGBI4 で送る(0x0036 は見ない)。caps bit5(CAP_DRGB)が要る
pub const CFG_KEY_VIDEO_SRC: u16 = 0x003A;
/// 非黒判定の閾値(成分の上位5bit と比較, 0..31)。既定0。
/// ★上げると**暗い絵の中身が送出範囲から外れて送られなくなる**。
/// 閾値2で X68000 の32階調の下2段が消えていた(2026-09-03 実測)。
pub const CFG_KEY_BLACK_TH: u16 = 0x0037;
/// インターレースのフィールド極性を入れ替える(0/1)。
///
/// ★X68000 も PC-9801 も 0 で合う(ゲートウェアが上下を「生VSYNC → 行の数え直し」の
///   時間で決める。2026-12-05)。X68000 で 1 が要ったのは gw-v1.7.0 以前と、VSOUT が
///   フレーム単位(reg22h=0x08)のときだけ。経緯は profiles.rs の `REGS_X68000`
pub const CFG_KEY_FIELD_INVERT: u16 = 0x0066;
/// H-PLL制御(TVPレジスタ03h)。VCOレンジ[7:6] + チャージポンプ電流[5:3]。
/// ピクセルクロックとpixels per lineから決まるので、モードごとに計算して送る
pub const CFG_KEY_PLL_CTL: u16 = 0x0019;

// --- 映像ソース(入力方式)の切替に要るキー。profiles.rs の input_regs で使う ---
//
// 値の意味と根拠は host/python/retrocastx/protocol.py と
// gateware/retrocastx_i2c.py のコメントにある。**あちらが正**。

/// TVPのクランプ開始位置(レジスタ05h)[DATACLK]
pub const CFG_KEY_CLAMP_START: u16 = 0x001A;
/// TVPのクランプ幅(レジスタ06h)[DATACLK]
pub const CFG_KEY_CLAMP_WIDTH: u16 = 0x001B;
/// 細ゲイン Blue(レジスタ08h)。Gain = 1 + N/256 で**下げられない**
pub const CFG_KEY_GAIN_B: u16 = 0x001C;
/// 細ゲイン Green(レジスタ09h)
pub const CFG_KEY_GAIN_G: u16 = 0x001D;
/// 細ゲイン Red(レジスタ0Ah)
pub const CFG_KEY_GAIN_R: u16 = 0x001E;
/// TVP同期制御(レジスタ0Eh)。0x52=HSYNC/VSYNCを別線で受ける / 0x5B=HもVもSOGから
pub const CFG_KEY_SYNC_CTL: u16 = 0x0022;
/// 同期処理制御(TVPレジスタ22h)。既定 08h。**bit0 = VS Bypass。**
///
/// 0 だと「同期セパレータの活動が無いときはハーフライン積算器が VSOUT を作る」
/// 条件分岐が働き、VSOUTが**2フィールドに1回**しか出なくなることがある。
/// 1 にすると VSOUT が同期セパレータ直結になり、フィールドごとに出る。
///
/// ★X68000は 0x09(bit0=1)が正しい。2026-09-03 に24kHz 1024x848 で実測:
///
/// ```text
///     0x08 (フレーム単位) 織り込みのずれ 4.84 / 4.95 / 4.59
///     0x09 (フィールド単位)            1.44 / 1.44 / 1.39
/// ```
///
/// フレーム単位だと捕捉側が vtotal/2 = 465 で折り返すが、実際のフィールド長は
/// 半ラインのぶん 465 と 466 で1行違うので、片方が必ず1行ずれる。フィールド単位
/// ならそれぞれのVSYNCで位置が決まるので折り返しが要らない。
/// 注: VSOUTの遅延が reg 11h に依存するようになり reg 35h は無効になるので、
/// 縦位置(vbp)を合わせ直す必要があるかもしれない。
pub const CFG_KEY_SYNC_CTL2: u16 = 0x005B;
/// レジスタ1Ah bit[7:6]=SOG LPF bit[5:4]=クランプLPF。
/// 既定C2hはHDTV向け。15kHz機は 0x12(SOG 2.5MHz + クランプ 0.5MHz)が適正
pub const CFG_KEY_IN_MUX2: u16 = 0x005D;
/// レジスタ10h bit[2:0] bit2=Blue bit1=Green bit0=Red。0=ボトム / 1=ミッドレベル。
/// RGB入力は 0b000 / コンポジットは 0b010(Greenのみミッド=バーストを丸ごと入れる)
pub const CFG_KEY_CLAMP_SEL: u16 = 0x005E;
/// レジスタ1Bh [7:4]=Green [3:0]=Blue、Gain = 0.5 + N/10
pub const CFG_KEY_COARSE_GAIN_GB: u16 = 0x005F;
/// レジスタ1Fh bit[5:0] 粗アナログオフセット Green
pub const CFG_KEY_COARSE_OFF_G: u16 = 0x0065;
/// レジスタ1Ch 粗アナログゲイン Red。**1Bhとビット割りが違う**
/// ([7:4]=Reserved [3:0]=N)。同じ1.2倍でも 1Bh=0x77 / 1Ch=0x07
pub const CFG_KEY_COARSE_GAIN_R: u16 = 0x0067;
/// レジスタ20h bit[5:0] 粗アナログオフセット Red
pub const CFG_KEY_COARSE_OFF_R: u16 = 0x0068;
/// レジスタ10h bit[7:3] SOGスライス閾値(5bit)。**同期をどの高さで切るか。**
///
/// ★S端子で実測(2026-08-15): 既定 0x0B では暗い映像を同期と誤認して垂直検出が
///   壊れ、フィールド極性が判定できずに絵が半ライン上下に震えた。16〜24 が
///   正しい窓で、その中央の 20 にすると垂直間隔が 262/263 に安定する。
pub const CFG_KEY_SOG_THRESH: u16 = 0x0050;

/// レジスタ37h:38h。**TVP自身が数えた1フレームのライン数。**
/// 読み出し専用。SOGスライス閾値を振ったときの合否はこれで見る
/// (15.7kHz系なら 262/263 に収束するのが正しい。閾値が低すぎて暗部を同期と
/// 誤認していると、ここが 1 になったり値が暴れたりする)。
pub const CFG_KEY_LINES_PER_FRAME: u16 = 0x0055;

/// レジスタ38h の生値。読み出し専用。**bit5 = P/I detect(0=インターレース)**。
pub const CFG_KEY_LPF_MSBS: u16 = 0x0057;

/// インターレース判定の内訳(読み出し専用、4bit)。**「織り込まれない」ときに
/// どの材料が 0 なのかを見るためのもの。** 捕捉側の `fld_pos` はこれらで決まる:
///
/// ```text
///   bit0 il_raw       生VSYNCの半ライン位相が交互か
///   bit1 raw_ok       生同期(TTL)が使える状態か
///   bit2 il_detect    TVPのP/I検出(38h bit5 の反転。1=インターレース)
///   bit3 il_frame     TVPのvtotalが2フィールドを覆っているか
/// ```
pub const CFG_KEY_STAT_IL: u16 = 0x002D;
/// 生VSYNC(4線なら複合同期から分離した V)から、取り込みの行 0 までの時間 D
/// [pix クロック]。読み出し専用。インターレースでは2つの値を交互に取る
pub const CFG_KEY_VS_D: u16 = 0x002E;

/// SOGOUTの水平周期[pixクロック]。読み出し専用
pub const CFG_KEY_SOG_HLEN: u16 = 0x0060;

/// 生同期(TTL)の位相をフィールド極性の判定に使わない。0=使う(既定) / 1=使わない。
///
/// ★**生同期を繋がない入力方式(コンポジット/S端子/MSX)では 1 にする。**
///   未接続のシュミットバッファ入力は浮いて自己発振し、捕捉側の `raw_ok` が
///   誤って立つ。すると**存在しない同期の位相**でフィールド極性が決まり、
///   極性が交互にならないので両フィールドが同じスロットに交互に上書きされ、
///   絵が1ライン上下に震える(実機 2026-09-06、コンポジット480i:
///   `il: raw0 rawok1 P/I1 frame0` / `SOG lowmax 773` = SOG側は健全だった)。
///   **1 にして直ることを同日に実機で確認**。震えが消え、有効映像の高さが
///   217/240 → 432 になった(織り込みが成立した)。`rawok` は 1 のままなので、
///   効いたかどうかは `rawok` ではなく織り込みの成立で判断すること。
pub const CFG_KEY_NO_RAW_PHASE: u16 = 0x006A;

/// 1 で「生HSYNC に複合同期が来ている」とみなし、FPGA が V を分離して生VSYNC の
/// 代わりに使う(gw-v1.9.0 以降。古いゲートウェアは黙って捨てる)。
///
/// 入力3で HSYNC に複合同期を受ける機種(アーケード、4線 = reg 0Eh 0x53)用。
/// VSYNC のピンには何も来ないので、生同期からのインターレース判定も上下の決定も
/// 材料が無く、TVP の P/I 検出はこの経路のインターレースを progressive と誤答する
/// (2026-12-06、OUTLAW の MSX2 424。EQ でも XOR でも)。読み戻しは 0x002D の
/// bit6(分離できている)で確かめる。
pub const CFG_KEY_RAW_CSYNC: u16 = 0x006F;

/// TVP の HSOUT 周波数[Hz](sys クロック基準の絶対値)。読み出し専用。
/// ボードが1秒ごとに測り直す。未接続の SOG 入力ではゆっくり漂い、本物の信号では
/// 収束して動かないので、信号の有無の判定に使う(docs/design-notes.md)。
pub const CFG_KEY_FH_TVP: u16 = 0x0058;

/// D-SUB15 の生HSYNC の周波数[Hz]。読み出し専用。TVP を通らない経路を sys
/// ドメインで1秒数えた値なので、TVP の入力MUXに依らず読める。HSYNC を別線で
/// 出さない(CSYNC・SOG の)機種では 0(docs/composite-video-plan.md)。
pub const CFG_KEY_FH_RAW: u16 = 0x002A;

/// デジタルRGB の水平同期の実測[Hz]。読み出し専用(gateware/retrocastx_drgb_capture.py)。
/// TVP を通らないので、どの端子を選んでいても読める。対応していないゲートウェアは 0
pub const CFG_KEY_DRGB_FH: u16 = 0x0070;
/// デジタルRGB の1ラインの sys クロック数(256ライン平均)。読み出し専用
pub const CFG_KEY_DRGB_HLEN: u16 = 0x0073;

/// 同期パルスの幅と位置(タイミングチャート。読み出し専用、古いゲートウェアは 0)。
/// gateware/retrocastx_capture.py の SyncPulseMeter。単位は pix クロック(= dot)。
/// `*_HS_LEN` は [15:0]=Low [31:16]=High の長さ、`*_HS_POS` は [15:0]=立ち下がり
/// [31:16]=立ち上がり の HSOUT からの位置(16bit の符号付き)。測るのは VSOUT から
/// 64 ライン目(垂直区間の等化パルスを避ける)。極性は決めておらず、短い方が同期
/// 入力3: 生HSYNC
pub const CFG_KEY_RAW_HS_LEN: u16 = 0x0080;
pub const CFG_KEY_RAW_HS_POS: u16 = 0x0081;
/// 入力3: 生VSYNC の Low / High の長さ [pix クロック]
pub const CFG_KEY_RAW_VS_LO: u16 = 0x0082;
pub const CFG_KEY_RAW_VS_HI: u16 = 0x0083;
/// 入力1・2: SOGOUT(複合同期のスライサ出力)
pub const CFG_KEY_SOG_HS_LEN: u16 = 0x0084;
pub const CFG_KEY_SOG_HS_POS: u16 = 0x0085;
/// 入力1・2: 垂直のブロードパルスの区間 [pix クロック]
pub const CFG_KEY_SOG_VSW: u16 = 0x0086;
/// 入力4(デジタルRGB): HS / VS のアクティブの長さ [sys クロック]
pub const CFG_KEY_DRGB_HSW: u16 = 0x0087;
pub const CFG_KEY_DRGB_VSW: u16 = 0x0088;

/// 小亀基板のアナログスイッチの選択。0=コンポジット/コンポーネント(既定) / 1=S端子。
///
/// 1本の選択線で Y/CVBS(→Gin1・SOGin1)と C/Pr(→Rin1)が一緒に切り替わる。
/// 電源で 0 に戻るので、映像ソースの `input_regs` に入れて毎回書く。
pub const CFG_KEY_KOKAME_SEL: u16 = 0x0096;

/// 表示遅延の計測(gateware/retrocastx_latency.py)。bit0=計測する(0→1 で集計を
/// クリア)/ bit1=センサーが光ると High
pub const CFG_KEY_PLAT_CTL: u16 = 0x00A0;
/// 読み出し専用。[1:0] 0=停止 1=暗転待ち 2=白待ち 3=計測中 / [4] センサーが光っている /
/// [5] 購読が切れたので止めた
pub const CFG_KEY_PLAT_STATE: u16 = 0x00A1;
/// 読み出し専用。[15:0] 計れた回数 / [31:16] 時間切れ(2秒光らなかった)の回数
pub const CFG_KEY_PLAT_COUNT: u16 = 0x00A2;
/// 読み出し専用。直近 / 最小 / 最大 / 合計 [µs]
pub const CFG_KEY_PLAT_LAST: u16 = 0x00A3;
pub const CFG_KEY_PLAT_MIN: u16 = 0x00A4;
pub const CFG_KEY_PLAT_MAX: u16 = 0x00A5;
pub const CFG_KEY_PLAT_SUM: u16 = 0x00A6;

/// 直近で見た SOGOUT の最長Low期間[pixクロック]。読み出し専用。
///
/// ★**捕捉側の `sog_ok` はこれを使う**(`lowmax > 100 && lowmax < 0x8000`)。
///   飽和(65535)すると SOG からフィールド極性を取る経路が丸ごと落ちて、
///   両フィールドが同じスロットに書かれる。
pub const CFG_KEY_SOG_LOWMAX: u16 = 0x0061;

/// SOGOUTのLow期間を「垂直ブロードパルス」とみなす閾値[pixクロック]。既定400。
///
/// ★**既定は MSX(DATACLK 21.48MHz)で決めた値。** NTSC 8fsc(28.6356MHz)では
///   水平同期 4.7µs ≈ 135クロック / 垂直ブロードパルス 27µs ≈ 776クロックなので、
///   その間に入っていればよい。映像源で幅が違うので実行時に振れる。
pub const CFG_KEY_SOG_VTH: u16 = 0x0064;

/// レジスタ19h [7:6]=SOG [5:4]=R [3:2]=G [1:0]=B、00=_1 / 01=_2 / 10=_3。
/// v0.9.0 は入力ごとに系統が分かれているので**全ビット同じ値**になる:
/// 0x00=S端子/コンポジット(J5) / 0x55=第2入力(aux 2x5) / 0xAA=D-SUB。
/// **入力方式の切替に必須**(手組み機では「SOGだけ_2」= 0x6A が要った)
pub const CFG_KEY_IN_MUX1: u16 = 0x0069;

/// SUBSCRIBE flags bit1: 延長専用。送信元がいまの送り先のときだけ効く(奪わない)。
pub const SUB_FLAG_RENEW: u8 = 0x02;
/// 複数の LINE を1つの UDP に連結してよい(CAP_BUNDLE のボードだけが見る)
pub const SUB_FLAG_BUNDLE: u8 = 0x04;

/// ANNOUNCE の flags。下の2ビットが有効(古いゲートウェアは 0 を返す)。
pub const ANN_FLAG_OWNER_INFO: u8 = 0x01;
/// 映像をどこかへ送っている(購読が生きている)。
pub const ANN_FLAG_STREAMING: u8 = 0x02;
/// その送り先が、この ANNOUNCE の宛先。
pub const ANN_FLAG_YOURS: u8 = 0x04;

/// SUBSCRIBE(16B): 共通ヘッダ8B + 宛先MAC 6B + max_payload 2B。
/// mac で宛先ボードを指名する(WILDCARD_MAC で全ボード)。
/// max_payload は受けられる UDP ペイロードの最大(0 = 標準)。ジャンボフレームを
/// 頼むときだけ `JUMBO_PAYLOAD` を入れる(古いゲートウェアは見ない)
pub fn pack_subscribe(seq: u16, announce_only: bool, mac: &[u8; 6]) -> [u8; 16] {
    pack_subscribe_flags(seq, if announce_only { 1 } else { 0 }, mac, 0)
}

/// 送り先を自分に向ける SUBSCRIBE(奪う)。max_payload は `pack_subscribe` と同じ
pub fn pack_take(seq: u16, mac: &[u8; 6], max_payload: u16, bundle: bool) -> [u8; 16] {
    pack_subscribe_flags(seq, bundle_flag(bundle), mac, max_payload)
}

/// 延長専用の SUBSCRIBE(RENEW)。奪われた後に出しても奪い返さない。
/// ★**max_payload も毎回載せる。** ボードは送り先からの RENEW でも受け直すので、
///   ジャンボの入切は次の延長(約2秒以内)で効く
pub fn pack_renew(seq: u16, mac: &[u8; 6], max_payload: u16, bundle: bool) -> [u8; 16] {
    pack_subscribe_flags(seq, SUB_FLAG_RENEW | bundle_flag(bundle), mac, max_payload)
}

fn bundle_flag(on: bool) -> u8 {
    if on { SUB_FLAG_BUNDLE } else { 0 }
}

fn pack_subscribe_flags(seq: u16, flags: u8, mac: &[u8; 6], max_payload: u16) -> [u8; 16] {
    let mut p = [0u8; 16];
    p[0] = MAGIC;
    p[1] = VERSION;
    p[2] = TYPE_SUBSCRIBE;
    p[3] = flags;
    p[6..8].copy_from_slice(&seq.to_le_bytes());
    p[8..14].copy_from_slice(mac);
    p[14..16].copy_from_slice(&max_payload.to_le_bytes());
    p
}

#[cfg(test)]
pub mod testutil {
    //! Packet builders for tests (mirror of the Python pack_* functions).
    use super::*;

    pub fn pack_line(
        frame: u16, seq: u16, line: u16, offset_px: u16, pixfmt: u8, mode_id: u8,
        timestamp: u32, pixels: &[u8],
    ) -> Vec<u8> {
        // RGBI4 は1バイト2画素なので、バイト数の2倍を画素数とする(奇数画素は渡さない)
        let count_px = if pixfmt == PIXFMT_RGBI4 {
            (pixels.len() * 2) as u16
        } else {
            let bpp = payload_len(pixfmt, 1).unwrap();
            assert_eq!(pixels.len() % bpp, 0);
            (pixels.len() / bpp) as u16
        };
        let mut p = vec![MAGIC, VERSION, TYPE_LINE, 0x01];
        p.extend_from_slice(&frame.to_le_bytes());
        p.extend_from_slice(&seq.to_le_bytes());
        p.extend_from_slice(&line.to_le_bytes());
        p.extend_from_slice(&offset_px.to_le_bytes());
        p.extend_from_slice(&count_px.to_le_bytes());
        p.push(pixfmt);
        p.push(mode_id);
        p.extend_from_slice(&timestamp.to_le_bytes());
        p.extend_from_slice(pixels);
        p
    }

    /// AUDIO(PCM16)。samples は s16le の L,R インターリーブ
    pub fn pack_audio(seq: u16, source: u8, rate_hz: u32, samples: &[u8]) -> Vec<u8> {
        assert_eq!(samples.len() % 4, 0);
        let mut p = vec![MAGIC, VERSION, TYPE_AUDIO, 0];
        p.extend_from_slice(&0u16.to_le_bytes());
        p.extend_from_slice(&seq.to_le_bytes());
        p.push(source);
        p.push(AUDIO_FMT_PCM16);
        p.extend_from_slice(&((samples.len() / 4) as u16).to_le_bytes());
        p.extend_from_slice(&rate_hz.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p.extend_from_slice(samples);
        p
    }

    pub fn pack_mode(m: &Mode, frame: u16, seq: u16) -> Vec<u8> {
        let mut p = vec![MAGIC, VERSION, TYPE_MODE, 0];
        p.extend_from_slice(&frame.to_le_bytes());
        p.extend_from_slice(&seq.to_le_bytes());
        p.push(m.mode_id);
        p.push(m.pixfmt);
        p.extend_from_slice(&m.mflags.to_le_bytes());
        p.extend_from_slice(&m.hactive.to_le_bytes());
        p.extend_from_slice(&m.htotal.to_le_bytes());
        p.extend_from_slice(&m.vactive.to_le_bytes());
        p.extend_from_slice(&m.vtotal.to_le_bytes());
        p.extend_from_slice(&m.dotclk_hz.to_le_bytes());
        p.extend_from_slice(&m.hfreq_mhz_x1000.to_le_bytes());
        p.extend_from_slice(&m.vfreq_mhz_x1000.to_le_bytes());
        if m.sys_clk_hz != 0 {
            p.extend_from_slice(&m.frame_clocks.to_le_bytes());
            p.extend_from_slice(&m.frame_lines.to_le_bytes());
            p.extend_from_slice(&m.frame_vsyncs.to_le_bytes());
            p.extend_from_slice(&m.sys_clk_hz.to_le_bytes());
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscribe_roundtrip_shape() {
        let mac = [0x02, 0x52, 0x43, 0x58, 0x00, 0x01];
        let p = pack_subscribe(7, true, &mac);
        assert_eq!(&p[..4], &[MAGIC, VERSION, TYPE_SUBSCRIBE, 1]);
        assert_eq!(u16le(&p, 6), 7);
        assert_eq!(&p[8..14], &mac);
        // ワイルドカードも parse できる形であること(受信側では自身は判定しないが)
        let w = pack_subscribe(0, false, &WILDCARD_MAC);
        assert_eq!(&w[8..14], &[0xFF; 6]);
        assert_eq!(pack_renew(3, &mac, 0, true)[3], SUB_FLAG_RENEW | SUB_FLAG_BUNDLE);
        assert_eq!(pack_take(3, &mac, 0, true)[3], SUB_FLAG_BUNDLE);
        assert_eq!(pack_renew(3, &mac, 0, false)[3], SUB_FLAG_RENEW);
        // 発見(ANNOUNCE_ONLY)は max_payload を載せない
        assert_eq!(u16le(&p, 14), 0);
        // ジャンボを頼むときは offset 14 に入る(リトルエンディアン)
        assert_eq!(u16le(&pack_take(1, &mac, JUMBO_PAYLOAD, false), 14), JUMBO_PAYLOAD);
        assert_eq!(u16le(&pack_renew(1, &mac, JUMBO_PAYLOAD, false), 14), JUMBO_PAYLOAD);
        assert_eq!(pack_take(1, &mac, 0, false)[3], 0, "take は RENEW でも発見でもない");
    }

    #[test]
    fn parse_line() {
        let pixels = [1u8, 2, 3, 4, 5, 6];
        let d = testutil::pack_line(9, 10, 11, 0, PIXFMT_RGB888, 1, 0xDEADBEEF, &pixels);
        match parse(&d).unwrap() {
            Packet::Line(l) => {
                assert_eq!((l.frame, l.seq, l.line, l.count_px), (9, 10, 11, 2));
                assert_eq!(l.timestamp, 0xDEADBEEF);
                assert_eq!(l.pixels, &pixels);
            }
            _ => panic!("wrong type"),
        }
    }

    #[test]
    fn parse_mode() {
        let m = Mode {
            mode_id: 1, pixfmt: PIXFMT_RGB555, mflags: 0,
            hactive: 512, htotal: 655, vactive: 512, vtotal: 542,
            dotclk_hz: 10_650_300, hfreq_mhz_x1000: 16_260_000,
            vfreq_mhz_x1000: 30_000, frame_clocks: 0, frame_lines: 0, frame_vsyncs: 0,
            sys_clk_hz: 0, seq: 3,
        };
        let d = testutil::pack_mode(&m, 0, 3);
        match parse(&d).unwrap() {
            Packet::Mode(got) => assert_eq!(got, m),
            _ => panic!("wrong type"),
        }
    }

    /// 末尾の組があれば、fH・fV はそこから出す(1秒窓の値は使わない)。
    /// 実機の 31kHz: 45MHz で 1フレーム 811,413 クロック、568 ライン
    #[test]
    fn mode_frame_clocks_override_window_values() {
        let m = Mode {
            mode_id: 1, pixfmt: PIXFMT_RGB555, mflags: 0,
            hactive: 2048, htotal: 1104, vactive: 1136, vtotal: 568,
            // 1秒窓はまだ 15kHz の古い値
            dotclk_hz: 29_083_400, hfreq_mhz_x1000: 15_980_000, vfreq_mhz_x1000: 61_500,
            frame_clocks: 811_413, frame_lines: 568, frame_vsyncs: 1,
            sys_clk_hz: 45_000_000, seq: 3,
        };
        let d = testutil::pack_mode(&m, 0, 3);
        let Packet::Mode(got) = parse(&d).unwrap() else { panic!("wrong type") };
        assert!((got.hfreq_mhz_x1000 as i64 - 31_500_000).abs() < 1_000,
                "fH {}", got.hfreq_mhz_x1000);
        assert!((got.vfreq_mhz_x1000 as i64 - 55_459).abs() < 2, "fV {}", got.vfreq_mhz_x1000);
        assert!((got.dotclk_hz as i64 - 34_776_000).abs() < 2_000, "dotclk {}", got.dotclk_hz);
        // 2回分の合計(実機)でも同じ値になる
        let d = testutil::pack_mode(&Mode { frame_clocks: 1_622_826, frame_lines: 1136,
                                            frame_vsyncs: 2, ..m.clone() }, 0, 3);
        let Packet::Mode(got2) = parse(&d).unwrap() else { panic!("wrong type") };
        assert!((got2.hfreq_mhz_x1000 as i64 - 31_500_000).abs() < 1_000);
        assert!((got2.vfreq_mhz_x1000 as i64 - 55_459).abs() < 2, "fV {}", got2.vfreq_mhz_x1000);
        // 組が 0(VSYNC が来ない)なら1秒窓の値のまま
        let d = testutil::pack_mode(&Mode { frame_clocks: 0, ..m.clone() }, 0, 3);
        let Packet::Mode(got) = parse(&d).unwrap() else { panic!("wrong type") };
        assert_eq!(got.hfreq_mhz_x1000, 15_980_000);
    }
}

#[cfg(test)]
mod bundle_tests {
    use super::*;

    #[test]
    fn splits_concatenated_lines() {
        let mk = |seq, fmt, n: usize| {
            testutil::pack_line(1, seq, seq, 0, fmt, 1, 0, &vec![seq as u8; n])
        };
        let parts = [mk(1, PIXFMT_RGB555, 1024), mk(2, PIXFMT_RGB888, 12), mk(3, PIXFMT_RGBI4, 320),
                     // 全黒の行は中身が空
                     mk(4, PIXFMT_RGB555, 0), mk(5, PIXFMT_CVBS8, 8)];
        let joined = parts.concat();
        let got: Vec<&[u8]> = split(&joined).collect();
        assert_eq!(got, parts.iter().map(|p| &p[..]).collect::<Vec<_>>());
        // 1つだけ・LINE 以外・空・途中で切れたものは、そのまま1つ
        for one in [&parts[0][..], &pack_config(1, 0, 1, 9, 0, &WILDCARD_MAC)[..], &[][..],
                    &parts[0][..100]] {
            assert_eq!(split(one).collect::<Vec<_>>(), [one]);
        }
        // 後ろが壊れていても、前の分は取り出せる
        let cut = &joined[..joined.len() - 1];
        assert_eq!(split(cut).filter(|p| parse(p).is_ok()).count(), 4);
    }
}

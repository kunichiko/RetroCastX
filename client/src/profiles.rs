//! 映像ソースのプロファイルから pll_divide を決める。
//!
//! pll_divide は「1ラインを何サンプルで取るか」= H-PLLの帰還分周比で、
//! 1サンプル=1ドットにするには入力の水平トータル(htotal)に一致させる必要がある。
//!
//! 絵の内容から探す方法(スペクトル占有率、鮮鋭度の山登り)は、絵が真っ黒だったり
//! 細かい模様が無かったりすると当てにならず、実機でも変な値に着地することが多い。
//!
//! こちらは信号だけで決める。レトロPCのドットクロックは水晶を分周した有限個の値
//! しか取らないので、
//!
//! ```text
//!     htotal = f_dot / fH
//! ```
//!
//! の f_dot に候補を入れて「整数になるもの」を選べばよい。fH は pll_divide に
//! 依存しない絶対値で、MODE が持っている(sysドメインで1秒間エッジを数えた値)。
//!
//! 精度: fH の測定誤差は ±1Hz。htotal への影響は htotal/fH で、31.5kHz・
//! htotal 1104 なら ±0.035カウント。整数を選び分けるには十分すぎる。
//!
//! ## 入力方式の切替も持つ
//!
//! 「映像ソース」は配線の方式(RGB / コンポジット / S端子)でもある。TVPの入力MUX・
//! 同期の取り方・クランプ・ゲインが方式ごとに違うので、選んだときに `input_regs` を
//! そのままボードへ書く。**焼き直しは要らない**(全部 CONFIG で済む)。

use crate::protocol as proto;

/// TVP7002のピクセルクロック下限[Hz]。データシートの保証範囲は12〜165MHz で、
/// 下回るとクランプが効かなくなり画面の下ほど色がずれる(実測: 12.02MHz は正常、
/// 11.25MHz から崩れ、9.72MHz では白の青/赤比が上下で0.43違った)。
const TVP_DOTCLK_MIN: f64 = 12.0e6;

/// 機種 `p` を受けるときのサンプリングの下限[Hz]。デジタルRGB は TVP を通らず、
/// FPGA が 45MHz で読んで1ドットに1回拾うので、倍に増やす必要が無い
fn dotclk_min(port: Port) -> f64 {
    if port.uses_tvp() { TVP_DOTCLK_MIN } else { 0.0 }
}

/// サンプリングの上限[Hz]。TVP の端子は取り込みの pix クロック(制約 75MHz、配線後
/// 85MHz 前後。組み込みの機種の最大は 78.75MHz)、デジタルRGB は1ドットに1回は
/// 読めるように FPGA の 45MHz まで
fn dotclk_max(port: Port) -> f64 {
    if port.uses_tvp() { 80.0e6 } else { 45.0e6 }
}

/// 手で入れたドットクロックから決めた取り込みの設定(「同期の調整」の入力欄)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DotClock {
    /// 1ラインのドット数。整数に丸める前
    pub dots: f64,
    /// ボードへ書く値。TVP の下限に合わせて整数倍した後
    pub pll_divide: i32,
    pub oversample: i32,
}

impl DotClock {
    /// いちばん近い整数からのずれ[ドット]
    pub fn residual(&self) -> f64 {
        (self.dots - self.dots.round()).abs()
    }

    /// 整数に乗っているとみなすか。`candidates` に渡している許容と同じ 0.15 ドット
    pub fn fits(&self) -> bool {
        self.residual() <= 0.15
    }
}

/// ドットクロック `f_dot` と実測の fH[Hz] から取り込みの設定を出す。範囲を外れる
/// ときは理由を返す。
///
/// ★**整数から外れていても値は返す。** 資料の無い基板で近い所から探すための欄
///   なので、合っていないことは `fits` で知らせるだけにする
///
/// `p` は選んでいる機種。倍にして取る機種(SYSTEM 24)では、手で入れても同じ倍率にする
pub fn from_dot_clock(port: Port, p: Option<&Profile>, f_dot: f64, fh_hz: f64)
                      -> Result<DotClock, String> {
    let min = p.map_or_else(|| dotclk_min(port), |p| p.dotclk_min());
    if !(fh_hz > 0.0) {
        return Err("水平同期がまだ測れていません".into());
    }
    let max = dotclk_max(port);
    if !(f_dot > 0.0) || f_dot > max {
        return Err(format!("ドットクロックは {:.0}MHz までです", max / 1e6));
    }
    let dots = f_dot / fh_hz;
    let (mut pll, mut over) = (dots.round() as i32, 1);
    while f_dot * (over as f64) < min && pll * 2 <= LINE_BUFFER_W {
        pll *= 2;
        over *= 2;
    }
    if f_dot * (over as f64) < min || pll < PLL_MIN {
        return Err("ドットクロックが低すぎます".into());
    }
    if pll > LINE_BUFFER_W {
        return Err(format!("1ラインが {LINE_BUFFER_W} ドットを超えます"));
    }
    Ok(DotClock { dots, pll_divide: pll, oversample: over })
}

pub const PLL_MIN: i32 = 200;
/// ラインバッファの幅[サンプル](gateware の TvpCapture width)。1ラインが
/// 入り切らないと外接矩形が有効映像の幅を表さなくなるので、実用上限はこちら
/// (gateware の絶対上限 2304 ではない)。
pub const LINE_BUFFER_W: i32 = 2048;

/// 映像ソースを選んだときにボードへ書く TVP のレジスタ設定。
///
/// `host/python/retrocastx/videoin.py` の MODES の移植。**あちらが仕様の正**で、
/// 値の根拠(なぜミッドレベルクランプなのか、なぜ粗ゲインを一緒に下げるのか等)は
/// あちらのコメントと docs/composite-video-plan.md にある。
///
/// ★**どのモードも同じキー集合を書く。** 書かないキーがあると、方式を切り替えた
///   ときに前の方式の値が残る。Python側で実際にやらかしていて(RGB系で pll_divide を
///   省いていて composite → x68k で 1820 が残った)、回帰試験で見つかった。
///   ここでも `all_modes_write_the_same_keys` で担保する。
pub type InputRegs = &'static [(u16, u32, &'static str)];

/// 実機の水晶ひとつと、**その水晶で実在する分周比**。
///
/// 分周比を水晶ごとに持つのが要点。機種の中でも系統によって使える分周比が違い、
/// 共通のリストにすると実在しないドットクロックが候補に混ざる。X68000がまさに
/// そうで、69.552MHz側は /2,3,4,6,8 が全部使われるのに 38.864MHz側は /4,8 しか
/// 無い。共通リストにすると 38.864/2 = 19.432MHz という存在しない値が生まれ、
/// 他機種の fH に誤マッチする余地を作ってしまう。
pub struct Clock {
    pub name: &'static str,
    pub hz: f64,
    pub dividers: &'static [i32],
}

pub struct Profile {
    /// 設定ファイルに書く名前
    pub key: &'static str,
    pub label: &'static str,
    /// この映像ソースを選んだときにボードへ書く TVP レジスタ。
    /// 空なら pll_divide の推定に使うだけで、ボードには何も書かない。
    pub input_regs: InputRegs,
    /// 複合同期(CSYNC)を出す機種か。
    ///
    /// ★**複合同期の機種は、入力2(ミニDIN8)と入力3(D-SUB15)のどちらでも受けられる。**
    ///   入力2 は CSYNC を SOG で、入力3 は HSYNC のピンに来た複合同期を4線で受ける。
    ///   ドットクロック(水晶と分周比)・画面モードの表・管面の既定は機種のものなので、
    ///   端子が違っても同じものを使う。違うのは入力設定(同期の受け方・MUX・細ゲイン)
    ///   だけで、それは端子で決まる(`regs_profile`)。
    ///   HSYNC と VSYNC を別々に出す機種は、入力2 に VSYNC の入力が無いので `port` だけ。
    ///   利用者向けの説明は docs/rgb-input-guide.md
    pub csync: bool,
    /// 「自動」(プロファイル未選択)のときの候補に入れるか。
    ///
    /// コンポジット/S端子を入れてはいけない。8fsc(28.636MHz)は fH 31.5kHz でも
    /// htotal 909.1 という「それらしい」候補を出すので、RGB機の自動選択を横取りする。
    pub auto_pick: bool,
    /// 実機の水晶と分周比。モードごとのドットクロックを列挙するより漏れにくい。
    ///
    /// **ここが「簡易スキャン」の探索空間そのもの**でもある。fH と突き合わせて
    /// 整数の htotal になる組だけが候補になるので、機種を足すときはこの表だけを
    /// 正確に書けば、探索側は何も変えなくてよい。
    pub oscillators: &'static [Clock],
    /// htotal の粒度。X68000のCRTCは水平トータルを8ドット単位で持つので、
    /// 正解は必ず8の倍数になる。この制約が候補をさらに絞る
    pub htotal_multiple: i32,
    /// 実機で裏を取れているか。**自動選択の順位付けに使う。**
    ///
    /// 水晶が違っても fH ひとつからは同じくらいよく合う候補が出ることがある。
    /// 実際 MSX の fH 15.699kHz に対し、未検証の pc98(21.0525MHz)が
    /// htotal 1341(相対誤差 6.7e-6)で、正解の msx(342、相対誤差 4.8e-5)より
    /// 良く見えてしまう。残差の閾値を通っている時点でどちらも「信号を説明できる」
    /// ので、そこから先は推測の水晶より実測済みの水晶を優先する。
    pub verified: bool,
    /// 3チャンネルが R/G/B ではなく **Pr/Y/Pb**(コンポーネント)で来るか。
    ///
    /// TVP7002 の色空間変換は RGB→YCbCr の向きしか無いので、ボードは
    /// 赤ch=Pr / 緑ch=Y / 青ch=Pb を RGB888 の枠でそのまま送り、Viewer が
    /// RGB に直す(`assembler` の `ycbcr`)。
    pub ycbcr: bool,
    /// デジタルRGB の色の方式の既定(`palette.rs`)。Viewer で選び直せる。
    /// TVP を通る機種では意味が無い
    pub palette: crate::palette::Palette,
    /// どの端子に繋ぐ機種か。パネルでは端子を選んでから、その端子の機種を選ぶ。
    /// 複合同期の機種(`csync`)はもう一方の RGB 端子でも選べる(`on_port`)。
    /// ここに書くのは本来の端子で、管面と PLL を覚えるキーもこの端子では機種のキーのまま
    /// (`geo_key`)
    pub port: Port,
    /// 周波数帯ごとの管面と PLL の初期値。ユーザーが一度も合わせていない
    /// (機種 × 周波数帯)の組で使う。
    ///
    /// ★**ここを埋めるのが「正式採用」。** 買った人が合わせた値をプロファイルの
    ///   ファイル(`userprof`)で送ってもらい、裏が取れたらここへ写す。書き出した
    ///   ファイルの末尾に、ここへそのまま貼れる形を添えてある。
    pub presets: &'static [Preset],
    /// この機種の画面モード(機種のページの一覧に出すもの)。
    ///
    /// 一覧の1行は「帯域 × 垂直周波数」(`KnownMode::mon_key`)。信号から区別できない
    /// モード(X68000 の 768x512 と 512x512 は同じ 31kHz・55Hz)は同じ行にまとまる
    pub modes: &'static [KnownMode],
}

/// 機種の既知の画面モード1つ。
#[derive(Clone, Copy, Debug)]
pub struct KnownMode {
    /// 表示名(解像度など)
    pub name: &'static str,
    /// 水平周波数[kHz]
    pub fh_khz: f64,
    /// VSYNC の周波数[Hz](インターレースはフィールドの値)
    pub fv_hz: f64,
    /// 実機または一次資料で確かめてあるか
    pub verified: bool,
    /// 規格で決まっている (htotal, vtotal)。VESA など、タイミング表のあるモードだけ。
    ///
    /// ★**ドットクロックがずれた機器でも htotal を当てるため。** 水晶表からの推定は
    ///   fH が整数の htotal に ±0.15 カウントで乗ることを前提にしているが、Mac の
    ///   USB-C ハブの VGA 出力は 1024x768@60 を 64.8MHz(公称 65MHz の -0.3%)で
    ///   出していて、推定が外れて 50MHz の 1037 を採っていた(2026-12-05)。
    ///   ライン数はクロックがずれても変わらない整数なので、vtotal が一致して fH が
    ///   公称の ±0.5%(VESA のドットクロック許容)以内なら、表の htotal を使う
    ///   (`table_match`)
    pub timing: Option<(u32, u32)>,
}

impl KnownMode {
    /// 管面を覚えるキー。コンポジット/S端子(NTSC の窓)は `MON_KEY_NTSC`
    pub fn mon_key(&self, p: &Profile) -> u32 {
        if p.port == Port::Video && !p.ycbcr {
            crate::geometry::MON_KEY_NTSC
        } else {
            self.pll_key()
        }
    }

    /// PLL を覚えるキー(帯域 × 垂直周波数)
    pub fn pll_key(&self) -> u32 {
        crate::geometry::band_fv_key(crate::geometry::band_of(self.fh_khz as f32),
                                     self.fv_hz.round() as u32)
    }
}

const fn km(name: &'static str, fh_khz: f64, fv_hz: f64, verified: bool) -> KnownMode {
    KnownMode { name, fh_khz, fv_hz, verified, timing: None }
}

/// タイミング表のあるモードで、実機で確かめていないもの
const fn kmtu(name: &'static str, fh_khz: f64, fv_hz: f64, htotal: u32, vtotal: u32)
              -> KnownMode {
    KnownMode { name, fh_khz, fv_hz, verified: false, timing: Some((htotal, vtotal)) }
}

/// タイミング表のあるモード(`KnownMode::timing`)
const fn kmt(name: &'static str, fh_khz: f64, fv_hz: f64, htotal: u32, vtotal: u32)
             -> KnownMode {
    KnownMode { name, fh_khz, fv_hz, verified: true, timing: Some((htotal, vtotal)) }
}

/// 機種ごとの初期値の1帯域分。値の意味は設定ファイルの `mon` / `bandpll` と同じ。
#[derive(Clone, Copy, Debug)]
pub struct Preset {
    /// 周波数帯[kHz](15/24/31…)。コンポジット/S端子の管面は `MON_KEY_NTSC`
    pub band: u32,
    /// 垂直周波数[Hz](整数に丸めたもの)。None は帯域全体の値。
    /// 同じ帯域で垂直周波数ごとに違う値が要るとき(31kHz の 55Hz と 60Hz など)に使う。
    /// 引くときは垂直周波数付きが先(`geometry::band_fv_key`)
    pub fv: Option<u32>,
    /// 管面 [H幅, H位置, V幅, V位置]
    pub mon: Option<[f32; 4]>,
    /// [pll_divide, 位相]
    pub pll: Option<[u32; 2]>,
}

/// ボードの映像入力端子。
///
/// ★**端子と機種を分けて持つ。** 端子は「どの穴にケーブルが挿さっているか」で、
///   機種(プロファイル)は「その先に何が繋がっているか」。X68000 / PC-9801 /
///   FM-TOWNS はどれも同じ D-SUB15 に挿すので、端子だけでは機種が決まらない。
///   逆に機種だけを選ばせると、同じ機種を2台繋いだときに区別できず、どの穴の
///   絵を見ているのかも画面から分からなくなる。
///
/// TVP の系統との対応は `MUX_ALL*` のコメント。デジタルRGB は TVP を通らず
/// FPGA に直結している(`gateware/retrocastx_drgb.py`)。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Port {
    /// 入力1: コンポジット / S端子 / コンポーネント(小亀基板、TVP 1番系統)
    Video,
    /// 入力2: アナログRGB 21ピン(ミニDIN8、TVP 2番系統)
    Rgb21,
    /// 入力3: アナログRGB 15ピン(D-SUB15、TVP 3番系統)
    Rgb15,
    /// 入力4: デジタルRGB(TTL RGBI + HS/VS、FPGA 直結)
    Digital,
}

impl Port {
    pub const ALL: [Port; 4] = [Port::Video, Port::Rgb21, Port::Rgb15, Port::Digital];

    /// パネルの表記の番号(入力1〜4)
    pub fn number(self) -> u32 {
        self as u32 + 1
    }

    /// 端子の呼び名
    pub fn jack(self) -> &'static str {
        match self {
            Port::Video => "ビデオ",
            Port::Rgb21 => "RGB 21ピン",
            Port::Rgb15 => "RGB 15ピン",
            Port::Digital => "デジタルRGB",
        }
    }

    /// 設定ファイルに書く名前
    pub fn key(self) -> &'static str {
        match self {
            Port::Video => "video",
            Port::Rgb21 => "rgb21",
            Port::Rgb15 => "rgb15",
            Port::Digital => "digital",
        }
    }

    pub fn from_key(k: &str) -> Option<Port> {
        Port::ALL.into_iter().find(|p| p.key() == k)
    }

    /// 「汎用」(機種を決めずに広く探す)を選べるか。
    ///
    /// ビデオ端子の3つは機種ではなく信号の方式なので、汎用に当たるものが無い。
    pub fn has_generic(self) -> bool {
        self != Port::Video
    }

    /// この端子と組になる音声の系統(source: 0=15ピン / 1=21ピン / 2=S/PDIF / 3=RCA)。
    ///
    /// ★**v1.0 基板はアナログ音声の ADC を映像の系統ごとに持っている。**
    ///   D-SUB15 のピン10/11 → U13、ミニDIN8 → U14、小亀基板の RCA → U17。
    ///   だから**映像が来るコネクタの音声**がそのまま組になり、機種には依らない。
    ///   デジタルRGB の端子(J6)には音声の線が無いので、レトロPC の音声が
    ///   出ていることの多い RCA にする。S/PDIF はどの端子とも組にならない。
    ///
    ///   これは**既定であって固定ではない**。音声ページの表で端子ごとに変えられる。
    pub fn audio_src(self) -> u8 {
        match self {
            Port::Video => 3,
            Port::Rgb21 => 1,
            Port::Rgb15 => 0,
            Port::Digital => 3,
        }
    }

    /// TVP を通るか(入力設定を書くか)。デジタルRGB は FPGA 直結なので書かない
    pub fn uses_tvp(self) -> bool {
        self != Port::Digital
    }

    /// 機種を選んでいないとき(汎用)に入力設定を借りるプロファイル。
    ///
    /// 入力設定のうち端子で決まる部分(入力MUX・同期の取り方・クランプ・ゲイン)は
    /// 同じ端子の機種なら共通なので、代表の機種のものを書く。pll_divide の起点も
    /// 一緒に入るが、簡易スキャンが詰めるので問題にならない。
    pub fn base_profile(self) -> Option<&'static Profile> {
        match self {
            Port::Video => by_key("composite"),
            Port::Rgb21 => by_key("msx"),
            Port::Rgb15 => by_key("x68000"),
            Port::Digital => None,
        }
    }

    /// 初めてこの端子を選んだときの機種。汎用があれば汎用、無ければ先頭の機種
    pub fn default_profile(self) -> &'static str {
        if self.has_generic() {
            ""
        } else {
            self.profiles().next().map_or("", |p| p.key)
        }
    }

    /// この端子の機種(組み込みのもの)。並びは PROFILES の順
    pub fn profiles(self) -> impl Iterator<Item = &'static Profile> {
        PROFILES.iter().filter(move |p| p.on_port(self))
    }

    /// 複合同期の機種を、本来の端子でない側で受けるときに入力設定を借りるプロファイル。
    /// 入力2 は SOG で CSYNC を受ける(MSX)、入力3 は HSYNC のピンで4線(アーケード)
    fn csync_profile(self) -> Option<&'static Profile> {
        match self {
            Port::Rgb21 => by_key("msx"),
            Port::Rgb15 => by_key("arcade_csync"),
            Port::Video | Port::Digital => None,
        }
    }
}

impl Profile {
    /// 時計回りの四半回転数。従来の汎用設定では映像モードごとの回転を使う。
    pub fn default_rotation(&self) -> Option<u32> {
        match self.key {
            "arcade_truxton2" | "arcade_mahoudai" | "arcade_invaders" => Some(3),
            key if is_arcade(key) && key != ARCADE => Some(0),
            _ => None,
        }
    }

    /// サンプリングの下限[Hz]。これを満たすまで pll_divide を整数倍にする。
    ///
    /// ★**SYSTEM 24 は 16MHz ちょうど(656)では取らず、2倍の 1312 にする。** TVP の黒の
    ///   基準(クランプ)の窓はサンプル数で決まるので、遅いクロックほど後ろへずれる。
    ///   既定の start 0x32 / width 0x20 は、実測では同期の立ち下がりから 82〜114
    ///   サンプルに来る(CLAMP_START 200 のコメント)。656 だと 5.1〜7.1µs で、映像の頭
    ///   4.3µs(MAME の segas24.cpp の「+69」ドットを同期からの位置と読んだ推定)に
    ///   掛かり、ラインの頭が薄暗くなる。1312 なら 2.6〜3.6µs で手前に収まる
    fn dotclk_min(&self) -> f64 {
        match self.key {
            "arcade_system24" => 24.0e6,
            _ => dotclk_min(self.port),
        }
    }

    /// 端子 `port` の機種の一覧に出すか。本来の端子に加えて、複合同期の機種は
    /// もう一方の RGB 端子でも選べる(`csync`)
    pub fn on_port(&self, port: Port) -> bool {
        let rgb = |p: Port| matches!(p, Port::Rgb21 | Port::Rgb15);
        self.port == port || (self.csync && rgb(port) && rgb(self.port))
    }
}

/// 端子 `port` で機種 `p`(None は汎用)を受けるときに、入力設定(`input_regs`)を
/// ボードへ書くプロファイル。TVP を通らない端子は None。
///
/// ★**入力設定は端子で決まる。** MUX・同期の受け方・細ゲインは端子(TVP の系統)の
///   ものなので、本来の端子の機種は自分の設定を、そうでなければ端子の代表を使う。
///   複合同期の機種をもう一方の端子で受けるときは、その端子の複合同期の受け方
///   (入力2 = SOG、入力3 = 4線)にする。入力3 の代表(X68000)は HSYNC/VSYNC を
///   別々に受ける5線なので、複合同期の機種には使えない
pub fn regs_profile(port: Port, p: Option<&'static Profile>) -> Option<&'static Profile> {
    if !port.uses_tvp() {
        return None;
    }
    match p {
        Some(p) if p.port == port && !p.input_regs.is_empty() => Some(p),
        Some(p) if p.port != port && p.csync => port.csync_profile(),
        _ => port.base_profile(),
    }
}

/// 管面と PLL を覚える単位の名前(機種 × 周波数帯 の「機種」の側)。
///
/// 機種を選んでいれば機種のキー、汎用なら端子ごとに分ける。汎用どうしでも、
/// 21ピンに繋いだアーケード基板と 15ピンに繋いだ不明な機種は別物なので。
///
/// 複合同期の機種を本来の端子でない側で受けるときは `x1-rgb21` のように端子を足す。
/// 入力2 の SOG と入力3 の HSYNC では TVP の HSOUT までの遅れが違い、横位置が
/// 揃わないので、同じ機種でも端子ごとに合わせ直せるようにする。本来の端子では
/// 機種のキーのままなので、これまでに覚えた値はそのまま使える
pub fn geo_key(port: Port, profile: &str) -> String {
    if profile.is_empty() {
        format!("auto-{}", port.key())
    } else if by_key(profile).is_some_and(|p| p.port != port) {
        format!("{profile}-{}", port.key())
    } else {
        profile.to_string()
    }
}

pub const ARCADE: &str = "arcade_csync";
pub const GAIN_KEYS: [u16; 5] = [
    proto::CFG_KEY_COARSE_GAIN_R, proto::CFG_KEY_COARSE_GAIN_GB,
    proto::CFG_KEY_GAIN_R, proto::CFG_KEY_GAIN_G, proto::CFG_KEY_GAIN_B,
];

/// 組み込みのアーケードも、端子の代表機種のゲインとは独立して覚える。
pub fn arcade_gain_owner(port: Port, profile: &str) -> String {
    format!("{profile}/{}", port.key())
}

/// `geo_key` から組み込みの機種を引く(既定の管面を引くのに使う)。端子を足した
/// キー(`x1-rgb21`)も、元の機種の既定を使う
pub fn by_geo_key(geo: &str) -> Option<&'static Profile> {
    by_key(geo).or_else(|| {
        let (key, port) = geo.rsplit_once('-')?;
        let port = Port::from_key(port)?;
        by_key(key).filter(|p| p.port != port && p.on_port(port))
    })
}

/// 統合した機種の古いキー(設定ファイルの移行用)。返すのは (新しいキー, 端子)。
///
/// `msx15` は入力3 で受ける MSX として別の機種にしていたが、`csync` で入力2 の
/// `msx` を両方の端子で選べるようにしたので1つにした。入力3 で覚えた管面と PLL は
/// `geo_key(Rgb15, "msx")` = `msx-rgb15` へ移す
pub fn migrate_key(key: &str) -> Option<(&'static str, Port)> {
    match key {
        "msx15" => Some(("msx", Port::Rgb15)),
        _ => None,
    }
}

/// 端子 `port` に信号が来ているとき、fH から機種を推定する。
///
/// `best_over_all` と同じ順位付けを、**その端子の機種の中だけ**でやる。端子が
/// 分かっていれば候補は1〜4個に減り、別の端子の機種(31.5kHz の X68000 と
/// コンポジットの 8fsc など)に横取りされることもない。勝手には切り替えず、
/// パネルで「〜のようです」と提案するのに使う。
///
/// ★**`best()` の許容では緩すぎる。** 残差 0.15カウントは htotal 341 なら相対
///   4.4e-4 で、MSX の水晶(21.477MHz/2)が 31.5kHz を htotal 341 として「説明」
///   してしまう。人に「〜のようです」と言う以上、水晶が本当に合っているものだけに
///   絞る。正しい水晶の相対誤差は実測 3〜5e-5、違う水晶は 1.6e-4 以上
///   (`Candidate::rel_err`)なので、その間で切る。
///
/// デジタルRGB は PC-6001mkIISR / PC-8801 / CGA が同じ 14.318MHz で、fH も近いので
/// クロックからは区別できない。2つ以上の機種が当たるときは答えない。
pub fn estimate(port: Port, fh_hz: f64) -> Option<(&'static Profile, Candidate)> {
    const MAX_REL_ERR: f64 = 1e-4;
    if port == Port::Digital {
        let mut hits = port.profiles()
            .filter(|p| p.has_mode_near(fh_hz))
            .filter_map(|p| best(p, fh_hz).map(|c| (p, c)))
            .filter(|(_, c)| c.rel_err() <= MAX_REL_ERR);
        let first = hits.next()?;
        return hits.next().is_none().then_some(first);
    }
    let mut ranked: Vec<(&'static Profile, Candidate)> = port
        .profiles()
        .filter(|p| p.auto_pick && p.has_mode_near(fh_hz))
        .filter_map(|p| best(p, fh_hz).map(|c| (p, c)))
        .filter(|(_, c)| c.rel_err() <= MAX_REL_ERR)
        .collect();
    ranked.sort_by(|a, b| {
        b.1.multiple_ok
            .cmp(&a.1.multiple_ok)
            .then(b.0.verified.cmp(&a.0.verified))
            .then(a.1.rel_err().partial_cmp(&b.1.rel_err()).unwrap())
    });
    ranked.into_iter().next()
}

/// 入力MUX(19h)。[7:6]=SOG [5:4]=R [3:2]=G [1:0]=B、各 00=_1 / 01=_2 / 10=_3
///
/// ★**v0.9.0 で系統の割り当てが手組み機から変わっている。**
///   手組み機では S端子/コンポジット/MSX の映像をすべて3番系統(D-SUB)に
///   仮配線して同期だけ振り分けていたが、v0.9.0 は入力ごとに系統が分かれた
///   (main.ato で確認):
///
///     1番系統 … S端子/コンポジット(J5 2x4ヘッダ)
///                 svideo.y -> gin_1 / svideo.c -> rin_1
///                 Y から分岐した同期 -> sogin_1
///                 ※コンポジットは Y ピンに CVBS を入れる(同期も同じ1本)
///     2番系統 … 汎用の第2入力(aux 2x5ヘッダ。MSXや2台目のX68000)
///                 aux.r/g/b -> rin_2/gin_2/bin_2
///                 aux.csync -> 75Ω終端 -> 1/2分圧 -> sogin_2
///     3番系統 … D-SUB(X68000)  vin_r/g/b -> rin_3/gin_3/bin_3, sogin_3
///
///   v1.0 も系統は同じで、コネクタだけが 1番=小亀基板(FFC J15)、
///   2番=ミニDIN8(J13)に変わった。音声の ADC もこの系統ごとに分かれている
///   (`Port::audio_src` 参照)。
const MUX_ALL3: u32 = 0xAA; // SOG/R/G/B すべて _3 … D-SUB(X68000)
const MUX_ALL2: u32 = 0x55; // SOG/R/G/B すべて _2 … 2x5ヘッダ(MSX/2台目)
const MUX_ALL1: u32 = 0x00; // SOG/R/G/B すべて _1 … S端子/コンポジット(J5)
/// 同期制御(0Eh)
const SYNC_5WIRE: u32 = 0x52; // HSYNC/VSYNC を別線で受ける(X68000)
const SYNC_SOG: u32 = 0x5B; // H も V も SOG から取る(MSXのCSYNC / コンポジット)
/// HSYNC ピンに来た TTL の複合同期から、V を TVP の同期セパレータで分離する
/// (アーケード基板の HSYNC XOR VSYNC など)
const SYNC_4WIRE: u32 = 0x53;

// 入力3の汎用・PC-9801等が5線の設定を借りる場合は従来の倍率を使う。
const RGB15_DEFAULT_GAINS: InputRegs = &[
    (proto::CFG_KEY_COARSE_GAIN_GB, 0x77, "G/B粗ゲイン1.2倍"),
    (proto::CFG_KEY_COARSE_GAIN_R, 0x07, "R粗ゲイン1.2倍"),
    (proto::CFG_KEY_GAIN_B, 57, "青ファインゲイン"),
    (proto::CFG_KEY_GAIN_G, 61, "緑ファインゲイン"),
    (proto::CFG_KEY_GAIN_R, 64, "赤ファインゲイン"),
];

// 入力2の汎用・他機種がMSXの同期設定を借りる場合は従来の倍率を使う。
const RGB21_DEFAULT_GAINS: InputRegs = &[
    (proto::CFG_KEY_COARSE_GAIN_GB, 0x77, "G/B粗ゲイン1.2倍"),
    (proto::CFG_KEY_COARSE_GAIN_R, 0x07, "R粗ゲイン1.2倍"),
    (proto::CFG_KEY_GAIN_B, 35, "青ファインゲイン"),
    (proto::CFG_KEY_GAIN_G, 33, "緑ファインゲイン"),
    (proto::CFG_KEY_GAIN_R, 39, "赤ファインゲイン"),
];

pub fn input_defaults(regs: &Profile, machine: Option<&Profile>) -> impl Iterator<Item = (u16, u32)> {
    let generic = match (regs.key, machine.map(|p| p.key)) {
        ("x68000", Some("x68000")) | ("msx", Some("msx")) => None,
        ("x68000", _) => Some(RGB15_DEFAULT_GAINS),
        ("msx", _) => Some(RGB21_DEFAULT_GAINS),
        _ => None,
    };
    regs.input_regs.iter().map(move |&(key, value, _)| {
        if let Some(gains) = generic {
            if let Some(&(_, gain, _)) = gains.iter().find(|r| r.0 == key) {
                return (key, gain);
            }
        }
        (key, value)
    })
}

/// X68000 RGB: Rin3/Gin3/Bin3 + HSYNC_A/VSYNC_A
const REGS_X68000: InputRegs = &[
    (proto::CFG_KEY_IN_MUX1, MUX_ALL3, "SOG/R/G/B すべて _3(SOGは使わない)"),
    (proto::CFG_KEY_SYNC_CTL, SYNC_5WIRE, "HSYNC/VSYNCを別線で受ける"),
    (proto::CFG_KEY_IN_MUX2, 0x12, "HSYNC_A/VSYNC_A を選択"),
    (proto::CFG_KEY_SOG_THRESH, 0x0B, "SOGは使わないので既定"),
    // 31kHz(768x512)の起点。この後は下の「→ 適用」ボタンと自動調整が詰める
    (proto::CFG_KEY_PLL_DIVIDE, 1104, "起点=31kHzのhtotal(この後で詰める)"),
    (proto::CFG_KEY_PLL_CTL, 0x18, "ICP = 40×75/1104 = 2.7 → 3"),
    (proto::CFG_KEY_CLAMP_SEL, 0b000, "R/G/B全てボトムレベルクランプ"),
    (proto::CFG_KEY_COARSE_GAIN_GB, 0x88, "G/B粗ゲイン1.3倍"),
    (proto::CFG_KEY_COARSE_GAIN_R, 0x08, "R粗ゲイン1.3倍"),
    (proto::CFG_KEY_COARSE_OFF_G, 0x10, "G粗オフセット既定(+64コード)"),
    (proto::CFG_KEY_COARSE_OFF_R, 0x10, "R粗オフセット既定(+64コード)"),
    (proto::CFG_KEY_CLAMP_START, 0x32, "クランプ開始(既定)"),
    (proto::CFG_KEY_CLAMP_WIDTH, 0x20, "クランプ幅(既定)"),
    // ★**細ゲインは基板ごとに測り直すこと。** アナログ3経路のばらつきを
    //   埋める値なので、基板が変われば正解が変わる。
    //
    //   2026-09-02 に v0.9.0 実機で再校正した。旧値(手組み試作機で測ったもの)は
    //   B=35 / G=33 / R=39 で、白ベタで **G だけが1コード低かった**
    //   (R=231 B=231 に対し G=222。RGB555 の隣接コードそのもので比は 0.961。
    //   量子化ステップ 1/28 = 3.6% がそのまま見えるので、1コードのずれが目に付く)。
    //
    //   校正手順: 白ベタの**内側だけ**(3ch>120 かつ左右の隣も同条件。縁の
    //   立ち上がり途中を除く)の中央値を見ながら、各chのゲインを振って
    //   「コード231(5bit 28)に載る範囲」の両端を出し、**中央を採る**。
    //   端に置くと温度ドリフトで1コード揺れる。実測したプラトー:
    //
    //       R: 39〜47 → 43     G: 35〜43 → 39     B: 31〜39 → 35
    //
    //   きれいに4ずつずれている(Rが最も弱くBが最も強い)。旧値では
    //   G=33 がプラトーの1つ下、R=39 が下端ぎりぎりだった。
    //   採用値で R=G=B=231 が5回連続で再現した。
    //
    //   ★測り方を途中で変えないこと。マスクの定義やツール(Viewerの
    //     クロップ済みダンプ / host側の全幅バッファ)を混ぜると、同じゲインで
    //     違う値が出て切り分けが壊れる(実際に一度混乱した)。
    //
    //   緑が落ちるのは、D-SUB の3chの中で緑だけが SOGIN_3 への結合コンデンサという
    //   追加の負荷を持つためと考えられる(Sync-on-Green 対応の分岐)。
    //   設計上の想定内で、それを埋めるのがこのレジスタ。
    //   ★2026-09-03: ohnakaさんの目視で **R=64 / G=61 / B=57 の方が鮮やか**
    //     とのことで既定にし、**実測でも裏づけが取れた**
    //     (x68k_calib のグレースケールを pll_divide=736 の1サンプル=1ドットで測定):
    //
    //       ゲイン      白             取り込めた段  欠けている5bit値
    //       39/33/35   239 (5bit 29)   28個         1, 2, 30, 31
    //       64/61/57   255 (5bit 31)   30個         1, 2
    //
    //     白が255なのは潰れているのではなく最上位の階調に到達したということ。
    //     飽和しているなら 30 と 31 が merge して段が減るはずだが、逆に2段増えた。
    //     残る問題は下端(5bit の 1,2 が落ちる)で、これはオフセット/クランプ側。
    // 2026-12-15 入力3のX68000、512×512の静止画をRGB888で測定。
    // 粗8で明部を分離し、5bit階調の中央と暗部の安定性を優先。
    // 白の中央値はRGB(253,252,253)、その1段下は(245,244,245)。
    (proto::CFG_KEY_GAIN_B, 34, "青ファインゲイン(×1.133)"),
    (proto::CFG_KEY_GAIN_G, 34, "緑ファインゲイン(×1.133)"),
    (proto::CFG_KEY_GAIN_R, 36, "赤ファインゲイン(×1.141)"),
    (proto::CFG_KEY_PIXFMT, proto::PIXFMT_RGB555 as u32, "伝送はRGB555"),
    // インターレースのフィールド極性は反転しない(ゲートウェアが測って決める)。
    //
    // ★以前は **1(反転)** にしていた。2026-09-03 に24kHz 1024x848 で実測して
    //   織り込みのずれが 0=17.5 / 1=0.68 だったため。だが原因は機種の性質ではなく、
    //   ゲートウェアが上下を生HSYNC 基準の位相で決めていて、TVP の HSOUT の遅れが
    //   抜けていたこと。X68000 は生VSYNC が生HSYNC の直後に来るので、その遅れで
    //   上下が入れ替わっていた。PC-9801 ハイレゾ相当では逆に 0 が正しかった
    //   (2026-12-05)。いまのゲートウェアは「生VSYNC → 行の数え直し」の時間で
    //   決めるので、どちらも 0 で合う(retrocastx_capture.py の d_ph)。
    //   ★gw-v1.7.0 以前(D の判定が無い版)と組むと X68000 で逆になる。
    //   VSOUT がフレームに1回のモード(sync22h=0x08)も従来の判定のままなので逆になる
    (proto::CFG_KEY_FIELD_INVERT, 0, "フィールド極性は反転しない(ゲートウェアが測る)"),
    // ★VSOUTをフィールドごとに出させる。既定0x08だとハーフライン積算器が
    //   2フィールドに1回しかVを出さず、捕捉側が vtotal/2 で折り返す羽目になる。
    //   折り返し点は固定なのに実フィールド長は465/466で1行違うので、片方が必ずずれる。
    //   実測(24kHz 1024x848)の織り込みのずれ: 0x08 → 4.6〜5.0 / 0x09 → 1.39〜1.44
    (proto::CFG_KEY_SYNC_CTL2, 0x09, "★VSOUTを同期セパレータ直結(フィールドごと)"),
    (proto::CFG_KEY_NO_RAW_PHASE, 0, "生同期(HSYNC_A/VSYNC_A)が実際に来るので使う"),
    (proto::CFG_KEY_RAW_CSYNC, 0, "生HSYNC に複合同期は来ない(V を分離しない)"),
    (proto::CFG_KEY_SOG_VTH, 400, "垂直ブロードパルスの検出閾値(既定。8fscで776、MSXで579)"),
    (proto::CFG_KEY_KOKAME_SEL, 0, "小亀基板は使わない(既定のコンポジット側に戻す)"),
];

/// アーケード基板: Rin3/Gin3/Bin3 + HSYNC_A に TTL の複合同期(VSYNC は繋がない)
///
/// X68000 と同じ D-SUB15 の系統で、違うのは同期の取り方だけ。
/// 基板は「HS/VS を別線」と「HSYNC に複合同期」の両方を受けられる配線になっている
/// (`hardware/adc-frontend/main.ato` の TTL同期入力。VSYNC 側はプルアップで、
/// 繋がなくても浮かない)。
///
/// ★**5線(0x52)のままだと V が取れない。** TVP は V を VSYNC_A ピンから取ろうと
///   するが、そこには何も来ていないので、VSOUT が出ず垂直周波数が 0Hz になる。
///   絵は横方向だけ同期して流れる。2026-12-05 に Mappy 基板相当の信号
///   (HSYNC XOR VSYNC、16.000kHz / 60.60Hz)で確認し、0x53 で V が 60.604Hz・
///   264 ラインで取れて絵も正しく出た。
///
///   XOR の複合同期は垂直同期の区間で H のエッジ位置が裏返るが、そこはコースト
///   (12h/13h = 3/3、ゲートウェアの既定)で H-PLL を止めてやり過ごす。
const REGS_ARCADE_CSYNC: InputRegs = &[
    (proto::CFG_KEY_IN_MUX1, MUX_ALL3, "SOG/R/G/B すべて _3(SOGは使わない)"),
    (proto::CFG_KEY_SYNC_CTL, SYNC_4WIRE, "★HSYNCピンの複合同期からVを分離する"),
    (proto::CFG_KEY_IN_MUX2, 0x12, "HSYNC_A を選択"),
    (proto::CFG_KEY_SOG_THRESH, 0x0B, "SOGは使わないので既定"),
    // Mappy 系の htotal 384(6.144MHz)は TVP の下限 12MHz を割るので2倍の 768
    (proto::CFG_KEY_PLL_DIVIDE, 768, "起点=htotal 384 の2倍(この後で詰める)"),
    (proto::CFG_KEY_PLL_CTL, 0x20, "ICP = 40×75/768 = 3.9 → 4"),
    (proto::CFG_KEY_CLAMP_SEL, 0b000, "R/G/B全てボトムレベルクランプ"),
    (proto::CFG_KEY_COARSE_GAIN_GB, 0x77, "G/B粗ゲイン1.2倍(TVP既定)"),
    (proto::CFG_KEY_COARSE_GAIN_R, 0x07, "R粗ゲイン1.2倍(1Bhとビット割りが違う)"),
    (proto::CFG_KEY_COARSE_OFF_G, 0x10, "G粗オフセット既定(+64コード)"),
    (proto::CFG_KEY_COARSE_OFF_R, 0x10, "R粗オフセット既定(+64コード)"),
    (proto::CFG_KEY_CLAMP_START, 0x32, "クランプ開始(既定)"),
    (proto::CFG_KEY_CLAMP_WIDTH, 0x20, "クランプ幅(既定)"),
    // アーケードの細ゲインは入力3の汎用と同じ値を維持する
    (proto::CFG_KEY_GAIN_B, 57, "青ファインゲイン(入力3の汎用と同じ値)"),
    (proto::CFG_KEY_GAIN_G, 61, "緑ファインゲイン(同)"),
    (proto::CFG_KEY_GAIN_R, 64, "赤ファインゲイン(同)"),
    (proto::CFG_KEY_PIXFMT, proto::PIXFMT_RGB555 as u32, "伝送はRGB555"),
    (proto::CFG_KEY_FIELD_INVERT, 0, "フィールド極性は既定(ノンインターレース)"),
    (proto::CFG_KEY_SYNC_CTL2, 0x09, "VSOUTを同期セパレータ直結(実機で確認した値)"),
    // ★**生HSYNC に来た複合同期から、FPGA が V を分離して生VSYNC の代わりにする**
    //   (key 0x6F、gw-v1.9.0 以降)。VSYNC_A には何も来ないので、これが無いと
    //   インターレースの判定(il_raw)も上下の決定(D)も材料が無い。そのうえ TVP の
    //   P/I 検出はこの経路のインターレースを progressive と誤答する
    //   (2026-12-06、OUTLAW の MSX2 424 で EQ / XOR とも 0x57=0x21)。
    //   分離した V を使うので、生同期の位相は「使う」(no_raw_phase=0)。
    //   古いゲートウェアは 0x6F を黙って捨てるが、そのときは生VSYNC が来ないので
    //   raw の分岐に入らず、従来と同じ動きになる
    (proto::CFG_KEY_NO_RAW_PHASE, 0, "生同期を使う(V は複合同期から分離する)"),
    (proto::CFG_KEY_RAW_CSYNC, 1, "★生HSYNC の複合同期から V を分離する"),
    (proto::CFG_KEY_SOG_VTH, 400, "垂直ブロードパルスの検出閾値(既定)"),
    (proto::CFG_KEY_KOKAME_SEL, 0, "小亀基板は使わない(既定のコンポジット側に戻す)"),
];

/// MSX RGB: Rin2/Gin2/Bin2 + SOGin2 に CSYNC (aux 2x5ヘッダ)
const REGS_MSX: InputRegs = &[
    // ★ここが 19h を CONFIG キーにした理由。v0.9.0 では映像もCSYNCも2番系統に来る
    //   (手組み機は映像だけ3番系統で、SOGだけ _2 という食い違いがあった)
    (proto::CFG_KEY_IN_MUX1, MUX_ALL2, "映像もCSYNCも2番系統(aux 2x5ヘッダ)"),
    (proto::CFG_KEY_SYNC_CTL, SYNC_SOG, "HもVもSOG(=CSYNC)から取る"),
    (proto::CFG_KEY_IN_MUX2, 0x12, "SOG LPF 2.5MHz + クランプLPF 0.5MHz"),
    // v0.9.0 は CSYNC を 75Ω終端 + 1/2分圧してから SOGIN_2 へ入れる
    //   (main.ato の r_cs_term / r_cs_top / r_cs_bot)。手組み機は直結で、振れ幅が
    //   半分になるぶん閾値を下げる必要があるかもしれないと見ていたが、
    //   2026-09-06 に v0.9.0 実機で 0x0B のまま同期が取れることは確認していた。
    //   MSXのCSYNCは1.8Vppで、1/2でも0.9Vpp = TVPの推奨0.5〜2Vppの中に十分入る。
    //
    // ★**ただし 0x0B は成立範囲の上の端だった。** 2026-12-07、MSX のゲーム
    //   (ぱろでぃうす)のデモで画面全体が白くなる瞬間に、約6秒同期が崩れた。
    //   そのとき SOGOUT はばたつき(TVP の clocks_per_line が 432→7)、垂直の
    //   ブロードパルスも見えなくなって H-PLL が外れていた。閾値を振ると
    //     2〜12 で成立 / 13 で崩れ始める / 17以上は SOGOUT が出ない
    //   で、0x0B は上端まで2段しか無い。白画面で緑側の振幅が大きくなったときの
    //   回り込みかグランドの揺れで端を越えたと見ている。成立範囲の中央の 7 に
    //   すると、同じ白画面を通しても clocks_per_line・ライン数とも全く動かなかった。
    (proto::CFG_KEY_SOG_THRESH, 7, "CSYNCのスライス位置(成立範囲2〜12の中央。白画面で崩れない)"),
    (proto::CFG_KEY_PLL_DIVIDE, 1368, "起点=MSXのhtotal(この後で詰める)"),
    (proto::CFG_KEY_PLL_CTL, 0x10, "ICP = 40×75/1368 = 2.2 → 2"),
    (proto::CFG_KEY_CLAMP_SEL, 0b000, "R/G/B全てボトムレベルクランプ"),
    (proto::CFG_KEY_COARSE_GAIN_GB, 0x99, "G/B粗ゲイン1.4倍"),
    (proto::CFG_KEY_COARSE_GAIN_R, 0x09, "R粗ゲイン1.4倍"),
    (proto::CFG_KEY_COARSE_OFF_G, 0x10, "G粗オフセット既定"),
    (proto::CFG_KEY_COARSE_OFF_R, 0x10, "R粗オフセット既定"),
    (proto::CFG_KEY_CLAMP_START, 0x32, "クランプ開始(既定)"),
    (proto::CFG_KEY_CLAMP_WIDTH, 0x20, "クランプ幅(既定)"),
    (proto::CFG_KEY_GAIN_B, 19, "青ファインゲイン"),
    (proto::CFG_KEY_GAIN_G, 19, "緑ファインゲイン"),
    (proto::CFG_KEY_GAIN_R, 19, "赤ファインゲイン"),
    (proto::CFG_KEY_PIXFMT, proto::PIXFMT_RGB555 as u32, "伝送はRGB555"),
    (proto::CFG_KEY_FIELD_INVERT, 0, "フィールド極性は既定(MSXでは未実測)"),
    (proto::CFG_KEY_SYNC_CTL2, 0x08, "TVP既定のまま(MSXでは未実測)"),
    (proto::CFG_KEY_NO_RAW_PHASE, 1,
     "★CSYNCをSOGで受けるので生同期は繋がらない。浮いた同期入力の自己発振を使わない"),
    (proto::CFG_KEY_RAW_CSYNC, 0, "生HSYNC に複合同期は来ない(V を分離しない)"),
    (proto::CFG_KEY_SOG_VTH, 400, "垂直ブロードパルスの検出閾値(既定。8fscで776、MSXで579)"),
    (proto::CFG_KEY_KOKAME_SEL, 0, "小亀基板は使わない(既定のコンポジット側に戻す)"),
];

/// コンポジット NTSC: J5(2x4)の Y ピンに CVBS → Gin1、同期は SOGin1 へ分岐
const REGS_COMPOSITE: InputRegs = &[
    (proto::CFG_KEY_SOG_VTH, 400, "垂直ブロードパルスの検出閾値(既定。8fscで776、MSXで579)"),
    (proto::CFG_KEY_KOKAME_SEL, 0, "小亀基板のスイッチをコンポジット側へ"),
    (proto::CFG_KEY_IN_MUX1, MUX_ALL1, "SOG/R/G/B すべて _1(J5)"),
    (proto::CFG_KEY_SYNC_CTL, SYNC_SOG, "HもVもSOGから取る"),
    (proto::CFG_KEY_IN_MUX2, 0x12, "SOG LPF 2.5MHz(バーストで誤トリガしない)"),
    (proto::CFG_KEY_SOG_THRESH, 0x0B, "CVBSのスライス位置(実機で成立している既定)"),
    (proto::CFG_KEY_PLL_DIVIDE, 1820, "PLL分周 = 8fsc NTSC(規格で決まる)"),
    (proto::CFG_KEY_PLL_CTL, 0x10, "VCO=UltraLow + チャージポンプ2"),
    (proto::CFG_KEY_CLAMP_SEL, 0b010, "Greenだけミッドレベル(バーストを丸ごと入れる)"),
    (proto::CFG_KEY_COARSE_GAIN_GB, 0x07,
     "★Green粗ゲイン0.5倍。ミッドレベルのヘッドルーム半減を吸収する"),
    (proto::CFG_KEY_COARSE_GAIN_R, 0x07, "Redは未使用(既定)"),
    (proto::CFG_KEY_COARSE_OFF_G, 0x10, "G粗オフセット既定(ファインクランプ下では効かない)"),
    (proto::CFG_KEY_COARSE_OFF_R, 0x10, "R粗オフセット既定"),
    // ★200 にしてある(以前は 230)。230 だとクランプ窓が**映像の頭に食い込み**、
    //   ラインの頭 0.3µs ほどが半分の明るさになり、窓の終わりが同期の揺れに
    //   合わせてフレームごとに動くので左端がチラついた(2026-10-09、白黒の格子
    //   パターン。ビデオデッキは同じ所を真っ白で安定して出していた)。
    //   実測: 窓の位置は計算(同期の立ち下がり起点で 230〜260 = 8.03〜9.08µs)より
    //   約32サンプル(1.1µs)後ろで、230 では 262〜292(9.15〜10.2µs)に来ていた。
    //   start を 170/200/230/250 と振ると、半輝度の区間とチラつく位置が一緒に動き、
    //   170 と 200 では消えた。200 なら 232〜262(8.1〜9.15µs)でバーストの後ろ・
    //   映像の手前に収まる(170 はバーストの終わりに掛かる)。
    (proto::CFG_KEY_CLAMP_START, 200, "クランプ開始をバーストの後ろへ(映像に掛けない)"),
    (proto::CFG_KEY_CLAMP_WIDTH, 30, "クランプ幅"),
    (proto::CFG_KEY_GAIN_B, 35, "青は未使用(RGBの既定)"),
    (proto::CFG_KEY_GAIN_G, 0,
     "★緑ファインゲイン1.000倍。33(=1.129倍)だと白が4.6%クリップした"),
    (proto::CFG_KEY_GAIN_R, 39, "赤は未使用(RGBの既定)"),
    (proto::CFG_KEY_PIXFMT, proto::PIXFMT_YC8 as u32, "生8bit伝送(復調に必要)"),
    (proto::CFG_KEY_FIELD_INVERT, 0, "フィールド極性は既定(SOG経路は別の符号)"),
    (proto::CFG_KEY_SYNC_CTL2, 0x08, "TVP既定のまま(この方式では未実測)"),
    (proto::CFG_KEY_NO_RAW_PHASE, 1,
     "★生同期は繋がらない(J5にはY/Cしか無い)。浮いた同期入力の自己発振を使わない"),
    (proto::CFG_KEY_RAW_CSYNC, 0, "生HSYNC に複合同期は来ない(V を分離しない)"),
];

/// S端子: J5(2x4)の Gin1 = Y / Rin1 = C、SOGin1 へ Y から分岐
const REGS_SVIDEO: InputRegs = &[
    (proto::CFG_KEY_SOG_VTH, 400, "垂直ブロードパルスの検出閾値(既定。8fscで776、MSXで579)"),
    (proto::CFG_KEY_KOKAME_SEL, 1, "★小亀基板のスイッチをS端子側へ(0のままだとCVBSの端子を見る)"),
    (proto::CFG_KEY_IN_MUX1, MUX_ALL1, "SOG/R/G/B すべて _1(J5)"),
    (proto::CFG_KEY_SYNC_CTL, SYNC_SOG, "HもVもSOG(Yから分岐)から取る"),
    (proto::CFG_KEY_IN_MUX2, 0x12, "SOG LPF 2.5MHz"),
    (proto::CFG_KEY_SOG_THRESH, 20,
     "★Yのスライス位置。既定0x0Bだと暗部を同期と誤認して極性が判定できず、\n\
      絵が半ライン上下に震えた。実測で16〜24が正しい窓、その中央"),
    (proto::CFG_KEY_PLL_DIVIDE, 1820, "PLL分周 = 8fsc NTSC"),
    (proto::CFG_KEY_PLL_CTL, 0x10, "VCO=UltraLow + チャージポンプ2"),
    // ★**Yはボトムレベル + クランプ窓を同期チップの中へ。** ここは2回間違えた。
    //
    //   1回目: 窓をバックポーチ(230)に置いたままボトムにした → バックポーチが底に
    //          張り付き、その40 IRE下の同期がクリップ。デコーダは
    //          (ブランキング-同期チップ)/40 で校正するので**輝度が5倍**になり白飛びした
    //   2回目: そこで「Yはミッドレベル一択」と結論した → **これも誤り**。
    //          ミッドはブランキングが中央(164)に座るので上に91コードしか残らず、
    //          粗ゲインを最小0.5倍にしても白がコード255に当たって 1.87% 飽和していた
    //
    //   正解は**窓を同期チップの中(60〜100)へ動かしてボトム**。同期チップ自体が
    //   底に来るので、上が丸ごと空く。実測(粗ゲインを振って比較):
    //
    //       ミッド/窓230/粗0.5倍   ブランク164  1 IRE=0.900  白飽和 1.87%
    //       ボトム/窓60幅40/粗0.8倍 ブランク 58  1 IRE=1.450  白飽和 0.00%
    //
    //   輝度の分解能が1.61倍になり、白の飽和が消える。黒0 IRE・白100 IREは維持。
    //   窓は同期チップ(0〜127サンプル)の**中に十分収める**こと。60幅40は通るが、
    //   20幅60(同期の縁に掛かる)では壊れた。
    //   粗ゲインは0.9倍でも飽和しないが、白の上の余裕が13 IREしか無い。0.8倍なら
    //   34 IRE残るので135 IREのピークまで耐える。
    (proto::CFG_KEY_CLAMP_SEL, 0b001, "★Yはボトム(同期チップをクランプ)/ Cはミッド"),
    (proto::CFG_KEY_COARSE_GAIN_GB, 0x37,
     "★Y粗ゲイン0.8倍。1 IRE=1.450コード(ミッド時の0.900の1.61倍)"),
    (proto::CFG_KEY_COARSE_GAIN_R, 0x07,
     "C粗ゲイン1.2倍。実測でバースト88.5コード=設計値ちょうどだった"),
    (proto::CFG_KEY_COARSE_OFF_G, 0x10, "G粗オフセット既定"),
    (proto::CFG_KEY_COARSE_OFF_R, 0x10, "R粗オフセット既定"),
    (proto::CFG_KEY_CLAMP_START, 60, "★クランプ窓を同期チップの中へ(上記)"),
    (proto::CFG_KEY_CLAMP_WIDTH, 40, "同期チップ(0〜127)に十分収まる幅"),
    (proto::CFG_KEY_GAIN_B, 35, "青は未使用(RGBの既定)"),
    (proto::CFG_KEY_GAIN_G, 0, "Yのファインゲイン1.000倍(粗ゲインで合わせる)"),
    (proto::CFG_KEY_GAIN_R, 0, "Cのファインゲイン1.000倍(実測後に詰める)"),
    (proto::CFG_KEY_PIXFMT, proto::PIXFMT_YC8 as u32, "生8bit伝送(復調に必要)"),
    (proto::CFG_KEY_FIELD_INVERT, 0, "フィールド極性は既定(SOG経路は別の符号)"),
    (proto::CFG_KEY_SYNC_CTL2, 0x08, "TVP既定のまま(この方式では未実測)"),
    (proto::CFG_KEY_NO_RAW_PHASE, 1,
     "★生同期は繋がらない(J5にはY/Cしか無い)。浮いた同期入力の自己発振を使わない"),
    (proto::CFG_KEY_RAW_CSYNC, 0, "生HSYNC に複合同期は来ない(V を分離しない)"),
];

/// コンポーネント(YPbPr): 小亀基板の黄(Y)/青(Pb)/赤(Pr)。
///   Y → スイッチ(コンポジット側)→ Gin1・SOGin1 / Pr → スイッチ → Rin1 / Pb → Bin1
///
/// 対象は SDTV/EDTV(240p・480i・480p)。どれも BT.601 の 858 サンプル/ライン
/// (15.7kHz は 13.5MHz、31.5kHz は 27MHz)なので **pll_divide は 858 の1つで済む**。
/// 720p/1080i は 74.25MHz × 3B/px でギガビットに収まらないので扱わない。
const REGS_COMPONENT: InputRegs = &[
    // ★垂直ブロードパルスの検出閾値[pixクロック]。既定400は MSX(21.48MHz)で決めた値で、
    //   13.5MHz ではブロードパルス(約27µs)が 366 クロックしか無く**届かない**。
    //   届かないとフィールドの判別が推測頼みになり、480i の織り込みが崩れて
    //   偶数/奇数ラインがずれた(2026-11-08 実機、最長Low 367)。水平同期(4.7µs=63)と
    //   ブロードパルス(366)の間に置く。480p(27MHz)では水平同期が 63、垂直は
    //   織り込まないので関係しない
    (proto::CFG_KEY_SOG_VTH, 200, "★垂直ブロードパルスの検出閾値(13.5MHzで366クロック)"),
    (proto::CFG_KEY_KOKAME_SEL, 0, "小亀基板のスイッチをコンポジット側へ(Y=黄 / Pr=赤)"),
    (proto::CFG_KEY_IN_MUX1, MUX_ALL1, "SOG/R/G/B すべて _1(小亀基板)"),
    (proto::CFG_KEY_SYNC_CTL, SYNC_SOG, "HもVもSOG(Yから分岐)から取る"),
    (proto::CFG_KEY_IN_MUX2, 0x12, "SOG LPF 2.5MHz"),
    (proto::CFG_KEY_SOG_THRESH, 20, "Yのスライス位置(S端子のYと同じ信号形なので同じ値から始める)"),
    (proto::CFG_KEY_PLL_DIVIDE, 858, "BT.601 の 858(480i/240p=13.5MHz、480p=27MHz)"),
    (proto::CFG_KEY_PLL_CTL, 0x18, "データシート Table 4 の 480i/480p 推奨(ULow, ICP=011b)"),
    // データシート Table 3: YPbPr は Y がボトム、Pb/Pr がミッド
    (proto::CFG_KEY_CLAMP_SEL, 0b101, "Y(G)はボトム / Pb(B)・Pr(R)はミッド"),
    (proto::CFG_KEY_COARSE_GAIN_GB, 0x77,
     "粗ゲイン1.2倍(TVP既定)。白0.7V×1.2 → 黒16〜白235付近に来る見込み"),
    (proto::CFG_KEY_COARSE_GAIN_R, 0x07, "Pr 粗ゲイン1.2倍(TVP既定)"),
    (proto::CFG_KEY_COARSE_OFF_G, 0x10, "Y 粗オフセット既定(+64コード=8bitで16)"),
    (proto::CFG_KEY_COARSE_OFF_R, 0x10, "R粗オフセット既定"),
    // ★窓はバックポーチに置く(ボトムクランプはブランキング=黒を基準にする)。
    //   窓の実位置は「同期の立ち下がり + start + 約32サンプル」だった(コンポジットの
    //   実測)。遅れが時間でもサンプル数でも、56 なら 480i(13.5MHz)・480p(27MHz)の
    //   両方でバックポーチに収まる(49〜70 が共通の範囲)
    (proto::CFG_KEY_CLAMP_START, 56, "クランプ窓をバックポーチへ(480i/480p 共通の値)"),
    (proto::CFG_KEY_CLAMP_WIDTH, 16, "データシート Table 13 の SDTV 推奨幅"),
    (proto::CFG_KEY_GAIN_B, 0, "ファインゲイン1.000倍(実測後に詰める)"),
    (proto::CFG_KEY_GAIN_G, 0, "ファインゲイン1.000倍(実測後に詰める)"),
    (proto::CFG_KEY_GAIN_R, 0, "ファインゲイン1.000倍(実測後に詰める)"),
    (proto::CFG_KEY_PIXFMT, proto::PIXFMT_RGB888 as u32,
     "★3チャンネル8bit(RGB555 だと色差が5bitしか残らない)"),
    (proto::CFG_KEY_FIELD_INVERT, 0, "フィールド極性は既定(未実測)"),
    (proto::CFG_KEY_SYNC_CTL2, 0x08, "TVP既定のまま(未実測)"),
    (proto::CFG_KEY_NO_RAW_PHASE, 1, "★生同期は繋がらない(小亀基板には同期線が無い)"),
    (proto::CFG_KEY_RAW_CSYNC, 0, "生HSYNC に複合同期は来ない(V を分離しない)"),
];

pub fn is_arcade(key: &str) -> bool {
    key.starts_with("arcade_")
}

// 基板別の仮設定は手動選択専用。汎用の自動判定には混ぜない。
const fn arcade_board(key: &'static str, label: &'static str, csync: bool,
                      oscillators: &'static [Clock], modes: &'static [KnownMode]) -> Profile {
    Profile {
        key, label, csync, oscillators, modes,
        input_regs: if csync { REGS_ARCADE_CSYNC } else { &[] },
        auto_pick: false,
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        presets: &[],
    }
}

const fn arcade_mode(name: &'static str, dot_hz: f64, h: u32, v: u32) -> KnownMode {
    let fh = dot_hz / h as f64;
    kmtu(name, fh / 1000.0, fh / v as f64, h, v)
}

/// 実測で裏を取れているのは x68000 と msx。
///
/// x68000 は3帯域すべてが2つの水晶の分周で説明でき、このプロジェクトの記録
/// (31kHz→1104 / 24kHz→1408 / 15kHz→1216)と一致した。
/// msx は実機の fH 15.699kHz から 342.0165(ずれ0.017)が出て、Viewer の表示
/// (dotclk 21.4773MHz / total 1368x262)とも一致した。
/// vga / pc98 は未検証で、候補の並びを見る参考に留めること。
///
/// composite / svideo は「配線の方式」で決まるソースで、pll_divide は規格値。
/// 選ぶと `input_regs` がボードへ書かれる。

pub const PROFILES: &[Profile] = &[
    Profile {
        key: "x68000",
        label: "X68000",
        input_regs: REGS_X68000,
        csync: false,
        auto_pick: true,
        // ★**XEiJ(X68000エミュレータ)の CRTC.java の実装表から起こした。**
        //   https://stdkmd.net/xeij/source/xeij-CRTC.java.htm
        //
        //   ドットクロックは R20 の bit4(解像度) と bit1-0(水平解像度)、それに
        //   $E8E007 bit1 の HRL で決まる。XEiJ の CRT_OSCS / CRT_DIVS を展開すると:
        //
        //     低解像度(bit4=0) … 38.86363MHz の /8(256系) と /4(512系) だけ。
        //                        bit1-0 が 2/3 でも /8 に落ちるので新しい値は出ない
        //     高解像度(bit4=1) … 69.55199MHz の /6(256) /3(512) /2(768)、
        //                        HRL=1 で /6→/8、/3→/4 に変わる
        //     VGA(bit4=1, bit1-0=3) … 50.3498MHz の /2 のみ
        //
        //   これを水晶ごとの分周比として書くと下の3行になる。XEiJ の実測表
        //   (垂直周期を $00〜$1F × HRL 0/1 の64通りで測ったもの)が理論値と
        //   数μs以内で一致しているので、実機の裏付けもある。
        //
        //   ★**/6 と 50.3498MHz は 2026-09-03 に追加した。** それまでは水晶2つ×
        //     共通の分周比 [1,2,3,4,8] で、(a) 高解像度256x256(/6=11.592MHz、
        //     htotal 368)と (b) VGA 640x480(25.1749MHz、htotal 800)が候補に
        //     出せなかった。(b) は「このプロファイルでは説明できない fH」に
        //     なっていた。逆に実在しない 38.864/1,/2,/3 と 69.552/1 は落とした。
        //
        //   ★**3 が要る。** 512ドット系のグラフィック画面(_CRTMOD 12 など)は
        //     69.55199MHz/3 = 23.184MHz で、31.5kHz なら htotal 736 になる。
        //     2026-09-02 に v0.9.0 実機で実測(校正パターンの4px縞の自己相関で
        //     8サンプル/8ドット = 1.000 サンプル/ドットを確認)。
        //     3 が無いと 1104(=/2)を「一致」と誤判定して 1.5倍オーバーサンプリングに
        //     なり、階調が隣と混ざって校正が成立しない。
        oscillators: &[
            Clock { name: "69.55199MHz", hz: 69.551_99e6, dividers: &[2, 3, 4, 6, 8] },
            Clock { name: "38.86363MHz", hz: 38.863_63e6, dividers: &[4, 8] },
            Clock { name: "50.3498MHz", hz: 50.349_8e6, dividers: &[2] },
        ],
        htotal_multiple: 8,
        verified: true,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        // XEiJ の CRTC 表と実機(31kHz 768x512 / 512x512、24kHz、15kHz)から
        modes: &[
            km("768x512", 31.50, 55.46, true),
            km("512x512", 31.50, 55.46, true),
            km("256x256", 31.50, 55.46, false),
            km("640x480 (VGA)", 31.47, 59.94, false),
            km("1024x424 / 1024x848 インターレース", 24.70, 53.11, true),
            km("256x256 / 512x256", 15.98, 61.46, false),
            km("512x512 インターレース", 15.98, 61.34, false),
        ],
        // ★**管面の既定は、有効映像が管面の 90% に収まる値を計算で出したもの。**
        //   有効映像の位置(HSYNC / VSYNC から何ドット・何ライン後から何ドット・何ライン)
        //   から、geometry::fit_mon と同じ式で H幅 = 有効の割合 / 0.9、H位置 = 0.5 − 中心。
        //   タイミングはダミーデバイス(client/devsim/src/machines.rs)の表と同じ。
        //   推定のタイミングの機種は値も推定。実機はボードが TVP の HSOUT から数えるので、
        //   横位置がその遅れのぶんずれる
        presets: &[
            // 768x512(512x512 / 256x256 も同じ行)
            Preset { band: 31, fv: Some(55), mon: Some([0.7729, -0.0870, 1.0016, -0.0211]), pll: None },
            // 640x480 (VGA)
            Preset { band: 31, fv: Some(60), mon: Some([0.8889, -0.0800, 1.0159, -0.0238]), pll: None },
            // 1024x424 / 1024x848 インターレース。★位置は 2026-11-22 の実機の画面から読んだ
            //   (横 1ラインの 0.203〜0.926、縦 465 ライン中 33〜457)。VSYNC はフィールドごと
            //   (VSOUT 0x09)なので 53Hz。フレーム単位だった頃の 26.5Hz ではない
            Preset { band: 24, fv: Some(53), mon: Some([0.8081, -0.0682, 1.0131, -0.0269]), pll: None },
            // 256x256 / 512x256 / 512x512 インターレース(映るのはそれぞれ 240 / 480 ライン)
            Preset { band: 15, fv: Some(61), mon: Some([0.9357, -0.0526, 1.0256, -0.0231]), pll: None },
        ],
    },
    Profile {
        key: "msx",
        label: "MSX",
        // 水晶 21.477270MHz = NTSCカラーサブキャリア 3.579545MHz × 6。
        // VDP(V9938/V9958)のドットクロックはこの 1/4 = 5.3693MHz(256ドット系)と
        // 1/2 = 10.7386MHz(512ドット系 SCREEN 6/7)。どちらも htotal は
        // 342 / 684 で、TVPの下限12MHzを満たす整数倍にすると両方 pll_divide=1368 に
        // 収束する。
        //
        // 実機確認: MSX turboR の BASIC 画面で fH 15.699kHz を実測。
        //   f_dot/fH = 5.369318MHz / 15699Hz = 342.0165 (整数からのずれ 0.017)
        //   逆算した正確な fH = 15699.76Hz
        // Viewer 上の表示も dotclk 21.4773MHz / total 1368x262 で一致した。
        //
        // dividers に 1 や 8 を入れないのは、実在しないドットクロックで他機種の
        // fH に誤マッチするのを避けるため(1368/171 も同じ pll_divide に収束するので
        // 入れても得は無い)。
        input_regs: REGS_MSX,
        csync: true,
        auto_pick: true,
        oscillators: &[Clock {
            name: "21.47727MHz",
            hz: 21.477_270e6,
            dividers: &[2, 4],
        }],
        // MSXのVDPは htotal 342 固定(512ドット系でもドットクロックが倍になるだけ)
        // なので粒度の概念が無い。制約は付けず、相対誤差だけで判定させる。
        htotal_multiple: 1,
        verified: true,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb21,
        modes: &[
            KnownMode { name: "256x192 / 256x212 / 512x212", fh_khz: 15.700, fv_hz: 59.92,
                        verified: true, timing: Some((684, 262)) },
            // 入力2 の実機(MSX turboR)で織り込めることを確かめている。入力3 の4線では
            // OUTLAW の MSX2 424(EQ / XOR)で確かめた(gw-v1.9.0、FPGA で V を分離)
            KnownMode { name: "512x424 インターレース", fh_khz: 15.700, fv_hz: 59.81,
                        verified: true, timing: Some((684, 263)) },
            kmtu("512x192 / 512x212 50Hz", 15.700, 50.16, 684, 313),
        ],
        // ★**管面の既定は、有効映像が管面の 90% に収まる値を計算で出したもの。**
        //   有効映像の位置(HSYNC / VSYNC から何ドット・何ライン後から何ドット・何ライン)
        //   から、geometry::fit_mon と同じ式で H幅 = 有効の割合 / 0.9、H位置 = 0.5 − 中心。
        //   タイミングはダミーデバイス(client/devsim/src/machines.rs)の表と同じ。
        //   推定のタイミングの機種は値も推定。実機はボードが TVP の HSOUT から数えるので、
        //   横位置がその遅れのぶんずれる
        presets: &[
            // 256x212(192 行は約 81%)。★**2026-11-23 に実機(MSX turboR)の画面で合わせた値。**
            //   計算値 [0.8317, -0.0439, 0.8991, 0.0191] では右下へずれて右と下がはみ出した
            //   (ボードが TVP の HSOUT から数える遅れのぶん)
            Preset { band: 15, fv: Some(60), mon: Some([0.87, -0.06, 0.95, -0.02]), pll: None },
            // 50Hz(313 ライン)は実機で合わせた値が無いので、OUTLAW の MSX2P 192 に
            // 入力3 で自動で合わせた値(90%・中央、2026-12-06)。192 ラインの絵に合わせてある
            Preset { band: 15, fv: Some(50), mon: Some([0.8325, -0.0603, 0.6816, -0.0240]), pll: None },
        ],
    },
    Profile {
        key: "vga",
        label: "VGA互換",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        // SVGA / XGA は VESA DMT のドットクロック。
        //
        // ★**fH だけでは VESA のモードを1つに決められない。** 40/50/65/75MHz は
        //   どれも 5MHz の倍数なので、800x600@60(37.879kHz)は 40MHz で 1056、
        //   50MHz で 1320、65MHz で 1716 と、どれでもぴったり整数になる。
        //   best() は迷ったら大きい pll_divide を採る(過剰サンプルで情報は落ちない)
        //   ので最初は 1716 になり、簡易スキャンが「位相を振っても鮮鋭度が変わらない」
        //   を証拠に 1056 まで下りる。正解(1:1)は候補に必ず入っている
        //   (`vesa_modes_are_in_the_scan`)。
        //
        //   以前は 40MHz が無く、800x600@60 が 28.322MHz/2 の htotal 374 に誤って
        //   当たり、1ラインを約1/3の密度で取っていた(2026-12-05 実機)。
        //
        //   640x480@72/75 の 31.5MHz は入れない。640x480@60(31.469kHz)を
        //   htotal 1001 として説明してしまい、800 より大きいので best() が採る。
        oscillators: &[
            Clock { name: "25.175MHz", hz: 25.175e6, dividers: &[1, 2] },
            Clock { name: "28.322MHz", hz: 28.322e6, dividers: &[1, 2] },
            Clock { name: "36MHz", hz: 36.0e6, dividers: &[1] },
            Clock { name: "40MHz", hz: 40.0e6, dividers: &[1] },
            Clock { name: "49.5MHz", hz: 49.5e6, dividers: &[1] },
            Clock { name: "50MHz", hz: 50.0e6, dividers: &[1] },
            Clock { name: "65MHz", hz: 65.0e6, dividers: &[1] },
            Clock { name: "75MHz", hz: 75.0e6, dividers: &[1] },
            Clock { name: "78.75MHz", hz: 78.75e6, dividers: &[1] },
        ],
        htotal_multiple: 1,
        // ★2026-12-05 に実機で確認(Mac の USB-C ハブと別の Mac の VGA 出力):
        //   800x600@60 は簡易スキャンで 1056 に着地し初期値どおり中央に映る、
        //   1024x768@60 は「画に合わせる」の値が計算した初期値と 0.002 以内で一致、
        //   ずれたドットクロック(48.212kHz)もライン数で 1344 に当たる。
        //   640x480 / 720x400 は未確認だが同じ VESA の表から作っている
        verified: true,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        // ★管面の行は「帯域 × 垂直周波数(整数Hz)」なので、800x600@75 は 1024x768@75 と
        //   同じ行になる(同じ管面を使う)。800x600@56/60 は SVGA の帯域(35)で分かれる
        modes: &[
            // (htotal, vtotal) は VESA DMT
            kmt("640x480 60Hz", 31.469, 59.94, 800, 525),
            // ★70Hz は同じタイミング(31.469kHz・449 ライン)で、ドットクロックだけ違う
            //   2つがある。テキスト画面の 720x400(28.322MHz)とグラフィック画面の
            //   640x400(25.175MHz)。どちらかに決め打ちすると片方が 1:1 にならない
            //   (OUTLAW の VGA70 = 640x400 が 900 で取られて滲んだ、2026-12-05)。
            //   表は大きい方(900)を最初の答えにし、簡易スキャンが 800 へ下りる
            kmt("720x400 70Hz", 31.469, 70.09, 900, 449),
            kmt("640x400 70Hz", 31.469, 70.09, 800, 449),
            kmt("800x600 56Hz", 35.156, 56.25, 1024, 625),
            kmt("800x600 60Hz", 37.879, 60.317, 1056, 628),
            kmt("800x600 72Hz", 48.077, 72.188, 1040, 666),
            kmt("800x600 75Hz", 46.875, 75.0, 1056, 625),
            kmt("1024x768 60Hz", 48.363, 60.004, 1344, 806),
            kmt("1024x768 70Hz", 56.476, 70.069, 1328, 806),
            kmt("1024x768 75Hz", 60.023, 75.029, 1312, 800),
            // ★SXGA(1280x1024@60、108MHz・1688×1066)は入れない。1:1 で取ると
            //   DATACLK が 108MHz になり、取り込みの pix クロックの上限(制約 75MHz、
            //   配線後 85MHz 前後)を超える。78.75MHz の水晶が htotal 1231 として
            //   当たり、約 0.73 倍の密度で取る(画素は落ちるが範囲内)
        ],
        // ★**管面の既定は、有効映像が管面の 90% に収まる値を計算で出したもの。**
        //   有効映像の位置(HSYNC / VSYNC から何ドット・何ライン後から何ドット・何ライン)
        //   から、geometry::fit_mon と同じ式で H幅 = 有効の割合 / 0.9、H位置 = 0.5 − 中心。
        //   タイミングはダミーデバイス(client/devsim/src/machines.rs)の表と同じ。
        //   推定のタイミングの機種は値も推定。実機はボードが TVP の HSOUT から数えるので、
        //   横位置がその遅れのぶんずれる
        presets: &[
            // 640x480
            Preset { band: 31, fv: Some(60), mon: Some([0.8889, -0.0800, 1.0159, -0.0238]), pll: None },
            // 720x400 / 640x400
            Preset { band: 31, fv: Some(70), mon: Some([0.8889, -0.0700, 0.9899, -0.0278]), pll: None },
            // 800x600@56(36MHz: H 1024 中 200〜1000、V 625 中 24〜624)
            Preset { band: 35, fv: Some(56), mon: Some([0.8681, -0.0859, 1.0667, -0.0184]), pll: None },
            // 800x600@60(40MHz: H 1056 中 216〜1016、V 628 中 27〜627)
            Preset { band: 35, fv: Some(60), mon: Some([0.8418, -0.0833, 1.0616, -0.0207]), pll: None },
            // 800x600@72(50MHz: H 1040 中 184〜984、V 666 中 29〜629)
            Preset { band: 50, fv: Some(72), mon: Some([0.8547, -0.0615, 1.0010, 0.0060]), pll: None },
            // 1024x768@60(65MHz: H 1344 中 296〜1320、V 806 中 35〜803)
            Preset { band: 50, fv: Some(60), mon: Some([0.8466, -0.1012, 1.0587, -0.0199]), pll: None },
            // 1024x768@70(75MHz: H 1328 中 280〜1304、V 806 中 35〜803)
            Preset { band: 50, fv: Some(70), mon: Some([0.8568, -0.0964, 1.0587, -0.0199]), pll: None },
        ],
    },
    Profile {
        key: "pc98",
        label: "PC-9801",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        // ★**21.0526MHz と 14.318MHz は NEC「PC-9800シリーズ テクニカルデータブック
        //   HARDWARE 編」(1993)の CRT コネクタの CLOCK 出力。** タイミング表の 1 ライン
        //   (24.83kHz 40.28µs / 15.98kHz 62.58µs)がそれぞれ 848 / 896 ドットになる。
        //   14.318MHz が無かったので、15.98kHz(標準ディスプレイの 200 ライン)は
        //   簡易スキャンの候補が出なかった。15.98kHz は X68000 の 15kHz と同じ値だが、
        //   自動選択では実機で確かめた X68000 が先に来る(`auto_picks_x68000`)。
        //
        //   ハイレゾ(1120x750、32.84kHz)のドットクロックは表に無い。1 ライン 30.45µs・
        //   表示 23.41µs を 1456 / 1120 ドットと置くと 47.815MHz で、前後のポーチも
        //   表の µs と揃うので、それを候補に置く(逆算なので水晶の名前は推定)。
        //   ノンインターレースの 50kHz(PC-H98)は表が無いので入れていない。
        //   25.175MHz は PC-9821 の 31.47kHz を VGA と同じと見た推定
        oscillators: &[
            Clock { name: "21.0526MHz", hz: 21.052_6e6, dividers: &[1, 2] },
            Clock { name: "14.318MHz", hz: 14.318_18e6, dividers: &[1] },
            Clock { name: "ハイレゾ 47.815MHz(逆算)", hz: 47.815e6, dividers: &[1] },
            Clock { name: "25.175MHz", hz: 25.175e6, dividers: &[1, 2] },
        ],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        // テクニカルデータブック(1993)と H98 の資料
        // (https://cf953518.cloudfree.jp/kazzez/furoku/h98pin.htm)から
        modes: &[
            // (848, 440) はテクニカルデータブック(21.0526MHz)。OUTLAW の PC-98 /
            // PC98 GDC も同じ。PC-8801 ハイレゾ(848×448)とはライン数で分かれる
            KnownMode { name: "640x400 ノーマル", fh_khz: 24.826, fv_hz: 56.42,
                        verified: true, timing: Some((848, 440)) },
            km("640x200 (標準ディスプレイ)", 15.98, 61.22, true),
            km("640x400 31kHz (H98)", 31.47, 70.09, true),
            km("640x480 (PC-9821)", 31.47, 59.94, false),
            km("1120x750 ハイレゾ", 32.84, 80.0, true),
            km("1120x750 ハイレゾ 50kHz (H98)", 50.0, 60.0, true),
        ],
        // ★**管面の既定は、有効映像が管面の 90% に収まる値を計算で出したもの。**
        //   有効映像の位置(HSYNC / VSYNC から何ドット・何ライン後から何ドット・何ライン)
        //   から、geometry::fit_mon と同じ式で H幅 = 有効の割合 / 0.9、H位置 = 0.5 − 中心。
        //   タイミングはダミーデバイス(client/devsim/src/machines.rs)の表と同じ。
        //   推定のタイミングの機種は値も推定。実機はボードが TVP の HSOUT から数えるので、
        //   横位置がその遅れのぶんずれる
        presets: &[
            // 640x400 ノーマル。★H位置は実機の ROM の GDC 設定に合わせた値(2026-12-05、
            //   OUTLAW の PC98 GDC = μPD7220A に PC-9801F の ROM の設定を入れた実測値で
            //   「画に合わせる」)。テクニカルデータブックから計算した値(-0.0472)より
            //   絵が 18 ドット左にある(同期の後ろの余白が短い)。大きさは計算と一致
            Preset { band: 24, fv: Some(56), mon: Some([0.8386, -0.026, 1.0101, -0.027]), pll: Some([848, 4]) },
            // 640x200
            Preset { band: 15, fv: Some(61), mon: Some([0.7937, -0.0714, 0.8514, -0.0594]), pll: None },
            // 640x400 31kHz (H98)
            Preset { band: 31, fv: Some(70), mon: Some([0.8889, -0.0800, 0.9899, -0.0278]), pll: None },
            // 640x480 (PC-9821)
            Preset { band: 31, fv: Some(60), mon: Some([0.8889, -0.0800, 1.0159, -0.0238]), pll: None },
            // 1120x750 ハイレゾ
            Preset { band: 31, fv: Some(80), mon: Some([0.8547, -0.0385, 1.0150, -0.0225]), pll: None },
            // 1120x750 ハイレゾ 50kHz
            Preset { band: 50, fv: Some(60), mon: Some([0.8547, -0.0385, 1.0004, 0.0018]), pll: None },
        ],
    },
    Profile {
        key: "fmtowns",
        label: "FM TOWNS",
        // 入力設定は持たない(入力3 の代表 = X68000 のものを使う。PC-9801 と同じ)
        input_regs: &[],
        csync: false,
        auto_pick: true,
        // ★**出典は TOWNS エミュレータ Tsugaru の CRTC の実装と、実際の BIOS(EGB)に
        //   画面モードを設定させた直後の CRTC の全レジスタのダンプ。**
        //   https://github.com/captainys/TOWNSEMU
        //     src/towns/crtc/crtc.cpp(CLKSELtoHz)/ experiments/crtc/settings.cpp
        //   MAME(fmtowns_v.cpp)と CSP(eFM-Towns)もドットクロック表は同じ。
        //
        //   CR1 の CLKSEL で選ぶ元クロックは 28.6363 / 24.5454 / 25.175 / 21.0525MHz。
        //   水平のレジスタはこの元クロック単位なので、1ラインのクロック数(HST+1)が
        //   そのまま htotal になる。画素の大きさ(ZOOM)は同期に関係しない。
        //   標準の画面モード(EGB の 1〜18)は、同期で見ると次の4系統しかない:
        //
        //     24kHz  21.0525MHz  864 × 440 ライン(55.38Hz)
        //     31kHz  25.175MHz   800 × 525 ライン(59.94Hz、VGA と同じ)
        //     15kHz  28.6363MHz 1820 × 262.5 ライン(NTSC 480i と同じ)
        //     15kHz  24.5454MHz 1560 × 262 ライン(60.05Hz)
        //
        //   実機の出力を測った値ではないので未検証。TOWNS II の後期機(MA/MX/ME/MF/
        //   Fresh/H シリーズ)は本体で 24kHz(機種により 15kHz も)を 31kHz に変換して
        //   出すので、この表は当てはまらない
        oscillators: &[
            Clock { name: "21.0525MHz", hz: 21.052_5e6, dividers: &[1] },
            Clock { name: "25.175MHz", hz: 25.175e6, dividers: &[1] },
            Clock { name: "28.6363MHz", hz: 28.636_3e6, dividers: &[1] },
            Clock { name: "24.5454MHz", hz: 24.545_4e6, dividers: &[1] },
        ],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        // EGB の画面モード番号(Tsugaru のダンプ)を括弧に書く
        modes: &[
            km("640x400 / 640x200 / 256x256 (1, 2, 4, 6, 13)", 24.366, 55.378, false),
            km("640x480 / 256x256 / 320x240 / 320x480 / 512x480 (3, 5, 10, 12, 15, 17)",
               31.469, 59.94, false),
            km("256x240 / 360x240 / 720x480i (7, 9, 14)", 15.734, 59.94, false),
            km("256x240 / 320x240 / 320x480i / 512x480i (8, 11, 16, 18)", 15.734, 60.054, false),
        ],
        // ★**管面の既定は、有効映像が管面の 90% に収まる値を計算で出したもの**(PC-9801 と
        //   同じ式)。表示の窓は各系統でいちばん広いもの(HDS〜HDE、VDS〜VDE)。
        //   15kHz の2系統は垂直周波数が丸めると同じ 60Hz で同じ行になるので、28.6363MHz の
        //   系統の値にした(24.5454MHz の系統では管面の約 93% になる)
        presets: &[
            // 24kHz: 864 中 156〜796、440 ライン中 32〜432
            Preset { band: 24, fv: Some(55), mon: Some([0.8230, -0.0509, 1.0101, -0.0273]), pll: None },
            // 31kHz: 800 中 138〜778、525 ライン中 35〜515
            Preset { band: 31, fv: Some(60), mon: Some([0.8889, -0.0725, 1.0159, -0.0238]), pll: None },
            // 15kHz: 1820 中 297〜1737、1フィールド 262.5 ライン中 18〜258
            Preset { band: 15, fv: Some(60), mon: Some([0.8791, -0.0588, 1.0159, -0.0257]), pll: None },
        ],
    },
    // アーケード基板(HSYNC に TTL の複合同期)。入力設定は REGS_ARCADE_CSYNC の説明。
    //
    // 水晶は実機で確かめたものだけを書く。アーケード基板は機種ごとに水晶がばらばらで、
    // 推測の水晶を足すと他機種の fH に誤マッチする(`Clock` の説明)。
    //   Mappy 系: 18.432MHz / 3 = 6.144MHz、htotal 384(288 + 24 + 32 + 40)。
    //   2026-12-05 実測 fH 16.000kHz / fV 60.604Hz / 264 ライン
    Profile {
        key: "arcade_csync",
        label: "アーケード (複合同期)",
        input_regs: REGS_ARCADE_CSYNC,
        csync: true,
        auto_pick: true,
        oscillators: &[
            Clock { name: "18.432MHz", hz: 18.432e6, dividers: &[3] },
            // タイトー F3(26.686MHz / 4 = 6.6715MHz)。同期は EQ(等化パルス付き)で、
            // F3 特有の形(毎フィールド半ラインずれ・等化パルス7個)。OUTLAW の
            // プリセット TAITO F3 の値(FP / 同期 / BP の分け方は推定と書かれている)
            Clock { name: "26.686MHz", hz: 26.686e6, dividers: &[4] },
        ],
        htotal_multiple: 1,
        verified: true,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[
            KnownMode { name: "288x224 (Mappy 系)", fh_khz: 16.000, fv_hz: 60.61,
                        verified: true, timing: Some((384, 264)) },
            kmtu("320x232 (タイトー F3)", 15.443, 58.94, 432, 262),
        ],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            // 320x232 (タイトー F3)
            Preset { band: 15, fv: Some(59), mon: Some([0.8230, -0.0440, 0.9814, -0.0368]), pll: None },
            // 288x224 (Mappy 系。16kHz も 15kHz 帯)
            Preset { band: 15, fv: Some(61), mon: Some([0.8333, -0.0599, 0.9471, -0.0441]), pll: None },
        ],
    },
    // 同一タイミングの基板もゲイン・管面・位相を独立して保存する。
    arcade_board("arcade_m62", "IREM M62（スパルタンX）", true,
        &[Clock { name: "18.432MHz", hz: 18.432e6, dividers: &[3] }],
        &[arcade_mode("256x256", 6.144e6, 384, 284)]),
    arcade_board("arcade_m62_ldrun", "IREM M62（ロードランナー）", true,
        &[Clock { name: "24MHz", hz: 24e6, dividers: &[3] }],
        &[arcade_mode("384x256", 8e6, 512, 284)]),
    arcade_board("arcade_m72", "IREM M72（R-TYPE）", true,
        &[Clock { name: "32MHz", hz: 32e6, dividers: &[4] }],
        &[arcade_mode("384x256", 8e6, 512, 284)]),
    arcade_board("arcade_mappy", "ナムコ マッピー", true,
        &[Clock { name: "18.432MHz", hz: 18.432e6, dividers: &[3] }],
        &[arcade_mode("288x224", 6.144e6, 384, 264)]),
    arcade_board("arcade_naomi", "SEGA NAOMI（分離同期）", false,
        &[Clock { name: "27MHz", hz: 27e6, dividers: &[1, 2] }],
        &[arcade_mode("640x480", 27e6, 858, 525),
          kmtu("480i", 15.734, 59.94, 858, 263)]),
    arcade_board("arcade_f3", "TAITO F3", true,
        &[Clock { name: "26.686MHz", hz: 26.686e6, dividers: &[4] }],
        &[arcade_mode("320x232", 6.6715e6, 432, 262)]),
    // 水平周期が整数ドットにならないため、2倍相当のサンプル数を整数に丸める。
    arcade_board("arcade_fx1b", "TAITO FX-1B（Gダライアス）", true,
        &[Clock { name: "53.693MHz", hz: 53.693e6, dividers: &[4] }],
        &[kmtu("Gダライアス（近似）", 15.732, 59.82, 853, 263)]),
    // MAME の segas24.cpp の値(32MHz / 2、656×424)。fV は録画の表示(57.52Hz)と合う。
    // 同期は複合同期1本。PLL は2倍の 1312 で取る(`Profile::dotclk_min`)。スキャンの前から
    // 効くように初期値にも入れる。fV は 57.5Hz で丸めが 57 / 58 に割れるので帯域で持つ
    Profile {
        presets: &[Preset { band: 24, fv: None, mon: None, pll: Some([1312, 16]) }],
        ..arcade_board("arcade_system24", "SEGA SYSTEM 24", true,
            &[Clock { name: "32MHz", hz: 32e6, dividers: &[2] }],
            &[arcade_mode("496x384", 16e6, 656, 424)])
    },
    // 達人王と魔法大作戦は、実機で 15.63kHz / 59.41Hz(= 6.75MHz / 432 / 263)。262 ラインだと
    // 59.64Hz = 60Hz の行になり、実機の信号(59Hz)で初期値が引かれない。
    // 管面は実機の持ち主が合わせて書き出した値(Viewer 1.1.5、2026-12-16)。絵の中心は
    // 録画の画面の目盛りから読んだ位置(1ラインの 0.569)とも合う
    Profile {
        presets: &[
            Preset { band: 15, fv: Some(59), mon: Some([0.8200, -0.0700, 1.0139, -0.0323]), pll: None },
        ],
        ..arcade_board("arcade_truxton2", "東亜プラン（達人王）", true,
            &[Clock { name: "27MHz", hz: 27e6, dividers: &[4] }],
            &[arcade_mode("320x240", 6.75e6, 432, 263)])
    },
    Profile {
        presets: &[
            Preset { band: 15, fv: Some(59), mon: Some([0.8000, -0.0700, 1.0139, -0.0323]), pll: None },
        ],
        ..arcade_board("arcade_mahoudai", "ライジング（魔法大作戦）", true,
            &[Clock { name: "27MHz", hz: 27e6, dividers: &[4] }],
            &[arcade_mode("320x240", 6.75e6, 432, 263)])
    },
    // ===== OUTLAW ビデオ信号ジェネレータの内蔵プリセットに合わせた機種 =====
    //
    // まどさん作の OUTLAW(取扱説明書 2026-11-27 版の 6章「内蔵プリセット」42 個)を
    // 入力3(D-SUB15、VGA から 3列→2列の変換ケーブル)で全部受けるために足した。
    // ドットクロック・fH・fV はプリセットの一覧の値で、(htotal, vtotal) はそこから
    // 逆算して整数に乗ったもの。どれも実機(元の機種)では確かめていない(OUTLAW の
    // 説明書も「MAME の設定・CRTC の値・回路図・実測などから作った推定を含む」と書いている)。
    //
    // 同期の形で入力設定が分かれる:
    //   複合同期(XOR / OR / EQ)… HSYNC に複合同期(4線、REGS_ARCADE_CSYNC と同じ)
    //   別線(SEP)             … X68000 と同じ5線(入力設定を持たず端子の代表を借りる)
    //
    // ★NTSC240P(13.5MHz・858×262)と Amiga(7.15909MHz・455×262)は fH もライン数も
    //   同じで、違いは同期の形だけ。信号からは区別できないので、自動推定はどちらかに
    //   なる。機種を手で選べば正しく取れる
    Profile {
        key: "tv_rgb",
        label: "TV (RGB 13.5MHz)",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        oscillators: &[Clock { name: "BT.601 13.5MHz", hz: 13.5e6, dividers: &[1] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        // インターレースの vtotal は MODE が報告する1フィールドの大きい方(263 / 313)
        modes: &[
            kmtu("720x240 (NTSC 240p)", 15.734, 60.05, 858, 262),
            kmtu("720x288 (PAL 288p)", 15.625, 50.08, 864, 312),
            kmtu("720x480 (NTSC 480i)", 15.734, 59.94, 858, 263),
            kmtu("720x576 (PAL 576i)", 15.625, 50.00, 864, 313),
        ],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            // 720x240 (NTSC 240p)。480i も同じ行
            Preset { band: 15, fv: Some(60), mon: Some([0.9324, -0.0594, 1.0178, -0.0229]), pll: None },
        ],
    },
    Profile {
        key: "famicom",
        label: "ファミコン",
        input_regs: REGS_ARCADE_CSYNC,
        csync: true,
        auto_pick: true,
        // PPU のドットクロックは MSX1 と同じ 21.47727/4 = 5.369MHz(OUTLAW の FAMICOM)
        oscillators: &[Clock { name: "21.47727MHz", hz: 21.477_27e6, dividers: &[4] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[kmtu("256x240", 15.746, 60.10, 341, 262)],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.8350, -0.0634, 1.0178, -0.0191]), pll: None },
        ],
    },
    Profile {
        key: "megadrive",
        label: "メガドライブ",
        input_regs: REGS_ARCADE_CSYNC,
        csync: true,
        auto_pick: true,
        oscillators: &[Clock { name: "53.693175MHz", hz: 53.693_175e6, dividers: &[8] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[kmtu("320x224 (H40)", 15.718, 59.99, 427, 262)],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.8327, -0.0574, 0.9456, -0.0243]), pll: None },
        ],
    },
    // ★メーカーの違う機種は、水晶や入力設定が同じでも別の機種にする(PC-8801 と X1、
    //   FM16β と MB-S1)。一緒にしていたときは、X1turbo の 21.47727MHz が PC-8801 の
    //   15.98kHz を htotal 1344 と説明してしまい、1:1 の 896 にならなかった
    Profile {
        key: "pc8801",
        label: "PC-8801",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        // VSYNC がラインの途中で切り替わる(OUTLAW の VS OFS 168 / 120)。5線で受ければ問題ない
        oscillators: &[
            Clock { name: "14.31818MHz", hz: 14.318_18e6, dividers: &[1] },
            Clock { name: "21.0526MHz", hz: 21.052_6e6, dividers: &[1] },
        ],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[
            kmtu("640x200 (PC-8801 / PC-8001)", 15.980, 62.42, 896, 256),
            kmtu("640x400 (ハイレゾ)", 24.826, 55.42, 848, 448),
        ],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            // 640x200
            Preset { band: 15, fv: Some(62), mon: Some([0.7937, -0.0692, 0.8681, -0.0430]), pll: None },
            // 640x400 (ハイレゾ)
            Preset { band: 24, fv: Some(55), mon: Some([0.8399, -0.0442, 0.9921, -0.0335]), pll: None },
        ],
    },
    Profile {
        key: "x1",
        label: "X1",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        // VSYNC がラインの途中で切り替わる(OUTLAW の VS OFS 184 / 88 / 152)
        oscillators: &[
            Clock { name: "14.31818MHz", hz: 14.318_18e6, dividers: &[1, 2] },
            Clock { name: "21.47727MHz", hz: 21.477_27e6, dividers: &[1] },
        ],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[
            kmtu("640x200 (80桁)", 15.980, 61.94, 896, 258),
            kmtu("320x200 (40桁)", 15.980, 61.94, 448, 258),
            kmtu("640x400 (X1turbo)", 24.858, 55.49, 864, 448),
        ],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            // 640x200 (80桁)。40桁も同じ行
            Preset { band: 15, fv: Some(62), mon: Some([0.7937, -0.0603, 0.8613, -0.0155]), pll: None },
            // 640x400 (X1turbo)
            Preset { band: 24, fv: Some(55), mon: Some([0.8243, -0.0434, 0.9921, -0.0156]), pll: None },
        ],
    },
    Profile {
        key: "fm7",
        label: "FM-7",
        input_regs: REGS_ARCADE_CSYNC,
        csync: true,
        auto_pick: true,
        oscillators: &[Clock { name: "16.128MHz", hz: 16.128e6, dividers: &[1] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[kmtu("640x200", 15.750, 60.11, 1024, 262)],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.6944, -0.0918, 0.8482, -0.0305]), pll: None },
        ],
    },
    Profile {
        key: "fm16b",
        label: "FM16β",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        oscillators: &[
            Clock { name: "16.128MHz", hz: 16.128e6, dividers: &[1] },
            Clock { name: "21.0526MHz", hz: 21.052_6e6, dividers: &[1] },
        ],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[
            kmtu("640x200", 15.750, 60.11, 1024, 262),
            kmtu("640x400", 24.366, 55.38, 864, 440),
        ],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            // 640x200
            Preset { band: 15, fv: Some(60), mon: Some([0.6944, -0.0684, 0.8482, -0.0229]), pll: None },
            // 640x400
            Preset { band: 24, fv: Some(55), mon: Some([0.8243, -0.0527, 1.0101, -0.0432]), pll: None },
        ],
    },
    Profile {
        key: "mbs1",
        label: "MB-S1",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        oscillators: &[Clock { name: "16.128MHz", hz: 16.128e6, dividers: &[1] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[kmtu("640x200 (80桁)", 15.750, 60.11, 1024, 262)],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.6944, -0.0684, 0.8561, -0.0278]), pll: None },
        ],
    },
    Profile {
        key: "fp1100",
        label: "FP-1100",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        oscillators: &[Clock { name: "15.9744MHz", hz: 15.974_4e6, dividers: &[1, 2] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[
            kmtu("640x200 (80桁)", 15.600, 59.77, 1024, 261),
            kmtu("320x200 (40桁)", 15.600, 59.77, 512, 261),
        ],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            // 640x200 (80桁)。40桁も同じ行
            Preset { band: 15, fv: Some(60), mon: Some([0.6944, -0.0605, 0.8514, -0.0211]), pll: None },
        ],
    },
    Profile {
        key: "mac128k",
        label: "Macintosh 128K",
        input_regs: &[],
        csync: false,
        auto_pick: true,
        oscillators: &[Clock { name: "15.6672MHz", hz: 15.667_2e6, dividers: &[1] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[kmtu("512x342", 22.255, 60.15, 704, 370)],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            // 512x342。22.25kHz は 24kHz 帯
            Preset { band: 24, fv: Some(60), mon: Some([0.8081, -0.1122, 1.0270, -0.0270]), pll: None },
        ],
    },
    Profile {
        key: "amiga",
        label: "Amiga",
        input_regs: REGS_ARCADE_CSYNC,
        csync: true,
        auto_pick: true,
        oscillators: &[Clock { name: "28.63636MHz", hz: 28.636_36e6, dividers: &[4] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[kmtu("320x200", 15.734, 60.05, 455, 262)],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.7814, -0.0758, 0.8482, -0.0344]), pll: None },
        ],
    },
    Profile {
        key: "c64",
        label: "Commodore 64",
        input_regs: REGS_ARCADE_CSYNC,
        csync: true,
        auto_pick: true,
        oscillators: &[Clock { name: "8.18182MHz", hz: 8.181_82e6, dividers: &[1] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Rgb15,
        modes: &[kmtu("418x235", 15.734, 59.83, 520, 263)],
        // OUTLAW のテストパターンに自動で合わせた値(90%・中央、2026-12-06 実機)
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.8932, -0.0567, 0.9940, -0.0120]), pll: None },
        ],
    },
    // --- ここから下は「配線の方式」で決まる映像ソース。選ぶと入力設定を書く ---
    //
    // pll_divide は規格で 1820(= 8fsc NTSC)に決まるので、水晶を1つ置いておけば
    // 下の推定表示もそのまま 1820 で一致する。ただし auto_pick は false。
    // 8fsc は fH 31.5kHz でも htotal 909.1 という「それらしい」候補を出すので、
    // 「自動」に混ぜるとRGB機の選択を横取りしてしまう。
    Profile {
        key: "composite",
        label: "コンポジット",
        input_regs: REGS_COMPOSITE,
        csync: false,
        auto_pick: false,
        oscillators: &[Clock {
            name: "NTSC 8fsc 28.63636MHz",
            hz: 28.636_360e6,
            dividers: &[1],
        }],
        htotal_multiple: 1,
        verified: true,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Video,
        modes: &[km("480i / 240p", 15.73, 59.94, true)],
        presets: &[],
    },
    Profile {
        key: "svideo",
        label: "S端子",
        input_regs: REGS_SVIDEO,
        csync: false,
        auto_pick: false,
        oscillators: &[Clock {
            name: "NTSC 8fsc 28.63636MHz",
            hz: 28.636_360e6,
            dividers: &[1],
        }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Video,
        modes: &[km("480i / 240p", 15.73, 59.94, true)],
        presets: &[],
    },
    Profile {
        key: "component",
        label: "コンポーネント",
        input_regs: REGS_COMPONENT,
        csync: false,
        auto_pick: false,
        oscillators: &[
            Clock { name: "BT.601 13.5MHz", hz: 13.5e6, dividers: &[1] },
            Clock { name: "BT.601 27MHz", hz: 27.0e6, dividers: &[1] },
        ],
        htotal_multiple: 1,
        verified: false,
        ycbcr: true,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Video,
        modes: &[
            km("480i / 240p", 15.73, 59.94, false),
            km("480p", 31.47, 59.94, false),
        ],
        // ★**管面の既定は、有効映像が管面の 90% に収まる値を計算で出したもの。**
        //   有効映像の位置(HSYNC / VSYNC から何ドット・何ライン後から何ドット・何ライン)
        //   から、geometry::fit_mon と同じ式で H幅 = 有効の割合 / 0.9、H位置 = 0.5 − 中心。
        //   タイミングはダミーデバイス(client/devsim/src/machines.rs)の表と同じ。
        //   推定のタイミングの機種は値も推定。実機はボードが TVP の HSOUT から数えるので、
        //   横位置がその遅れのぶんずれる
        presets: &[
            // 480i / 240p
            Preset { band: 15, fv: Some(60), mon: Some([0.9324, -0.0618, 1.0159, -0.0257]), pll: None },
            // 480p
            Preset { band: 31, fv: Some(60), mon: Some([0.9324, -0.0618, 1.0159, -0.0257]), pll: None },
        ],
    },
    // --- デジタルRGB(入力4)。TVP を通らないので入力設定は無い ---
    Profile {
        key: "pc6001mk2sr",
        label: "PC-6001mkIISR",
        input_regs: &[],
        csync: false,
        // 汎用の候補には入れない。fH が NTSC そのもの(15.734kHz)なので、
        // アナログ端子の汎用に混ぜるとコンポジット系の値と区別が付かない
        auto_pick: false,
        // ★**実機も回路図も無いまま書いた予想。** 裏を取ったら verified を立て、
        //   違っていたら直すこと。
        //
        //   根拠は「コンポジット出力を持つ機種は NTSC 準拠でないと成立しない」の
        //   1点だけで、PC-8001 と同じ推論(gateware/retrocastx_drgb.py)。
        //   ドットクロックを NTSC 副搬送波の4倍 14.31818MHz と置くと:
        //
        //     SR の 640ドット系 … 14.31818MHz /1  htotal 910 → fH 15.734kHz
        //     SR の 320ドット系 … 14.31818MHz /2  htotal 455 → 同
        //     mkII 互換(MC6847 の 256x192)… 7.15909MHz で htotal 455 → 同
        //
        //   どのモードも fH は同じなので、取り込み側の設定は htotal の違いだけ。
        //   vtotal は 262(ノンインタレースの NTSC、fV 60.05Hz)と見ている。
        //   **デジタルRGB(RGBI)出力であることも予想**で、ここが違えば端子ごと変わる。
        oscillators: &[Clock {
            name: "14.31818MHz (予想)",
            hz: 14.318_18e6,
            dividers: &[1, 2],
        }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        // ★**PC-6001 系の15色**(4本目の線は RGBI の I ではなく、専用ディスプレイの
        //   表を切り替える色相制御)。専用ディスプレイの無い 8色の繋ぎ方なら Viewer で
        //   「8色」に選び直す
        palette: crate::palette::Palette::Pc6001,
        port: Port::Digital,
        modes: &[km("640x200 / 320x200", 15.73, 60.05, false)],
        // ★**表示期間も予想**(devsim の machines.rs と同じ値)。910 中 150〜790、
        //   262 ライン中 30〜230 を管面の 90% に。320 ドット系(455 中 75〜395)も同じ比
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.7814, -0.0165, 0.8482, 0.0038]), pll: None },
        ],
    },
    // ★**ここから下の2機種は、色の方式の動きを確かめるために足したもの。**
    //   どちらも実機で裏を取っていない(verified: false)。値は devsim の machines.rs と同じ
    Profile {
        key: "pc8801_15k",
        label: "PC-8801 (15kHz)",
        input_regs: &[],
        csync: false,
        auto_pick: false,
        // ★**予想。** PC-8001 と同じく NTSC 副搬送波の4倍 14.31818MHz、htotal 912 と置いた
        oscillators: &[Clock {
            name: "14.31818MHz (予想)",
            hz: 14.318_18e6,
            dividers: &[1],
        }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        // 8色の機種(I の線が無い)
        palette: crate::palette::Palette::Rgb8,
        port: Port::Digital,
        modes: &[km("640x200", 15.70, 59.9, false)],
        // 管面の 90%(上の機種と同じ式)。912 中 140〜780、262 ライン中 30〜230
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.7797, -0.0044, 0.8482, 0.0038]), pll: None },
        ],
    },
    Profile {
        key: "ibmcga",
        label: "IBM PC (CGA)",
        input_regs: &[],
        csync: false,
        auto_pick: false,
        // CGA は 14.31818MHz、1ライン 912 ドット(CRTC の R0 = 113 文字 × 8)、262 ライン
        oscillators: &[Clock {
            name: "14.31818MHz",
            hz: 14.318_18e6,
            dividers: &[1],
        }],
        htotal_multiple: 8,
        verified: false,
        ycbcr: false,
        // RGBI 16色(暗い黄色を茶色にするモニタもあるが、ここでは CGA の素の16色)
        palette: crate::palette::Palette::Rgbi16,
        port: Port::Digital,
        modes: &[km("640x200 / 320x200", 15.70, 59.9, false)],
        // 管面の 90%(上の機種と同じ式)。912 中 136〜776(320 ドット系は 456 中 68〜388)、
        //   262 ライン中 30〜230
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.7797, 0.0, 0.8482, 0.0038]), pll: None },
        ],
    },
    // ★**実基板では未確認。** タイトーのスペースインベーダー(カラー版 / Part II)と、
    //   同じ基板の系統(ルナレスキューなど)。R/G/B が各1本の8色で、複合同期を
    //   HS に入れる(ゲートウェアが VSYNC を取り出す。VS は空けておく)。
    //   タイミングは MAME の mw8080bw(19.968MHz / 4、320 ドット × 262 ライン、有効
    //   256 × 224)。同期の混ぜ方・極性・出力の電圧は MAME からは分からない。
    //   2枚目の基板を信号源にした試験(gateware/retrocastx_drgb_gen.py の invaders)では
    //   OR / XOR とも映った。初期の白黒基板はコンポジットなので、ここでは受けられない
    Profile {
        key: "arcade_invaders",
        label: "インベーダー系 (カラー基板)",
        input_regs: &[],
        csync: false,
        auto_pick: false,
        oscillators: &[Clock { name: "19.968MHz", hz: 19.968e6, dividers: &[4] }],
        htotal_multiple: 1,
        verified: false,
        ycbcr: false,
        palette: crate::palette::Palette::Rgb8,
        port: Port::Digital,
        modes: &[arcade_mode("256x224", 4.992e6, 320, 262)],
        // 管面の 90%(上の機種と同じ式)。320 中 48〜304。縦は複合同期で VSYNC に
        // 気づくのが1ライン遅れるぶんを入れて、262 ライン中 25〜249
        presets: &[
            Preset { band: 15, fv: Some(60), mon: Some([0.8889, -0.0500, 0.9500, -0.0229]), pll: None },
        ],
    },
];

/// 自動推定で「その機種のモードの近く」とみなす fH の幅(相対)。ドットクロックの
/// ずれ(VESA の許容 ±0.5%)や、モード表の丸めより十分広く、帯域(15/24/31kHz…)の
/// 間隔より十分狭い
pub const AUTO_MODE_NEAR: f64 = 0.02;

impl Profile {
    /// fH の近く(±2%)に、この機種のモード表のモードがあるか。
    ///
    /// ★**自動推定(機種の提案・全機種から選ぶとき)はこれで絞る。** 水晶表は fH が
    ///   整数の htotal に乗るかしか見ないので、その機種が出さない帯域でもたまたま
    ///   乗ることがある。VGA互換の 28.322MHz/2 は MSX の 15.699kHz を htotal 902 と
    ///   説明してしまい、VGA互換を確認済み(verified)にしたら MSX より上に来た
    ///   (それまでは未確認なので順位で負けていただけ)。VGA互換は 15kHz の画面を
    ///   出さないので、そこで候補に入ること自体がおかしい
    pub fn has_mode_near(&self, fh_hz: f64) -> bool {
        self.modes.iter().any(|m| (fh_hz / (m.fh_khz * 1e3) - 1.0).abs() <= AUTO_MODE_NEAR)
    }

    /// この映像ソースが要求する伝送形式。`input_regs` が持っていなければ None。
    ///
    /// ボードが返してくる pixfmt と突き合わせると「電源を入れ直して設定が消えた」
    /// のが分かる。ビットストリームはフラッシュに残るが、TVPのレジスタは消える。
    /// pll_divide が規格で決まっていて、Viewer の推定・帯域ごとの復元・スキャンで
    /// 動かしてはいけないソースか(コンポジット/S端子/コンポーネント)。
    pub fn pll_fixed(&self) -> bool {
        self.ycbcr || self.pixfmt() == Some(proto::PIXFMT_YC8)
    }

    /// 伝送形式が**この値でないと絵にならない**か。RGB 機は RGB555 でも RGB888 でも
    /// 見られるが、YC8(復調に生の8bitが要る)とコンポーネント(色差を8bitで要る)は違う。
    pub fn needs_exact_pixfmt(&self) -> bool {
        self.pll_fixed()
    }

    /// ボードがいま流している伝送形式 `have` で、このソースが絵になるか。
    /// 伝送形式を持たないソース(入力設定を書かない推定用)は何でも可とする。
    pub fn pixfmt_ok(&self, have: u8) -> bool {
        match self.pixfmt() {
            None => true,
            Some(want) if self.needs_exact_pixfmt() => {
                have == want || Some(have) == self.compact_pixfmt()
            }
            Some(_) => matches!(have, proto::PIXFMT_RGB888
                                    | proto::PIXFMT_RGB555
                                    | proto::PIXFMT_RGB565),
        }
    }

    /// 帯域を減らした代わりの伝送形式(ボードが CAP_COMPACT を持つときに使う)。
    ///
    /// コンポジットは CVBS だけ(1B/px)、コンポーネントは YCbCr 4:2:2(2B/px)。
    /// S端子は Y と C の両方が要るので YC8 のまま
    pub fn compact_pixfmt(&self) -> Option<u8> {
        if self.ycbcr {
            Some(proto::PIXFMT_YCC422)
        } else if self.key == "composite" {
            Some(proto::PIXFMT_CVBS8)
        } else {
            None
        }
    }

    /// ボードへ書く伝送形式。`compact` はボードが CAP_COMPACT を持つか
    pub fn pixfmt_for(&self, compact: bool) -> Option<u8> {
        if compact {
            self.compact_pixfmt().or(self.pixfmt())
        } else {
            self.pixfmt()
        }
    }

    /// 送出範囲の固定(開始画素, 画素数)。コンポーネントだけ。
    ///
    /// ★**1ラインを1パケットに収めるための値。** 2B/px で1パケットに入るのは
    ///   724画素。BT.601 の有効画素は 122〜842 なので、112 から 724画素送ると
    ///   バックポーチの終わり 8サンプル(黒の基準を測る)と有効画素 714 が入る。
    ///   削れる右端 6画素は普通のモニタではオーバースキャンで見えない
    pub fn send_window(&self) -> Option<(u32, u32)> {
        self.ycbcr.then_some((112, 724))
    }

    pub fn pixfmt(&self) -> Option<u8> {
        self.input_regs
            .iter()
            .find(|(k, _, _)| *k == proto::CFG_KEY_PIXFMT)
            .map(|(_, v, _)| *v as u8)
    }
}

pub fn by_key(key: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.key == key)
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub htotal: i32,
    pub f_dot: f64,
    pub label: String,
    /// 整数からのずれ[カウント]
    pub residual: f64,
    pub multiple_ok: bool,
    /// 実際に設定する値(TVPの下限を満たすよう整数倍した後)
    pub pll_divide: i32,
    /// 何倍にしたか(1なら1サンプル=1ドット)
    pub oversample: i32,
}

impl Candidate {
    /// 相対周波数誤差。どの水晶から来たかを見分けるのはこちら。
    ///
    /// 残差[カウント]は htotal に比例するので、同じ水晶の分周違い
    /// (276/552/1104/2208)を比べると小さい方が必ず良く見えてしまい、選定に
    /// 使えない。残差/htotal にすると分周に依らない量になり、水晶が合っていれば
    /// 同じ値(実測 3.2e-5)、違う水晶なら桁で外れる(1.6e-4)。
    pub fn rel_err(&self) -> f64 {
        self.residual / (self.htotal.max(1) as f64)
    }
}

/// fH[Hz] から htotal 候補を出す。
///
/// `max_residual` は「整数からどれだけ離れていても候補に残すか」[カウント]。
/// fH の測定誤差(±1Hz)が htotal に効く量は htotal/fH なので、31.5kHz なら
/// 0.035程度。0.15 は4倍以上の余裕。
pub fn candidates(p: &Profile, fh_hz: f64, max_residual: f64, max_pll: i32) -> Vec<Candidate> {
    let mut out = Vec::new();
    if !(fh_hz > 0.0) {
        return out;
    }
    for osc in p.oscillators {
        let (name, f) = (osc.name, osc.hz);
        for d in osc.dividers {
            let f_dot = f / (*d as f64);
            let ht = f_dot / fh_hz;
            let n = ht.round();
            if !(n >= 8.0) || n > 1.0e6 {
                continue;
            }
            let residual = (ht - n).abs();
            if residual > max_residual {
                continue;
            }
            let n = n as i32;
            // TVPの下限を満たす最小の整数倍にする。オーバーサンプリングなので
            // 情報は失われず、8の倍数のままでもある(15kHz 512x512 の 1:1 は
            // 608 = 9.7MHz で下限割れなので、2倍の1216を使う)
            let (mut pll, mut over) = (n, 1);
            while f_dot * (over as f64) < p.dotclk_min() && pll * 2 <= max_pll {
                pll *= 2;
                over *= 2;
            }
            if pll < PLL_MIN || pll > max_pll {
                continue;
            }
            out.push(Candidate {
                htotal: n,
                f_dot,
                label: if *d == 1 {
                    name.to_string()
                } else {
                    format!("{name}/{d}")
                },
                residual,
                multiple_ok: n % p.htotal_multiple == 0,
                pll_divide: pll,
                oversample: over,
            });
        }
    }
    out.sort_by(|a, b| {
        (a.multiple_ok == b.multiple_ok)
            .then_some(std::cmp::Ordering::Equal)
            .unwrap_or_else(|| b.multiple_ok.cmp(&a.multiple_ok))
            .then(a.rel_err().partial_cmp(&b.rel_err()).unwrap())
            .then(b.pll_divide.cmp(&a.pll_divide))
    });
    out
}

/// 簡易スキャンの候補で「同じ水晶の一族」とみなす相対誤差の上限。いちばん良い候補 `lo` の3倍。
///
/// ★**ただし fH の測定誤差(±1Hz)より細かくは分けない。** 相対誤差がそれ以下の
///   差は測定の揺れで入れ替わる。VESA の 1024x768@75(78.75MHz、htotal 1312)は
///   fH が 1Hz ずれると相対誤差 1.7e-5 になり、たまたま整数に近い 50MHz の
///   htotal 833(2.4e-6)に7倍負けて候補から消えていた。下限は 1.2/fH
///   (±1Hz に2割の余裕)。X68000 の 15.98kHz で別の水晶(69.552/4、9.2e-5)を
///   落とす判断は、下限 7.5e-5 より上なので変わらない。
fn family_tol(lo: f64, fh_hz: f64) -> f64 {
    (lo * 3.0).max(1.2 / fh_hz).max(1e-9)
}

/// いちばん確からしい候補を1つ返す。
///
/// 選び方は2段構え:
///
/// 1. 相対誤差でどの水晶かを決める。正しい水晶の分周違いは相対誤差が同じ値に
///    揃うので、これで一族が分かる
/// 2. その一族の中で「ラインバッファに収まる最大の pll_divide」を採る
///
/// 2. の向きが重要。真の htotal より小さい値を選ぶとドットを取りこぼす
/// (1104が正解のときに552を選ぶと1ドットおきにしか読まない = 破壊的)のに対し、
/// 大きい値は単なる整数倍オーバーサンプルで情報は失われない。だから迷ったら
/// 大きい側へ倒す。上限はラインバッファ幅。
pub fn best(p: &Profile, fh_hz: f64) -> Option<Candidate> {
    let cs = candidates(p, fh_hz, 0.15, LINE_BUFFER_W);
    if cs.is_empty() {
        return None;
    }
    let any_mult = cs.iter().any(|c| c.multiple_ok);
    let pool: Vec<&Candidate> = cs.iter().filter(|c| !any_mult || c.multiple_ok).collect();
    let lo = pool.iter().map(|c| c.rel_err()).fold(f64::INFINITY, f64::min);
    // 同じ水晶から来たものだけに絞る。相対誤差は桁で分かれるので3倍で十分切れる。
    // ★ここには測定誤差の下限(`family_tol`)を入れない。入れると FM TOWNS / PC-9801 の
    //   ように水晶が多い機種で、測定誤差の範囲で並ぶ別の水晶の大きい値を採ってしまう。
    //   取りこぼしの心配は簡易スキャンの候補(`scan_candidates`)の側で受ける
    pool.iter()
        .filter(|c| c.rel_err() <= (lo * 3.0).max(1e-9))
        .max_by_key(|c| c.pll_divide)
        .map(|c| (*c).clone())
}

/// `pll` で取り込んでいるとき、1ドットが何サンプルになりうるか(同じ水晶の一族から。昇順)。
///
/// X68000 の 15.98kHz は 256 ドット(38.864/8、304×4)も 512 ドット(/4、608×2)も
/// pll が 1216 で、fH からはどちらか決まらない。MSX も 342×4 と 684×2 が同じ 1368
pub fn oversamples_for_pll(p: &Profile, fh_hz: f64, pll: i32) -> Vec<u32> {
    let cs = candidates(p, fh_hz, 0.15, LINE_BUFFER_W);
    let any_mult = cs.iter().any(|c| c.multiple_ok);
    let pool: Vec<&Candidate> = cs.iter().filter(|c| !any_mult || c.multiple_ok).collect();
    let lo = pool.iter().map(|c| c.rel_err()).fold(f64::INFINITY, f64::min);
    let mut v: Vec<u32> = pool.iter()
        .filter(|c| c.rel_err() <= (lo * 3.0).max(1e-9) && c.pll_divide == pll)
        .map(|c| c.oversample.max(1) as u32)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// 簡易スキャンが測る1点。
///
/// ★**htotal と pll_divide を別々に持つのが要点。** TVPのピクセルクロック下限
///   12MHz のせいで、両者は一致しないことがある。X68000の高解像度256x256は
///   ドットクロック 11.592MHz・htotal 368 で、そのまま設定すると下限を割るので
///   pll_divide は2倍の 736 にする(整数倍なので位相ロックし、情報は落ちない)。
///
///   スキャン中に占有率から推定できるのは**入力の htotal の方**で、pll_divide の
///   方ではない。設定値 P で測った占有率は「真の htotal H ÷ P」になるので
///   P×占有率 = H。ここを取り違えると、下限で強制的に2倍オーバーサンプルに
///   なる帯域(X68000の15kHz)で必ず1段下へ降り過ぎる。
#[derive(Clone, Debug)]
pub struct ScanPoint {
    /// 入力の水平トータル[ドット]。占有率から推定するのはこちら
    pub htotal: u32,
    /// 実際に設定する値
    pub pll_divide: u32,
    /// pll_divide / htotal。1なら1サンプル=1ドット
    pub oversample: u32,
}

/// 「簡易スキャン」の探索空間。**この fH で実在しうるモードの全部**を、
/// htotal の小さい順に返す。
///
/// `best()` との違いは、1つに絞らないこと。fH だけでは決まらないからで、
/// X68000 の 31.5kHz がそのまま例になる:
///
/// ```text
///     69.552/2 = 34.776MHz  htotal 1104 → pll 1104      768x512 / 1024x848
///     69.552/3 = 23.184MHz  htotal  736 → pll  736      512x512(高解像度)
///     69.552/4 = 17.388MHz  htotal  552 → pll  552      HRL=1(下記)
///     69.552/6 = 11.592MHz  htotal  368 → pll  736 (×2) 256x256(高解像度)
/// ```
///
/// どれも fH は 31.500kHz ちょうどで、信号だけからは見分けられない。`best()` は
/// 「迷ったら大きい側」で 1104 を返すので、実際が 736 なら 1.5倍オーバーサンプルの
/// ままになり、隣のドットが混ざる。**この4点(設定値としては552/736/1104の3通り)
/// だけを絵で測って選ぶ**のが簡易スキャン。フルスキャンが8刻みで数十点を舐めるのに
/// 対し、原理的にこれで足りる。
///
/// 5つめの 69.552/8 = 8.694MHz は htotal 276 になるが、**8の倍数でないので落ちる**
/// (276 = 34.5カラム。X68000のCRTCは水平トータルをカラム=8ドット単位で持つので
/// 設定できない)。`htotal_multiple` の制約がここで効いている。
///
/// 552 は標準の CRTMOD には出てこない(HRL=1 で /4 になったうえで水平トータルが
/// 69カラムのとき)が、CRTCのレジスタは自由に書けるので候補には残す。粒度を
/// 満たす=信号を説明できる以上、除く根拠が無い。
///
/// htotal が同じ点はまとめる(同じモードを別の水晶で説明しただけ)。pll_divide が
/// 同じでも htotal が違う点(上の 736 と 368)は**残す**。設定値は同じでも
/// 「1:1なのか2倍オーバーサンプルなのか」が違い、最後の判定に効く。
pub fn scan_candidates(p: &Profile, fh_hz: f64) -> Vec<ScanPoint> {
    let cs = candidates(p, fh_hz, 0.15, LINE_BUFFER_W);
    // 粒度(X68000なら8の倍数)を満たすものがあるなら、満たさないものは捨てる。
    // best() と同じ判断。粒度を満たさない候補は「たまたま整数に近かった」だけ
    let any_mult = cs.iter().any(|c| c.multiple_ok);
    let pool: Vec<&Candidate> = cs.iter().filter(|c| !any_mult || c.multiple_ok).collect();
    // ★**水晶の一族で絞る。`best()` と同じ判断をここでもやる。**
    //
    //   相対誤差(残差÷htotal)は分周比に依らない量なので、正しい水晶から来た
    //   候補は同じ値に揃い、違う水晶なら桁で外れる。これを捨てると測る必要の
    //   無い候補が混ざる。実例: X68000の15.98kHz は
    //
    //       38.864/4 → htotal  608(相対誤差 1.2e-6)… 正解。pll は×2の1216
    //       69.552/4 → htotal 1088(相対誤差 9.2e-5)… 80倍悪い。別の水晶
    //
    //   1088 は8の倍数なので粒度では落ちず、しかも 608 とは倍率が半端(1.79倍)。
    //   絵で測って見分けるのは難しいのに、信号の側では80倍の差で決着している。
    //   絞ると 15.98kHz の候補は pll 1216 の1通りだけになり、測らずに確定する。
    let lo = pool.iter().map(|c| c.rel_err()).fold(f64::INFINITY, f64::min);
    let mut v: Vec<ScanPoint> = pool
        .iter()
        .filter(|c| c.rel_err() <= family_tol(lo, fh_hz))
        .map(|c| ScanPoint {
            htotal: c.htotal as u32,
            pll_divide: c.pll_divide as u32,
            oversample: c.oversample as u32,
        })
        .collect();
    v.sort_by_key(|s| s.htotal);
    v.dedup_by_key(|s| s.htotal);
    v
}

/// タイミング表の fH 許容(相対)。VESA のドットクロック許容 ±0.5% と同じ
pub const TABLE_FH_TOL: f64 = 0.005;

/// タイミング表のあるモード(`KnownMode::timing`)を、ライン数と fH で引く。
///
/// vtotal(MODE の値)が表と一致し、fH が公称の ±0.5% 以内なら、表の htotal を
/// 候補にする。ドットクロックが公称からずれた機器でも当たる(`timing` の説明)。
/// 複数当たれば fH がいちばん近いもの。vtotal が 0(不明)なら引かない
pub fn table_match(p: &Profile, fh_hz: f64, vtotal: u32) -> Option<Candidate> {
    if vtotal == 0 || !(fh_hz > 0.0) {
        return None;
    }
    table_matches(p, fh_hz, vtotal).into_iter().max_by_key(|c| c.pll_divide)
}

/// タイミング表で当たるモードを全部(fH が近い順)。同じ fH・ライン数でドットクロック
/// だけ違うモード(VGA の 720x400 と 640x400、MSX1 と MSX2)は複数当たる
fn table_matches(p: &Profile, fh_hz: f64, vtotal: u32) -> Vec<Candidate> {
    if vtotal == 0 || !(fh_hz > 0.0) {
        return Vec::new();
    }
    let off = |m: &KnownMode| (fh_hz / (m.fh_khz * 1e3) - 1.0).abs();
    let mut hits: Vec<(&KnownMode, (u32, u32))> = p.modes.iter()
        .filter_map(|m| m.timing.map(|t| (m, t)))
        .filter(|(m, (_, vt))| *vt == vtotal && off(m) <= TABLE_FH_TOL)
        .collect();
    hits.sort_by(|(a, _), (b, _)| off(a).partial_cmp(&off(b)).unwrap());
    hits.into_iter()
        .map(|(m, (ht, _))| {
            let f_dot = fh_hz * ht as f64;
            let (mut pll, mut over) = (ht as i32, 1);
            while f_dot * (over as f64) < p.dotclk_min() && pll * 2 <= LINE_BUFFER_W {
                pll *= 2;
                over *= 2;
            }
            Candidate {
                htotal: ht as i32,
                f_dot,
                label: format!("{}(表)", m.name),
                residual: 0.0,
                multiple_ok: true,
                pll_divide: pll,
                oversample: over,
            }
        })
        .collect()
}

/// タイミング表で、fH とライン数が同じで htotal が違うモードが2つ以上当たるか。
/// 当たるなら、信号からはどのモードか決められない(MSX1 と MSX2、40桁と 80桁)
pub fn table_twins(p: &Profile, fh_hz: f64, vtotal: u32) -> bool {
    let mut hts: Vec<u32> = p.modes.iter()
        .filter_map(|m| m.timing.map(|t| (m, t)))
        .filter(|(m, (_, vt))| {
            *vt == vtotal && (fh_hz / (m.fh_khz * 1e3) - 1.0).abs() <= TABLE_FH_TOL
        })
        .map(|(_, (ht, _))| ht)
        .collect();
    hts.sort_unstable();
    hts.dedup();
    hts.len() > 1
}

/// `best` の、ライン数も使う版。タイミング表に当たればそれを、無ければ水晶表から。
///
/// ★**ライン数で引けなくても、fH だけで表の答えが1つに決まるならそれを使う。**
///   機種を切り替えた直後は、ボードの MODE のライン数がまだ前のモードの値のまま
///   (何フレームか続いてから更新する)ことがある。PC-8801(15.98kHz・256 ライン)に
///   切り替えた直後にメガドライブの 262 が残っていて表を引けず、水晶表に落ちて
///   X1turbo の 21.47727MHz による htotal 1344 を採った(1:1 は 896、2026-12-05)。
///   fH が表の公称の ±0.5% に入るモードが全部同じ pll になるなら(X1 の 80桁 896 と
///   40桁 448×2)、ライン数を待たずに決まる。pll が割れるとき(VGA の 640x480 の 800
///   と 720x400 の 900)は水晶表に落とす
pub fn best_vt(p: &Profile, fh_hz: f64, vtotal: u32) -> Option<Candidate> {
    table_match(p, fh_hz, vtotal)
        .or_else(|| table_match_fh_only(p, fh_hz))
        .or_else(|| best(p, fh_hz))
}

/// ライン数を見ずに fH だけでタイミング表を引く。当たったモードの pll が全部同じとき
/// だけ、そのうち fH がいちばん近いものを返す
fn table_match_fh_only(p: &Profile, fh_hz: f64) -> Option<Candidate> {
    let hits: Vec<Candidate> = p.modes.iter()
        .filter_map(|m| m.timing.map(|(_, vt)| (m, vt)))
        .filter(|(m, _)| (fh_hz / (m.fh_khz * 1e3) - 1.0).abs() <= TABLE_FH_TOL)
        .filter_map(|(_, vt)| table_match(p, fh_hz, vt))
        .collect();
    let first = hits.first()?;
    hits.iter().all(|c| c.pll_divide == first.pll_divide).then(|| first.clone())
}

/// `scan_candidates` の、ライン数も使う版。タイミング表に当たれば、その1点だけ
/// (位相だけ詰めればよい)
pub fn scan_candidates_vt(p: &Profile, fh_hz: f64, vtotal: u32) -> Vec<ScanPoint> {
    let hits = table_matches(p, fh_hz, vtotal);
    if hits.is_empty() {
        return scan_candidates(p, fh_hz);
    }
    // pll が割れるとき(VGA 70Hz の 900 と 800)は両方を候補にして、簡易スキャンが
    // 過剰サンプルの証拠を見て下りる。pll が同じなら1点(位相だけ詰める)
    let mut v: Vec<ScanPoint> = hits.iter().map(|c| ScanPoint {
        htotal: c.htotal as u32,
        pll_divide: c.pll_divide as u32,
        oversample: c.oversample as u32,
    }).collect();
    v.sort_by_key(|s| s.htotal);
    v.dedup_by_key(|s| s.pll_divide);
    v
}

/// 機種の並びの中から、タイミング表に当たるものを fH がいちばん近い順に1つ選ぶ。
///
/// ★**最初に当たった機種を採ってはいけない。** 表の許容は ±0.5%(ずれたドットクロック
///   のため)なので、MSX の 15.699kHz は NTSC 240p(15.734kHz、0.22% 違い)の表にも
///   当たり、ライン数も同じ 262 で、並びの先にある TV を選んでいた。fH の測定は
///   ±1Hz なので、近い方を採れば見分けられる
fn closest_table_match(ps: impl Iterator<Item = &'static Profile>, fh_hz: f64, vtotal: u32)
                       -> Option<(&'static Profile, Candidate)> {
    let off = |c: &Candidate| ((c.f_dot / c.htotal.max(1) as f64) / fh_hz - 1.0).abs();
    // デジタルRGB の機種は、アナログの端子の候補に混ぜないために auto_pick を外してある
    ps.filter(|p| p.auto_pick || p.port == Port::Digital)
        .filter_map(|p| table_match(p, fh_hz, vtotal).map(|c| (p, c)))
        .min_by(|a, b| {
            let mode_off = |(p, c): &(&Profile, Candidate)| {
                // 表の公称 fH との差(Candidate の f_dot は実測の fH から作るので使えない)
                p.modes.iter()
                    .filter(|m| m.timing.map(|t| t.0 as i32) == Some(c.htotal))
                    .map(|m| (fh_hz / (m.fh_khz * 1e3) - 1.0).abs())
                    .fold(f64::INFINITY, f64::min)
            };
            mode_off(a).partial_cmp(&mode_off(b)).unwrap()
                .then(off(&a.1).partial_cmp(&off(&b.1)).unwrap())
        })
}

/// `estimate` の、ライン数も使う版。その端子の機種のタイミング表に当たれば優先する
pub fn estimate_vt(port: Port, fh_hz: f64, vtotal: u32)
                   -> Option<(&'static Profile, Candidate)> {
    closest_table_match(port.profiles(), fh_hz, vtotal)
        .or_else(|| estimate(port, fh_hz))
}

/// `best_over_all` の、ライン数も使う版
pub fn best_over_all_vt(fh_hz: f64, vtotal: u32) -> Option<(&'static Profile, Candidate)> {
    closest_table_match(PROFILES.iter().filter(|p| p.port.uses_tvp()), fh_hz, vtotal)
        .or_else(|| best_over_all(fh_hz))
}

/// 端子 `port` を「汎用」で受けるときの、いちばん確からしい機種と設定。
///
/// アナログの2つの端子は全機種から探す。デジタルRGB は自分の端子の機種だけから
/// 探す(アナログの機種の水晶は TVP の下限に合わせて倍にした値になるし、
/// デジタルRGB を出さない機種を候補にしても意味が無い)
pub fn best_generic_vt(port: Port, fh_hz: f64, vtotal: u32)
                       -> Option<(&'static Profile, Candidate)> {
    if port != Port::Digital {
        return best_over_all_vt(fh_hz, vtotal);
    }
    closest_table_match(port.profiles(), fh_hz, vtotal).or_else(|| {
        // クロックが同じ機種どうしは相対誤差も同じなので、並びの先のものになる。
        // ここで使うのは PLL だけなので、どれでも変わらない
        port.profiles()
            .filter(|p| p.has_mode_near(fh_hz))
            .filter_map(|p| best(p, fh_hz).map(|c| (p, c)))
            .min_by(|a, b| a.1.rel_err().partial_cmp(&b.1.rel_err()).unwrap())
    })
}

/// プロファイルを人が選ばない場合。全部試していちばん確からしいものを返す。
pub fn best_over_all(fh_hz: f64) -> Option<(&'static Profile, Candidate)> {
    let mut ranked: Vec<(&'static Profile, Candidate)> = PROFILES
        .iter()
        .filter(|p| p.auto_pick && p.has_mode_near(fh_hz))
        .filter_map(|p| best(p, fh_hz).map(|c| (p, c)))
        .collect();
    ranked.sort_by(|a, b| {
        b.1.multiple_ok
            .cmp(&a.1.multiple_ok)
            // 残差の閾値を通った時点でどちらも信号を説明できているので、
            // 相対誤差の僅差より「実機で裏を取れているか」を優先する
            .then(b.0.verified.cmp(&a.0.verified))
            .then(a.1.rel_err().partial_cmp(&b.1.rel_err()).unwrap())
    });
    ranked.into_iter().next()
}

#[cfg(test)]
mod compact_tests {
    use super::*;

    /// 帯域を減らす形式は、コンポジットが CVBS8、コンポーネントが YCC422 +
    /// 送出範囲の固定。S端子は C が要るので YC8 のまま。古いボードには従来の形式
    #[test]
    fn compact_formats_follow_the_source() {
        let p = |k| by_key(k).unwrap();
        assert_eq!(p("composite").pixfmt_for(true), Some(proto::PIXFMT_CVBS8));
        assert_eq!(p("composite").pixfmt_for(false), Some(proto::PIXFMT_YC8));
        assert_eq!(p("svideo").pixfmt_for(true), Some(proto::PIXFMT_YC8));
        assert_eq!(p("component").pixfmt_for(true), Some(proto::PIXFMT_YCC422));
        assert_eq!(p("component").pixfmt_for(false), Some(proto::PIXFMT_RGB888));
        // 1ラインが1パケット(2B/px で 724画素)に収まる範囲
        assert_eq!(p("component").send_window(), Some((112, 724)));
        assert_eq!(p("composite").send_window(), None);
        // どちらの形式で流れていても絵になる(警告を出さない)
        assert!(p("component").pixfmt_ok(proto::PIXFMT_RGB888));
        assert!(p("component").pixfmt_ok(proto::PIXFMT_YCC422));
        assert!(p("composite").pixfmt_ok(proto::PIXFMT_CVBS8));
        assert!(!p("svideo").pixfmt_ok(proto::PIXFMT_CVBS8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// X68000の31.5kHz帯は**1つの fH に5つのモードが乗っている**。
    ///
    /// XEiJ の CRTC.java から起こしたドットクロック表がそのまま出てくるかを見る。
    /// ここが縮んだら簡易スキャンが選べる範囲が縮んだということで、
    /// 「そのモードでは1.5倍オーバーサンプルのまま」になる。
    #[test]
    fn x68000_31khz_scan_covers_every_mode() {
        let p = by_key("x68000").unwrap();
        let got: Vec<(u32, u32, u32)> = scan_candidates(p, 31500.0)
            .iter()
            .map(|s| (s.htotal, s.pll_divide, s.oversample))
            .collect();
        // (htotal, pll_divide, oversample)
        //   368 = 69.552/6 (高解像度256x256)  11.592MHz は12MHz未満なので×2
        //   552 = 69.552/4 (HRL=1)
        //   736 = 69.552/3 (高解像度512x512)
        //  1104 = 69.552/2 (768x512 / 1024x848)
        //
        // 69.552/8 = 8.694MHz の htotal 276 は**8の倍数でないので落ちる**
        // (34.5カラムはCRTCに設定できない)。落ちるのが正しい
        assert_eq!(
            got,
            vec![(368, 736, 2), (552, 552, 1), (736, 736, 1), (1104, 1104, 1)],
            "31.5kHzの候補が変わった"
        );
        assert!(
            scan_candidates(p, 31500.0).iter().all(|s| s.htotal % 8 == 0),
            "8の倍数でない htotal が混ざった"
        );
    }

    /// **VGAモード(50.3498MHz)を説明できること。**
    ///
    /// 50.3498MHz の水晶は X68000 Compact(IPLROM 1.2)で追加されたもので、
    /// これが表に無いと fH 31.469kHz が「説明できない fH」になる(実際になっていた)。
    /// 候補は1つだけなので、簡易スキャンは測らずに確定して位相だけ詰める。
    #[test]
    fn x68000_vga_mode_is_explained() {
        let p = by_key("x68000").unwrap();
        let c = best(p, 31469.0).expect("VGAモードの候補が無い");
        assert_eq!(c.pll_divide, 800, "選んだのは {}", c.pll_divide);
        assert_eq!(c.htotal, 800);
        assert_eq!(c.oversample, 1);
        let sc = scan_candidates(p, 31469.0);
        assert_eq!(sc.len(), 1, "VGAは候補1つのはず: {sc:?}");
    }

    /// 15kHz帯は**TVPの下限12MHzで強制的に過剰サンプルになる**帯域。
    ///
    /// 真の htotal は 608(38.864/4 = 9.716MHz)なので、pll_divide は2倍の1216。
    /// ★このとき 69.552/4 = 17.388MHz も htotal 1088 で8の倍数なので粒度では
    ///   落ちないが、相対誤差が 9.2e-5 と正解(1.2e-6)より80倍悪い。**水晶の
    ///   一族で絞る**ので候補から外れ、結果として設定値は1216の1通りだけになる。
    ///   絵で見分けるのが難しい半端な倍率(1088/608 = 1.79倍)の相手を、
    ///   信号の側で決着させている。
    #[test]
    fn x68000_15khz_scan_is_a_single_setting() {
        let p = by_key("x68000").unwrap();
        let sc = scan_candidates(p, 15980.0);
        assert!(
            sc.iter().all(|s| s.pll_divide == 1216),
            "15kHzの候補に別の設定値が混ざった: {sc:?}"
        );
        let truth = sc.iter().find(|s| s.htotal == 608).expect("htotal 608 が無い");
        assert_eq!(truth.oversample, 2);
        assert!(
            !sc.iter().any(|s| s.htotal == 1088),
            "別の水晶(69.552/4)の候補が残っている: {sc:?}"
        );
    }

    /// 簡易スキャンの降り方の再現。
    ///
    /// 判定は**位相感度**(同じ設定値での鮮鋭度の最悪÷最良)で、1:1のときだけ
    /// 小さくなる。ここでは「設定値が真の htotal と一致するときだけ感度が立つ」と
    /// 置いて、htotal の大きい方から降りるループを机上で回す。
    ///
    /// ★占有率(スペクトルがNyquistまで埋まる割合)では判定しない。入力の帯域が
    ///   足りない機種で破綻するため。X68000の768x512は1ドットが白の64%までしか
    ///   立たないので、正解の1104で測っても占有率は0.7程度しか出ず、
    ///   1104×0.7 = 773 から「736だ」と1段降りてしまう(実機で発生)。
    #[test]
    fn quick_scan_descends_only_on_evidence() {
        let p = by_key("x68000").unwrap();
        let mut all = scan_candidates(p, 31500.0);
        all.sort_by(|a, b| b.htotal.cmp(&a.htotal));
        // 測る順番は設定値の重複を除いたもの
        let mut ladder: Vec<&ScanPoint> = Vec::new();
        for c in &all {
            if !ladder.iter().any(|l| l.pll_divide == c.pll_divide) {
                ladder.push(c);
            }
        }
        assert_eq!(
            ladder.iter().map(|l| l.pll_divide).collect::<Vec<_>>(),
            vec![1104, 736, 552],
            "測る順番(htotal降順・設定値の重複なし)"
        );
        for &(truth_h, want) in &[(1104u32, 1104u32), (736, 736), (552, 552)] {
            let hit = ladder.iter().find(|l| l.htotal == truth_h);
            assert_eq!(
                hit.map(|l| l.pll_divide),
                Some(want),
                "真の htotal {truth_h} が候補に無い"
            );
            // 上にある候補では感度が立たない(過剰サンプル)ので素通りし、
            // 一致した点で止まる = want に着く
            let stop = ladder
                .iter()
                .find(|l| l.htotal == truth_h)
                .unwrap()
                .pll_divide;
            assert_eq!(stop, want);
        }
        // 真の htotal 368(高解像度256x256、11.592MHz)は ladder に無い。
        // 12MHzの下限で1:1にできないモードなので、どの候補でも位相感度は立たず、
        // フォールバック = 安全側の最大値(pll 1104)に戻る。1104 は 368 の
        // ちょうど3倍なので位相ロックしていて、眠いだけでドットは混ざらない。
        assert_eq!(
            ladder[0].pll_divide % 368, 0,
            "戻り先の pll {} が htotal 368 の整数倍でない(位相ロックせず混ざる)",
            ladder[0].pll_divide
        );
    }

    /// 実在しない分周は候補に出さない。
    ///
    /// 低解像度側(38.864MHz)は /4 と /8 だけで、/1 /2 /3 は存在しない
    /// (XEiJ の CRT_DIVS を見れば分かる)。実在しない値を混ぜると、他機種の
    /// fH に「それらしい」候補を出して自動選択を横取りする余地を作る。
    #[test]
    fn x68000_has_only_real_dividers() {
        let p = by_key("x68000").unwrap();
        let want: &[(&str, &[i32])] = &[
            ("69.55199MHz", &[2, 3, 4, 6, 8]),
            ("38.86363MHz", &[4, 8]),
            ("50.3498MHz", &[2]),
        ];
        assert_eq!(p.oscillators.len(), want.len());
        for (osc, (name, divs)) in p.oscillators.iter().zip(want) {
            assert_eq!(osc.name, *name);
            assert_eq!(osc.dividers, *divs, "{name} の分周比");
        }
    }

    /// 実機で確かめた3帯域。ここが崩れたら選定ロジックが壊れている。
    ///
    /// 正しい htotal の約数はすべて整数になる(1104 が正解なら 552 も 276 も
    /// 整数)ので、残差の小さい順に採ると必ず小さい方へ落ちる。実際、最初の
    /// 実装は 31.5kHz で 552、24.7kHz で 704 を選んでいた。
    #[test]
    fn x68000_three_bands() {
        let p = by_key("x68000").unwrap();
        for (fh, want) in [(31499.0, 1104), (24699.0, 1408), (15980.0, 1216)] {
            let c = best(p, fh).expect("候補なし");
            assert_eq!(c.pll_divide, want, "fH={fh} で {} を選んだ", c.pll_divide);
        }
    }

    /// MSX実機(fH 15.699kHz)。htotal 342 の4倍オーバーサンプルで 1368。
    #[test]
    fn msx_basic() {
        let p = by_key("msx").unwrap();
        let c = best(p, 15699.0).expect("候補なし");
        assert_eq!(c.pll_divide, 1368, "選んだのは {}", c.pll_divide);
        assert_eq!(c.htotal * c.oversample, 1368);
    }

    /// x68000 の15kHz(fH 15.98kHz)を msx と取り違えないこと。
    /// 両者は帯域が近いので、プロファイル自動選択がここで崩れると実害が出る。
    #[test]
    fn msx_and_x68000_15khz_are_distinguished() {
        let (p, c) = best_over_all(15980.0).expect("候補なし");
        assert_eq!(p.key, "x68000", "X68000の15kHzで {} を選んだ", p.key);
        assert_eq!(c.pll_divide, 1216);

        let (p, c) = best_over_all(15699.0).expect("候補なし");
        assert_eq!(p.key, "msx", "MSXのfHで {} を選んだ", p.key);
        assert_eq!(c.pll_divide, 1368);
    }

    /// コンポーネントは 15.7kHz(240p/480i)でも 31.5kHz(480p)でも 858 に落ちる。
    /// pll_divide を1つの値で書いているのはこの前提なので、崩れたら気づけるように。
    #[test]
    fn component_is_858_in_both_bands() {
        let p = by_key("component").unwrap();
        assert!(p.ycbcr && p.pll_fixed() && !p.auto_pick);
        assert_eq!(p.pixfmt(), Some(proto::PIXFMT_RGB888));
        for fh in [15734.0, 31469.0] {
            let c = candidates(p, fh, 0.15, LINE_BUFFER_W);
            assert!(c.iter().any(|c| c.pll_divide == 858), "fH={fh} で 858 が出ない: {c:?}");
        }
    }

    #[test]
    fn auto_picks_x68000() {
        for (fh, want) in [(31499.0, 1104), (24699.0, 1408), (15980.0, 1216)] {
            let (p, c) = best_over_all(fh).expect("候補なし");
            assert_eq!(p.key, "x68000", "fH={fh} で {} を選んだ", p.key);
            assert_eq!(c.pll_divide, want);
        }
    }

    #[test]
    fn msx_gains_are_specific_to_the_machine() {
        let gains = |machine| {
            let regs = regs_profile(Port::Rgb21, machine).unwrap();
            let values: Vec<_> = input_defaults(regs, machine).collect();
            GAIN_KEYS.map(|k| values.iter().find(|r| r.0 == k).unwrap().1)
        };
        assert_eq!(gains(Some(by_key("msx").unwrap())), [9, 0x99, 19, 19, 19]);
        assert_eq!(gains(None), [7, 0x77, 39, 33, 35]);
        assert_eq!(gains(Some(by_key(ARCADE).unwrap())), [7, 0x77, 39, 33, 35]);
    }

    #[test]
    fn x68000_gains_are_specific_to_the_machine() {
        let gains = |machine| {
            let regs = regs_profile(Port::Rgb15, machine).unwrap();
            let values: Vec<_> = input_defaults(regs, machine).collect();
            GAIN_KEYS.map(|k| values.iter().find(|r| r.0 == k).unwrap().1)
        };
        assert_eq!(gains(by_key("x68000")), [8, 0x88, 36, 34, 34]);
        assert_eq!(gains(None), [7, 0x77, 64, 61, 57]);
        for key in ["pc98", "vga", ARCADE] {
            assert_eq!(gains(Some(by_key(key).unwrap())), [7, 0x77, 64, 61, 57]);
        }
    }

    /// ★**入力設定を持つソースは全部おなじキー集合を書くこと。**
    ///
    /// 書かないキーがあると、方式を切り替えたときに前の方式の値が残る。
    /// Python側で実際にやらかしていて(RGB系で pll_divide を省いていたので
    /// composite → x68k と切り替えると 1820 が残った)、回帰試験で見つかった。
    /// 「絵は出るが様子がおかしい」形で失敗するので、目視では気づきにくい。
    #[test]
    fn all_input_modes_write_the_same_keys() {
        let sets: Vec<(&str, Vec<u16>)> = PROFILES
            .iter()
            .filter(|p| !p.input_regs.is_empty())
            .map(|p| {
                let mut ks: Vec<u16> = p.input_regs.iter().map(|(k, _, _)| *k).collect();
                ks.sort_unstable();
                (p.key, ks)
            })
            .collect();
        assert!(sets.len() >= 4, "入力設定を持つソースが足りない: {}", sets.len());
        let (first_key, first) = &sets[0];
        for (key, ks) in &sets[1..] {
            assert_eq!(
                ks, first,
                "{key} と {first_key} で書くキーが違う。\
                 足りない側は方式を切り替えたときに前の値が残る"
            );
        }
        // キーの重複も禁止(同じキーを2回書くと後勝ちで意図が消える)
        for (key, ks) in &sets {
            let mut u = ks.clone();
            u.dedup();
            assert_eq!(u.len(), ks.len(), "{key} に重複したキーがある");
        }
    }

    /// 入力MUX(19h)が v0.9.0 の系統割り当てと一致していること。
    ///
    /// ★**ここを取り違えると絵が一切出ない。** 別系統の(その方式では何も繋がって
    ///   いない)ピンを見にいくだけなので、同期も映像も来ない。実際 v0.9.0 の
    ///   bring-up でこれを踏んだ(手組み機の値 0xAA/0x6A のままだった)。
    ///   `main.ato` が正で、対応は 1番=J5(S端子/コンポジット) /
    ///   2番=aux 2x5 / 3番=D-SUB。
    ///
    /// v0.9.0 は入力ごとに系統が丸ごと分かれているので、**19h は全ビットが同じ
    /// 系統を指す**。手組み機のような「SOGだけ別ピン」はもう存在しない。
    #[test]
    fn input_mux_matches_v090_wiring() {
        let want = [
            ("x68000", MUX_ALL3),
            ("msx", MUX_ALL2),
            ("composite", MUX_ALL1),
            ("svideo", MUX_ALL1),
            ("component", MUX_ALL1),
        ];
        for (key, mux) in want {
            let p = by_key(key).unwrap_or_else(|| panic!("{key} が無い"));
            let got = p
                .input_regs
                .iter()
                .find(|(k, _, _)| *k == proto::CFG_KEY_IN_MUX1)
                .map(|(_, v, _)| *v)
                .unwrap_or_else(|| panic!("{key} が 19h を書いていない"));
            assert_eq!(got, mux, "{key} の 19h が v0.9.0 の配線と違う");
            for sh in [6, 4, 2, 0] {
                assert_eq!(
                    (got >> sh) & 3,
                    got >> 6,
                    "{key} の 19h が系統ごとにばらけている(v0.9.0 では全ビット同じ)"
                );
            }
        }
    }

    /// 音声の既定が、映像を取る系統の ADC を指していること(v1.0)。
    ///
    /// 映像は 19h で系統を選び、音声は系統ごとの ADC の source を選ぶので、
    /// 片方だけ直すと「絵は出るが音は隣のコネクタ」になる。
    #[test]
    fn audio_src_follows_video_input_v100() {
        // デジタルRGB は TVP を通らないので 19h とは関係しない
        for p in PROFILES.iter().filter(|p| p.port.uses_tvp()) {
            let mux = p
                .input_regs
                .iter()
                .find(|(k, _, _)| *k == proto::CFG_KEY_IN_MUX1)
                .map(|(_, v, _)| *v)
                .unwrap_or(MUX_ALL3); // 書かないなら既定の D-SUB
            let want = match mux {
                MUX_ALL3 => 0, // U13: D-SUB15 ピン10/11
                MUX_ALL2 => 1, // U14: ミニDIN8
                MUX_ALL1 => 3, // U17: 小亀基板の RCA
                _ => panic!("{} の 19h が未知の値 {mux:#x}", p.key),
            };
            assert_eq!(p.port.audio_src(), want, "{} の音声が映像の系統と違う", p.key);
        }
    }

    /// コンポジット/S端子は「自動」の候補に入れてはいけない。
    ///
    /// 8fsc(28.636MHz)は fH 31.5kHz でも htotal 909.1 という残差の小さい候補を
    /// 出すので、混ぜるとRGB機の自動選択を横取りする。
    #[test]
    fn composite_never_wins_auto() {
        for fh in [31499.0, 24699.0, 15980.0, 15699.0] {
            let (p, _) = best_over_all(fh).expect("候補なし");
            assert!(
                p.auto_pick,
                "fH={fh} で自動が {} を選んだ(auto_pick=false のはず)",
                p.key
            );
        }
        // 明示的に選んだときは 1820 が出ること(規格値)
        let p = by_key("composite").unwrap();
        let c = best(p, 15734.264).expect("候補なし");
        assert_eq!(c.pll_divide, 1820, "コンポジットの pll_divide が規格値でない");
        assert_eq!(p.pixfmt(), Some(crate::protocol::PIXFMT_YC8));
        assert_eq!(by_key("x68000").unwrap().pixfmt(),
                   Some(crate::protocol::PIXFMT_RGB555));
    }

    /// プロファイルの端子と、入力設定が選ぶ TVP の系統が一致していること。
    ///
    /// ずれていると、「入力3 の X68000」を選んだのに2番系統の絵を見にいく。
    /// 入力設定を持たない機種(VGA / PC-9801)は端子の代表の設定を借りるので、
    /// 代表の方で確かめる。
    #[test]
    fn profile_port_matches_input_mux() {
        let mux_of = |p: &Profile| {
            p.input_regs
                .iter()
                .find(|(k, _, _)| *k == proto::CFG_KEY_IN_MUX1)
                .map(|(_, v, _)| *v)
        };
        for p in PROFILES {
            for port in Port::ALL.into_iter().filter(|&port| p.on_port(port)) {
                let regs = regs_profile(port, Some(p));
                let want = match port {
                    Port::Video => Some(MUX_ALL1),
                    Port::Rgb21 => Some(MUX_ALL2),
                    Port::Rgb15 => Some(MUX_ALL3),
                    Port::Digital => None,
                };
                assert_eq!(regs.and_then(mux_of), want, "{} を {port:?} で受けると 19h が合わない",
                           p.key);
            }
            if let Some(b) = p.port.base_profile() {
                assert_eq!(b.port, p.port, "{} の代表 {} が別の端子", p.key, b.key);
            }
        }
        // どの端子にも機種が1つはある(ボタンを押して何も選べない端子を作らない)
        for port in Port::ALL {
            assert!(port.profiles().next().is_some(), "{port:?} に機種が無い");
            assert_eq!(Port::from_key(port.key()), Some(port));
        }
    }

    /// 機種の推定は端子の中だけで決まる。
    ///
    /// ★**31.5kHz を 15ピンで受けたら X68000、21ピンで受けたら(MSX は 31kHz を
    ///   出さないので)答えない。** 全機種から選ぶ `best_over_all` だと、どの端子
    ///   でも同じ答えになってしまい、端子を選んだ意味が無い。
    #[test]
    fn estimate_stays_within_the_port() {
        let (p, c) = estimate(Port::Rgb15, 31499.0).expect("15ピンで候補なし");
        assert_eq!(p.key, "x68000");
        assert_eq!(c.pll_divide, 1104);
        // X68000 の3帯域とも、絞った許容で答えが出ること(実測の fH)
        for fh in [15980.0, 24699.0] {
            let (p, _) = estimate(Port::Rgb15, fh).unwrap_or_else(|| panic!("{fh} で候補なし"));
            assert_eq!(p.key, "x68000", "fH={fh}");
        }
        let (p, _) = estimate(Port::Rgb21, 15699.0).expect("21ピンで候補なし");
        assert_eq!(p.key, "msx");
        assert!(estimate(Port::Rgb21, 31499.0).is_none(), "MSX が 31kHz を説明した");
        // ビデオ端子は方式を選ぶもので、fH からは決まらない(auto_pick が無い)
        assert!(estimate(Port::Video, 15734.0).is_none());
    }

    /// Mappy 系(18.432MHz/3、htotal 384)の実測 fH 16.000kHz は、15ピンで
    /// アーケードと推定され、TVP の下限 12MHz を満たす 2倍の 768 に落ちる。
    /// 入力設定は HSYNC の複合同期から V を分離する 4線(0x53)で、V は FPGA が
    /// 生HSYNC の複合同期から分離する(key 0x6F)。
    ///
    /// 逆に、ほかの機種の実測 fH をアーケードが横取りしないこと。
    #[test]
    fn arcade_mappy_is_estimated_on_rgb15() {
        let (p, c) = estimate(Port::Rgb15, 16000.0).expect("Mappy の fH で候補なし");
        assert_eq!(p.key, "arcade_csync");
        assert_eq!((c.htotal, c.pll_divide, c.oversample), (384, 768, 2));
        let reg = |k| p.input_regs.iter().find(|(kk, _, _)| *kk == k).map(|(_, v, _)| *v);
        assert_eq!(reg(proto::CFG_KEY_SYNC_CTL), Some(SYNC_4WIRE));
        // V は生HSYNC の複合同期から分離する(4線は VSYNC のピンに何も来ない)
        assert_eq!(reg(proto::CFG_KEY_RAW_CSYNC), Some(1));
        assert_eq!(reg(proto::CFG_KEY_NO_RAW_PHASE), Some(0));
        for fh in [31499.0, 24699.0, 15980.0, 15699.0, 15734.0, 31469.0] {
            if let Some((p, _)) = best_over_all(fh) {
                assert_ne!(p.key, "arcade_csync", "fH={fh} をアーケードが横取りした");
            }
        }
    }

    /// VESA の SVGA / XGA は、どのモードでも簡易スキャンの候補に正解(1:1)が入り、
    /// 最初に測る候補(最大)は正解以上(過剰サンプル側)になる。fH の測定誤差 ±1Hz
    /// でも崩れない。
    ///
    /// fH だけでは 40/50/65MHz の解釈を区別できない(`vga` の水晶の説明)ので、
    /// best() に正解そのものは求めない。下りるのは簡易スキャンの仕事。
    #[test]
    fn vesa_modes_are_in_the_scan() {
        let p = by_key("vga").unwrap();
        for (name, f_dot, ht) in [
            ("800x600@56", 36.0e6, 1024),
            ("800x600@60", 40.0e6, 1056),
            ("800x600@72", 50.0e6, 1040),
            ("800x600@75", 49.5e6, 1056),
            ("1024x768@60", 65.0e6, 1344),
            ("1024x768@70", 75.0e6, 1328),
            ("1024x768@75", 78.75e6, 1312),
        ] {
            for d in [-1.0, 0.0, 1.0] {
                let fh = f_dot / ht as f64 + d;
                let sc = scan_candidates(p, fh);
                assert!(sc.iter().any(|s| s.htotal == ht && s.pll_divide == ht),
                        "{name} fH={fh}: 1:1 の {ht} が候補に無い: {sc:?}");
                // 簡易スキャンは候補の最大から始めるので、最大が正解以上なら下りて当たる
                let top = sc.iter().map(|s| s.pll_divide).max().unwrap();
                assert!(top >= ht, "{name} fH={fh}: 最大の候補 {top} が正解 {ht} より小さい");
            }
        }
        // 実機で誤って当たっていた値には戻らない(28.322MHz/2 の 374)
        assert_ne!(best(p, 37878.0).unwrap().pll_divide, 374);
    }

    /// ドットクロックが公称からずれた機器でも、ライン数で VESA のモードを当てる。
    ///
    /// 実機(Mac の USB-C ハブ、macOS のインストール画面): 48.212kHz・806 ライン。
    /// 公称 1024x768@60(48.363kHz)の -0.3% で、水晶表からは 50MHz の 1037 に
    /// 誤って当たっていた。表で引けば 1344
    #[test]
    fn vesa_table_matches_detuned_clock() {
        let p = by_key("vga").unwrap();
        assert_eq!(best(p, 48212.0).map(|c| c.pll_divide), Some(1037), "前提: 水晶表では外れる");
        let c = best_vt(p, 48212.0, 806).expect("表で引けない");
        assert_eq!((c.htotal, c.pll_divide), (1344, 1344));
        assert_eq!(scan_candidates_vt(p, 48212.0, 806).len(), 1);
        // 同じ 806 ラインでも 70Hz(56.476kHz)とは fH で分かれる
        assert_eq!(best_vt(p, 56300.0, 806).unwrap().htotal, 1328);
        // ±0.5% を超えたら表では引かない(水晶表に落ちる)
        assert!(table_match(p, 48363.0 * 1.006, 806).is_none());
        // ライン数が違えば引かない
        assert!(table_match(p, 48212.0, 807).is_none());
        assert!(table_match(p, 48212.0, 0).is_none());
        // 800x600 の 56Hz と 75Hz は同じ 625 ラインで、fH で分かれる
        assert_eq!(best_vt(p, 35156.0, 625).unwrap().htotal, 1024);
        assert_eq!(best_vt(p, 46875.0, 625).unwrap().htotal, 1056);
        // 640x480 は 25MHz で TVP の下限を割らない(1:1 のまま)
        assert_eq!(best_vt(p, 31469.0, 525).unwrap().pll_divide, 800);
        // 70Hz は 720x400(900)と 640x400(800)が同じタイミング。最初は大きい方で、
        // 簡易スキャンの候補には両方が入る
        assert_eq!(best_vt(p, 31469.0, 449).unwrap().pll_divide, 900);
        let sc: Vec<u32> = scan_candidates_vt(p, 31469.0, 449).iter().map(|s| s.pll_divide).collect();
        assert!(sc.contains(&800) && sc.contains(&900), "{sc:?}");
    }

    /// 表が当たるのは VGA互換 だけ。X68000 の実測(31.5kHz・568 ライン)などは
    /// 表に無いので、これまでどおり水晶表で決まる
    #[test]
    fn table_does_not_disturb_crystal_profiles() {
        for (fh, vt, want) in [(31499.0, 568, 1104), (24699.0, 931, 1408), (15980.0, 260, 1216)] {
            let (p, c) = best_over_all_vt(fh, vt).expect("候補なし");
            assert_eq!((p.key, c.pll_divide), ("x68000", want), "fH={fh}");
        }
    }

    #[test]
    fn dot_width_is_not_known_from_sync() {
        // [2, 4] になる機種だけを画素から見分ける(main.rs の `watch_dot_width`)
        let mut found: Vec<&str> = PROFILES.iter().filter(|p| p.modes.iter().any(|m| {
            let fh = m.fh_khz * 1e3;
            best_vt(p, fh, m.timing.map_or(0, |t| t.1))
                .is_some_and(|b| oversamples_for_pll(p, fh, b.pll_divide) == [2, 4])
        })).map(|p| p.key).collect();
        found.sort_unstable();
        assert_eq!(found, ["msx", "x68000"]);
        assert_eq!(oversamples_for_pll(by_key("msx").unwrap(), 15_699.0, 1368), [2, 4]);
        let p = by_key("x68000").unwrap();
        for fh in [15_979.0, 15_980.0, 15_981.0] {
            assert_eq!(oversamples_for_pll(p, fh, 1216), [2, 4], "{fh}");
        }
        assert_eq!(oversamples_for_pll(p, 31_500.0, 1104), [1]);
        assert_eq!(oversamples_for_pll(p, 24_700.0, 1408), [1]);
    }

    /// 自動推定は、その機種のモード表の近くの fH だけで候補にする。
    /// VGA互換(15kHz のモードを持たない)は MSX の 15.7kHz で候補に入らない
    #[test]
    fn auto_pick_needs_a_mode_nearby() {
        let vga = by_key("vga").unwrap();
        assert!(vga.verified, "前提: VGA互換は確認済み");
        assert!(!vga.has_mode_near(15699.0) && vga.has_mode_near(31469.0));
        let (p, _) = best_over_all(15699.0).expect("候補なし");
        assert_eq!(p.key, "msx");
        // 端子で絞る推定でも同じ(21ピンは MSX、15ピンは X68000)
        assert_eq!(estimate(Port::Rgb15, 15980.0).unwrap().0.key, "x68000");
    }

    /// OUTLAW の内蔵プリセット(入力3で受けるもの)が、機種を選べば表で正しい
    /// htotal / pll に当たる。fH はドットクロック ÷ htotal、vtotal は MODE の値
    /// (インターレースは1フィールドの大きい方)
    #[test]
    fn outlaw_presets_hit_the_table() {
        // (機種, ドットクロック[MHz], htotal, vtotal, 期待する pll)
        let cases = [
            ("tv_rgb", 13.5, 858, 262, 858), ("tv_rgb", 13.5, 864, 312, 864),
            ("tv_rgb", 13.5, 858, 263, 858), ("tv_rgb", 13.5, 864, 313, 864),
            ("famicom", 5.36932, 341, 262, 1364),
            ("msx", 10.7386, 684, 262, 1368), ("msx", 10.7386, 684, 263, 1368),
            ("msx", 10.7386, 684, 313, 1368),
            ("megadrive", 6.71165, 427, 262, 854),
            ("pc8801", 14.3182, 896, 256, 896), ("pc8801", 21.0526, 848, 448, 848),
            ("x1", 14.3182, 896, 258, 896), ("x1", 7.15909, 448, 258, 896),
            ("x1", 21.4773, 864, 448, 864),
            ("fm7", 16.128, 1024, 262, 1024),
            ("fm16b", 16.128, 1024, 262, 1024), ("fm16b", 21.0526, 864, 440, 864),
            ("mbs1", 16.128, 1024, 262, 1024),
            ("fp1100", 15.9744, 1024, 261, 1024), ("fp1100", 7.9872, 512, 261, 1024),
            ("mac128k", 15.6672, 704, 370, 704),
            ("amiga", 7.15909, 455, 262, 910),
            ("c64", 8.18182, 520, 263, 1040),
            ("arcade_csync", 6.6715, 432, 262, 864), ("arcade_csync", 6.144, 384, 264, 768),
        ];
        for (key, clk, ht, vt, pll) in cases {
            let p = by_key(key).unwrap();
            let fh = clk * 1e6 / ht as f64;
            let c = best_vt(p, fh, vt).unwrap_or_else(|| panic!("{key} {ht}x{vt}: 候補なし"));
            // 同じ機種の中に fH もライン数も同じ別のモードがあると(MSX1 と MSX2、X1 や
            // FP-1100 の 40桁と 80桁)信号からは区別できない。どちらの解釈でも pll は
            // 同じ(TVP の下限を満たす整数倍)なので、取り込みは同じ。htotal は問わない
            if table_twins(p, fh, vt) {
                assert_eq!(c.pll_divide, pll, "{key} {ht}x{vt}");
            } else {
                assert_eq!((c.htotal, c.pll_divide), (ht as i32, pll), "{key} {ht}x{vt}");
            }
            assert!(table_match(p, fh, vt).is_some(), "{key} {ht}x{vt}: 表で引けない");
        }
    }

    /// 実機(OUTLAW の PC80/88L)の測定値で、PC-8801 が 1:1 の 896 になる。
    /// 表でも水晶表でも(X1turbo の 21.47727MHz を持たないので 1344 は出ない)
    #[test]
    fn pc8801_measured_is_896() {
        let p = by_key("pc8801").unwrap();
        assert_eq!(best_vt(p, 15979.0, 256).unwrap().pll_divide, 896);
        assert_eq!(best(p, 15979.0).unwrap().pll_divide, 896);
        assert_eq!(scan_candidates_vt(p, 15979.0, 256).len(), 1);
    }

    /// MODE のライン数がまだ前のモードの値(切り替え直後)でも、fH だけで表の答えが
    /// 1つに決まる機種はその答えにする。X1 は水晶表だけだと 21.47727MHz の 1344 に
    /// なる。pll が割れる fH(VGA の 31.47kHz)では水晶表に落ちる
    #[test]
    fn table_by_fh_when_vtotal_is_stale() {
        let x1 = by_key("x1").unwrap();
        assert_eq!(best(x1, 15979.0).unwrap().pll_divide, 1344, "前提: 水晶表だけだと 1344");
        assert_eq!(best_vt(x1, 15979.0, 262).unwrap().pll_divide, 896);
        let vga = by_key("vga").unwrap();
        assert!(table_match_fh_only(vga, 31469.0).is_none(), "800 と 900 に割れる");
    }

    /// どのモードか信号から決まらない組(パネルは実際のサンプル数のまま出す)
    #[test]
    fn table_twins_are_the_ambiguous_ones() {
        let p = |k| by_key(k).unwrap();
        assert!(table_twins(p("x1"), 15980.0, 258), "X1 の 40桁と 80桁");
        assert!(table_twins(p("fp1100"), 15600.0, 261));
        assert!(!table_twins(p("pc8801"), 15980.0, 256), "PC-8801 の 640x200 は1つ");
        assert!(!table_twins(p("msx"), 15700.0, 313), "MSX2 の 50Hz は1つ");
        assert!(!table_twins(p("megadrive"), 15718.0, 262));
    }

    /// 新しい機種を足しても、確認済みの機種の自動推定は変わらない(ライン数込み)
    #[test]
    fn outlaw_profiles_do_not_steal_verified_machines() {
        for (fh, vt, want) in [
            (31499.0, 568, "x68000"), (24699.0, 931, "x68000"), (15980.0, 260, "x68000"),
            (15699.0, 262, "msx"), (31469.0, 525, "vga"), (24830.0, 440, "pc98"),
        ] {
            let (p, _) = best_over_all_vt(fh, vt).expect("候補なし");
            assert_eq!(p.key, want, "fH={fh} vt={vt}");
        }
    }

    /// PC-6001mkIISR(予想)の候補が、予想した htotal 910 / 455 になること。
    /// 実機で違っていたら、この試験ごと直す。
    #[test]
    fn pc6001mk2sr_prediction_is_ntsc() {
        let p = by_key("pc6001mk2sr").unwrap();
        assert!(!p.verified, "実機で確かめるまでは未検証のまま");
        let fh = 14.318_18e6 / 910.0;
        let hts: Vec<i32> = candidates(p, fh, 0.15, LINE_BUFFER_W).iter().map(|c| c.htotal).collect();
        assert!(hts.contains(&910) && hts.contains(&455), "{hts:?}");
    }

    /// 汎用の管面は端子ごとに分ける。機種を選べば機種のキー
    #[test]
    fn geo_key_separates_generic_by_port() {
        assert_eq!(geo_key(Port::Rgb15, "x68000"), "x68000");
        assert_ne!(geo_key(Port::Rgb15, ""), geo_key(Port::Rgb21, ""));
    }

    #[test]
    fn arcade_board_scan_targets() {
        for (key, fh, lines, pll) in [
            ("arcade_m62", 15990, 284, 768),
            ("arcade_m62_ldrun", 15625, 284, 1024),
            ("arcade_m72", 15625, 284, 1024),
            ("arcade_mappy", 16000, 264, 768),
            ("arcade_naomi", 31469, 525, 858),
            ("arcade_naomi", 15734, 263, 858),
            ("arcade_f3", 15443, 262, 864),
            ("arcade_fx1b", 15732, 263, 853),
            ("arcade_truxton2", 15625, 263, 864),
            ("arcade_mahoudai", 15625, 263, 864),
            ("arcade_system24", 24390, 424, 1312),
        ] {
            let p = by_key(key).unwrap();
            assert!(is_arcade(key) && !p.auto_pick && !p.verified);
            assert!(p.on_port(Port::Rgb15));
            assert_eq!(p.on_port(Port::Rgb21), key != "arcade_naomi");
            let points = scan_candidates_vt(p, fh as f64, lines);
            assert_eq!(points.len(), 1, "{key}");
            assert_eq!(points[0].pll_divide, pll, "{key}");
            assert_eq!(best_vt(p, fh as f64, lines).unwrap().pll_divide as u32, pll, "{key}");
        }
    }

    /// SYSTEM 24 は、ライン数を数え違えて表に当たらないときも2倍の 1312 で取り、
    /// 黒の基準の窓が映像の頭(同期から 69 ドット)に掛からない
    #[test]
    fn system24_clamp_window_stays_before_the_picture() {
        let p = by_key("arcade_system24").unwrap();
        for lines in [0, 423, 424, 425] {
            let c = best_vt(p, 24_390.0, lines).unwrap();
            assert_eq!((c.htotal, c.pll_divide, c.oversample), (656, 1312, 2), "{lines}");
        }
        assert_eq!(oversamples_for_pll(p, 24_390.0, 1312), [2]);
        // 「この値で合わせる」も同じ値になる
        let d = from_dot_clock(Port::Rgb15, Some(p), 16e6, 24_390.0).unwrap();
        assert_eq!((d.pll_divide, d.oversample, d.fits()), (1312, 2, true));
        let reg = |k| p.input_regs.iter().find(|r| r.0 == k).unwrap().1;
        // 窓は設定値より約32サンプル後ろに来る(コンポジットの実測)
        let end = reg(proto::CFG_KEY_CLAMP_START) + reg(proto::CFG_KEY_CLAMP_WIDTH) + 32;
        assert!(end < 69 * 2, "窓の終わり {end}");
        // 他の機種の下限は変えない
        assert_eq!(by_key("x68000").unwrap().dotclk_min(), TVP_DOTCLK_MIN);
    }

    /// インベーダー系は入力4 だけに出て、倍に増やさず 1ライン 320 で取る
    #[test]
    fn invaders_is_digital_and_not_oversampled() {
        let p = by_key("arcade_invaders").unwrap();
        assert!(!p.auto_pick && !p.verified && p.default_rotation() == Some(3));
        for port in Port::ALL {
            assert_eq!(p.on_port(port), port == Port::Digital);
        }
        let points = scan_candidates_vt(p, 15600.0, 262);
        assert_eq!(points.iter().map(|c| (c.pll_divide, c.oversample)).collect::<Vec<_>>(), [(320, 1)]);
        assert_eq!(best_vt(p, 15600.0, 262).unwrap().pll_divide, 320);
    }

    /// 入力4 の汎用は、自分の端子の機種の水晶だけで探す。アナログの汎用に
    /// デジタルの機種が混ざらないこと、区別できない機種を言い当てないことも見る
    #[test]
    fn digital_generic_finds_the_clock() {
        assert!(Port::Digital.has_generic() && Port::Digital.default_profile().is_empty());
        let pll = |fh, vt| best_generic_vt(Port::Digital, fh, vt).map(|(p, c)| (p.port, c.pll_divide));
        assert_eq!(pll(15600.0, 262), Some((Port::Digital, 320)));
        assert_eq!(pll(15700.0, 262), Some((Port::Digital, 912)));
        assert_eq!(pll(15734.0, 262), Some((Port::Digital, 910)));
        assert_eq!(pll(31500.0, 525), None);
        for fh in [15600.0, 15700.0, 15734.0] {
            if let Some((p, _)) = best_generic_vt(Port::Rgb15, fh, 262) {
                assert!(p.port.uses_tvp(), "アナログの汎用が {} を選んだ", p.key);
            }
        }
        let name = |fh| estimate_vt(Port::Digital, fh, 262).map(|(p, _)| p.key);
        assert_eq!(name(15600.0), Some("arcade_invaders"));
        assert_eq!(name(15700.0), None, "PC-8801 と CGA は区別できない");
    }

    /// 手で入れたドットクロックからの計算。アナログは TVP の下限まで倍にし、
    /// デジタルは倍にしない。外れた値でも設定は返し、合っていないことだけ分かる
    #[test]
    fn dot_clock_to_pll() {
        let f = |port, mhz: f64, fh| from_dot_clock(port, None, mhz * 1e6, fh);
        let d = f(Port::Digital, 4.992, 15600.0).unwrap();
        assert_eq!((d.pll_divide, d.oversample, d.fits()), (320, 1, true));
        let d = f(Port::Digital, 14.318_18, 15700.0).unwrap();
        assert_eq!((d.pll_divide, d.oversample, d.fits()), (912, 1, true));
        // MSX(342 ドット、4倍)と X68000 の 31kHz は機種を選んだときと同じ値
        let d = f(Port::Rgb21, 21.477_27 / 4.0, 15699.0).unwrap();
        assert_eq!((d.pll_divide, d.oversample, d.fits()), (1368, 4, true));
        let d = f(Port::Rgb15, 69.551_99 / 2.0, 31499.0).unwrap();
        assert_eq!((d.pll_divide, d.oversample, d.fits()), (1104, 1, true));
        // PC-6001 のつもりでインベーダーの信号を受けた値。近いが別のクロック
        let d = f(Port::Digital, 5.0, 15600.0).unwrap();
        assert_eq!((d.pll_divide, d.fits()), (321, false));
        for (port, mhz, fh) in [(Port::Digital, 4.992, 0.0), (Port::Digital, 46.0, 15600.0),
                                (Port::Rgb15, 108.0, 64000.0), (Port::Digital, 1.0, 15600.0),
                                (Port::Digital, 0.0, 15600.0), (Port::Rgb15, 40.0, 15600.0)] {
            assert!(f(port, mhz, fh).is_err(), "{port:?} {mhz}MHz {fh}Hz");
        }
    }

    /// 複合同期の機種は入力2・入力3のどちらでも選べ、HSYNC/VSYNC が別々の機種は
    /// 入力3 だけ(入力2 に VSYNC の入力が無い)。ビデオ・デジタルの機種は自分の端子だけ
    #[test]
    fn csync_profiles_are_on_both_rgb_ports() {
        let on = |port: Port| port.profiles().map(|p| p.key).collect::<Vec<_>>();
        let rgb21 = on(Port::Rgb21);
        let rgb15 = on(Port::Rgb15);
        for key in ["msx", "arcade_csync", "famicom", "megadrive", "fm7", "amiga", "c64"] {
            assert!(rgb21.contains(&key), "入力2 に {key} が無い");
            assert!(rgb15.contains(&key), "入力3 に {key} が無い");
        }
        for key in ["x68000", "vga", "pc98", "fmtowns", "pc8801", "x1"] {
            assert!(!rgb21.contains(&key), "入力2 に別線の {key} がある");
            assert!(rgb15.contains(&key), "入力3 に {key} が無い");
        }
        assert_eq!(rgb21[0], "msx", "入力2 の先頭は実機で確かめた MSX");
        assert_eq!(on(Port::Video), ["composite", "svideo", "component"]);
        assert!(on(Port::Digital).iter().all(|k| by_key(k).unwrap().port == Port::Digital));
    }

    /// 入力設定は端子で決まる。入力2 は機種によらず SOG(MSX の設定)、入力3 の
    /// 複合同期の機種は4線(アーケードの設定)、別線の機種は5線
    #[test]
    fn input_regs_follow_the_port() {
        let regs = |port, key: &str| {
            regs_profile(port, if key.is_empty() { None } else { by_key(key) }).map(|p| p.key)
        };
        for key in ["", "msx", "famicom", "arcade_csync", "fm7"] {
            assert_eq!(regs(Port::Rgb21, key), Some("msx"), "入力2 {key}");
        }
        assert_eq!(regs(Port::Rgb15, "msx"), Some("arcade_csync"));
        assert_eq!(regs(Port::Rgb15, "famicom"), Some("famicom"));
        assert_eq!(regs(Port::Rgb15, "x68000"), Some("x68000"));
        assert_eq!(regs(Port::Rgb15, "vga"), Some("x68000"));
        assert_eq!(regs(Port::Rgb15, ""), Some("x68000"));
        assert_eq!(regs(Port::Video, "svideo"), Some("svideo"));
        assert_eq!(regs(Port::Digital, "pc6001mk2sr"), None);
    }

    /// 本来の端子では機種のキーのまま(これまでの値を引き継ぐ)、もう一方の端子では
    /// 端子付きのキーで別に覚える。端子付きのキーからも既定の管面を引ける
    #[test]
    fn geo_key_separates_the_other_port() {
        assert_eq!(geo_key(Port::Rgb21, "msx"), "msx");
        assert_eq!(geo_key(Port::Rgb15, "msx"), "msx-rgb15");
        assert_eq!(geo_key(Port::Rgb15, "famicom"), "famicom");
        assert_eq!(geo_key(Port::Rgb21, "famicom"), "famicom-rgb21");
        assert_eq!(geo_key(Port::Rgb21, "u:mine"), "u:mine");
        for geo in ["msx", "msx-rgb15", "famicom-rgb21", "arcade_csync-rgb21"] {
            assert!(by_geo_key(geo).is_some(), "{geo}");
        }
        assert_eq!(by_geo_key("famicom-rgb21").unwrap().key, "famicom");
        // 入力2 で選べない機種や、本来の端子を付けたキーは機種ではない
        assert!(by_geo_key("x68000-rgb21").is_none());
        assert!(by_geo_key("msx-rgb21").is_none());
        assert!(by_geo_key("auto-rgb21").is_none());
    }

    /// 入力2 に機種を増やしても、実機の MSX の推定は MSX のまま
    #[test]
    fn rgb21_still_estimates_msx() {
        assert_eq!(estimate(Port::Rgb21, 15699.0).unwrap().0.key, "msx");
        assert_eq!(estimate_vt(Port::Rgb21, 15699.0, 262).unwrap().0.key, "msx");
    }

    /// FM TOWNS の各系統で、書く pll_divide が Tsugaru のダンプの htotal(HST+1)の整数倍になる
    #[test]
    fn fmtowns_modes_from_crtc_dumps() {
        let p = by_key("fmtowns").unwrap();
        for (fh, ht) in [(21.052_5e6 / 864.0, 864), (25.175e6 / 800.0, 800)] {
            let c = best(p, fh).expect("候補なし");
            assert_eq!(c.pll_divide % ht, 0, "{} → pll {}", c.label, c.pll_divide);
        }
        // 15.734kHz は 28.6363MHz(1820)でも 24.5454MHz(1560)でも説明できる。
        // どちらかの整数倍になっていればよい(どちらの系統かは簡易スキャンで詰める)
        let c = best(p, 28.636_3e6 / 1820.0).expect("15kHz の候補なし");
        assert!(c.pll_divide % 1820 == 0 || c.pll_divide % 1560 == 0, "{} → {}", c.label, c.pll_divide);
    }

    /// PC-9801 の各モードで、書く pll_divide がテクニカルデータブックの htotal の整数倍になる
    /// (1サンプル=1ドットか、その整数倍のオーバーサンプル)
    #[test]
    fn pc98_modes_from_the_technical_databook() {
        let p = by_key("pc98").unwrap();
        // 24.83kHz(40.28µs): 21.0526MHz で 848
        let c = best(p, 1e6 / 40.28).expect("24kHz の候補なし");
        assert_eq!(c.pll_divide % 848, 0, "{} → pll {}", c.label, c.pll_divide);
        // 15.98kHz(62.58µs): 14.318MHz で 896
        let c = best(p, 14.318_18e6 / 896.0).expect("15kHz の候補なし");
        assert_eq!(c.pll_divide % 896, 0, "{} → pll {}", c.label, c.pll_divide);
        // ハイレゾ 32.84kHz: 1456
        let c = best(p, 32_840.0).expect("ハイレゾの候補なし");
        assert_eq!(c.pll_divide % 1456, 0, "{} → pll {}", c.label, c.pll_divide);
    }

    /// 機種のページの行のキー。信号から区別できないモードは同じキーになる
    #[test]
    fn known_modes_map_to_band_fv_keys() {
        use crate::geometry::{band_fv_key, MON_KEY_NTSC};
        let x = by_key("x68000").unwrap();
        let key = |p: &Profile, name: &str| p.modes.iter().find(|m| m.name == name).unwrap().mon_key(p);
        assert_eq!(key(x, "768x512"), band_fv_key(31, 55));
        assert_eq!(key(x, "512x512"), key(x, "768x512"), "768x512 と 512x512 は同じ行");
        assert_eq!(key(x, "640x480 (VGA)"), band_fv_key(31, 60));
        assert_eq!(key(x, "1024x424 / 1024x848 インターレース"), band_fv_key(24, 53));
        let p = by_key("pc98").unwrap();
        assert_eq!(key(p, "1120x750 ハイレゾ"), band_fv_key(31, 80));
        assert_eq!(key(p, "1120x750 ハイレゾ 50kHz (H98)"), band_fv_key(50, 60));
        assert_eq!(key(p, "640x400 ノーマル"), band_fv_key(24, 56));
        // FM TOWNS: 15kHz の2系統(28.6363MHz / 24.5454MHz)は同じ行にまとまる
        let t = by_key("fmtowns").unwrap();
        assert_eq!(t.modes[2].mon_key(t), band_fv_key(15, 60));
        assert_eq!(t.modes[3].mon_key(t), t.modes[2].mon_key(t));
        assert_eq!(t.modes[0].mon_key(t), band_fv_key(24, 55));
        // コンポジットの管面は NTSC の窓、PLL は帯域 × 垂直周波数
        let c = by_key("composite").unwrap();
        assert_eq!(c.modes[0].mon_key(c), MON_KEY_NTSC);
        assert_eq!(c.modes[0].pll_key(), band_fv_key(15, 60));
        // 機種のモードが1つも無い機種は無い
        assert!(PROFILES.iter().all(|p| !p.modes.is_empty()));
    }

    /// 垂直周波数付きの初期値は、どれも機種のモード表の行に当たる(当たらない初期値は
    /// どのモードでも引かれず、機種のページにも出ない)
    #[test]
    fn presets_match_known_modes() {
        use crate::geometry::band_fv_key;
        for p in PROFILES {
            for s in p.presets.iter().filter(|s| s.fv.is_some()) {
                let k = band_fv_key(s.band, s.fv.unwrap());
                assert!(p.modes.iter().any(|m| m.pll_key() == k),
                        "{} の初期値 {}kHz・{}Hz に当たるモードが無い", p.key, s.band, s.fv.unwrap());
            }
        }
    }

    /// ラインバッファに入らない値は出さない(1ラインが入り切らないと
    /// 外接矩形が有効映像の幅を表さなくなる)
    #[test]
    fn never_exceeds_line_buffer() {
        for p in PROFILES {
            for fh in [15980.0, 24699.0, 31499.0, 15734.0] {
                for c in candidates(p, fh, 0.15, LINE_BUFFER_W) {
                    assert!(c.pll_divide <= LINE_BUFFER_W);
                    assert!(c.pll_divide >= PLL_MIN);
                }
            }
        }
    }
}

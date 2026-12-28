//! Viewerの設定を保存/復元する(音量など、次回起動時に引き継ぎたいもの)。
//!
//! eframeのpersistence機能はserde+ronを引き込むので、数個のスカラのために
//! 依存を増やさず自前の `key = value` テキストにする。壊れていても既定値で
//! 起動できるよう、読めない行は黙って無視する。
//!
//! 置き場所は環境変数を順に見て決める:
//!
//! ```text
//! $XDG_CONFIG_HOME/retrocastx/viewer.conf
//! $HOME/.config/retrocastx/viewer.conf          Unix
//! %APPDATA%\retrocastx\viewer.conf              Windows
//! %USERPROFILE%\AppData\Roaming\retrocastx\...   同(APPDATA未設定時)
//! $HOME/Library/Application Support/retrocastx/  iOS(アプリのコンテナ)
//! <内部データ領域>/retrocastx/                    Android(android_main が渡す)
//! ```
//!
//! 起動時にパスを1行表示して、「どこかに勝手に作られた忘れられる設定」に
//! ならないようにしている。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::profiles::{self, Port};

/// 環境変数より優先する置き場所。Android は環境変数に何も無いので、入口
/// (android_main)がアプリの内部データ領域を入れる
static BASE_DIR: OnceLock<PathBuf> = OnceLock::new();

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn set_base_dir(dir: PathBuf) {
    let _ = BASE_DIR.set(dir);
}

/// iOS の HOME はアプリのコンテナで、その直下は書けない(書けるのは
/// Documents / Library / tmp)。設定はユーザーに見せるものではないので Library 側
#[cfg(target_os = "ios")]
fn platform_base() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("Application Support"))
}

#[cfg(not(target_os = "ios"))]
fn platform_base() -> Option<PathBuf> {
    None
}
// ★**「いまの設定ファイル」をグローバルに持たない。** 1プロセスで複数の
//   ウィンドウを開くようになったので、プロセスに1つでは足りない
//   (2つ目のウィンドウが1つ目の設定を上書きする)。番号は呼び側が持つ。

/// ウィンドウがどのボードに繋がるか。
///
/// ★**「自動」と「未選択」を分ける。** ボードを1枚しか持っていない人には
///   「勝手に繋がる」のが正しいが、3画面で使う人には「この窓はこの基板」が
///   固定されていないと並びが毎回入れ替わる。同じ設定で両方を満たせない。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoardSel {
    #[default]
    /// 空いているボードを見つけ次第つなぐ(既定)
    Auto,
    /// この基板だけ。居なければ未選択のまま待つ
    Mac([u8; 6]),
    /// つながない
    None,
}

impl BoardSel {
    pub fn parse(v: &str) -> Option<BoardSel> {
        match v.trim() {
            "auto" => Some(BoardSel::Auto),
            "none" | "" => Some(BoardSel::None),
            hex => {
                let b: Vec<u8> = hex
                    .split(|c| c == ':' || c == '-')
                    .filter_map(|p| u8::from_str_radix(p, 16).ok())
                    .collect();
                (b.len() == 6).then(|| BoardSel::Mac(b.try_into().unwrap()))
            }
        }
    }

    pub fn to_text(self) -> String {
        match self {
            BoardSel::Auto => "auto".into(),
            BoardSel::None => "none".into(),
            BoardSel::Mac(m) => m.map(|x| format!("{x:02x}")).join(":"),
        }
    }
}

/// ドット復元の係数 a の既定値 ×1000。
///
/// ★**この係数は「1サンプル=1ドット」でしか意味を持たない。** 一次ローパスの
///   逆演算なので、オーバーサンプリングしているとモデルが成立しない。
///   合わせる前に pll_divide を必ず合わせること
///   (X68000 の512ドット系グラフィックなら 736)。
///
/// 2026-09-03 に RGB888 伝送・pll_div 736(1サンプル=1ドット)で実測:
///
///     a      1px縞  4px縞  1px/4px  飽和
///     0.00   195    233     84%     0.00%
///     0.20   234    233    100%     0.00%   ← 採用
///     0.28   255    255    100%    16.84%   過補正
///
/// **0.20 で 1px が白レベルに完全到達し、飽和ゼロ。**
///
/// ※以前の既定 0.28 は RGB555 時代に pll_div=1104(1.5倍オーバーサンプリング)
///   で詰めた値で、前提が崩れた状態での調整だった。
pub fn default_dot_a() -> u32 { 200 }

/// 音声の溜めの既定値[ms]。
///
/// ★**macOS は 10ms。** 実機(複数出力装置)で 遅延 ≈ 16ms(溜め6〜9 + 出力9.8)、
///   GUI で聴いて途切れなし・遅れを感じないことを確かめた(2026-10-12)。
///   80ms では合計約95msで、聞いて分かる遅れがあった。
///   Windows は WASAPI の出力側の遅延も、小さいデバイスバッファを受け付けるかも
///   確かめていないので、実績のある 80ms のまま。
#[cfg(target_os = "macos")]
pub const DEFAULT_AUDIO_BUFFER_MS: u32 = 10;
#[cfg(not(target_os = "macos"))]
pub const DEFAULT_AUDIO_BUFFER_MS: u32 = 80;

/// 低遅延全画面の「描き方」の既定。**macOS だけ 8 分割にする。**
///
/// macOS は前の1枚が画面に出たのを presentedTime で確かめてから次を出す
/// (fullscreen.rs)ので、遅い機械でも present が減るだけで、最悪でも
/// 1フレームずつと同じ動きに落ちる。8 分割で光り始めが約 15ms 早くなった
/// (MacBook Pro の内蔵画面、オシロで実測)。16 分割は present の往復(約 2.5ms)が
/// 帯の間隔より長くなり、8 分割と変わらない。
///
/// **Windows も 8 分割にする。** Windows はその待ちが無く帯ごとに present するが、
/// DX12・frame latency 1 では前の1枚の描画が終わるまで次の drawable が取れないので、
/// GPU が追いつかなければ present が減るだけで同じく1フレームずつに落ちる。
/// 実測(2026-11-15, Quadro P620 + 60Hz 液晶、PresentMon): 4 / 8 / 16 分割で
/// present はそれぞれ帯の数どおり出て、全部 `Hardware: Independent Flip`
/// (合成を経ない・ティアリング可)。1回の GPU 時間は 0.7〜1.0ms で、16 分割でも
/// 詰まらなかった。8 にしたのは macOS と揃えるため(帯の待ちは 18ms/8 ≒ 2.3ms)。
/// Linux は測っていないので 1フレームずつのまま。
#[cfg(any(target_os = "macos", windows))]
pub const DEFAULT_FULLSCREEN_SLICES: u32 = 8;
#[cfg(not(any(target_os = "macos", windows)))]
pub const DEFAULT_FULLSCREEN_SLICES: u32 = 0;

/// 1枚のボードで選んでいる端子と、端子ごとの機種(`Settings::board_inputs`)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardInput {
    pub port: Port,
    pub profiles: BTreeMap<Port, String>,
}

impl Default for BoardInput {
    /// 端子の行より機種の行が先に来たとき用。既定の端子は `Settings` と同じ
    fn default() -> Self {
        Self { port: Settings::default().input_port, profiles: BTreeMap::new() }
    }
}

/// 設定ファイルのキーに入れる MAC(区切りなしの16進12桁)
fn mac_key(mac: &[u8; 6]) -> String {
    mac.map(|x| format!("{x:02x}")).concat()
}

fn parse_mac_key(k: &str) -> Option<[u8; 6]> {
    if k.len() != 12 {
        return None;
    }
    let mut m = [0u8; 6];
    for (i, b) in m.iter_mut().enumerate() {
        *b = u8::from_str_radix(k.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(m)
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub volume: f32,
    pub muted: bool,
    /// 映像の端子ごとに鳴らす系統(bit n = source n)。既定(`default_route`)と
    /// 違う端子だけ持つ
    pub audio_routes: BTreeMap<Port, u8>,
    /// 音声の系統ごとの音量(添字 = source: RGB / MSX / S/PDIF / RCA)
    pub audio_gains: [f32; crate::audio::N_SOURCES],
    /// 最後に鳴らしていた系統(bit n = source n)。端子の割り当てから決まる値の控えで、
    /// 低遅延全画面や headless はこれで開く
    pub audio_mask: u8,
    /// 出力デバイス名。None はシステム既定
    pub audio_device: Option<String>,
    /// 音声の溜め[ms]。小さいほど低遅延だが途切れやすい
    pub audio_buffer_ms: u32,
    /// 画枠パラメータ(ボードへCONFIGで送る値)
    pub tune_vbp: i32,
    pub tune_hs_offset: i32,
    pub tune_pll_divide: i32,
    /// TVPのアナログ映像帯域。0=最大 / 15=最小
    pub tune_video_bw: u8,
    /// サンプリング位相 0..31。ドット周期の1/32刻み
    pub tune_phase: u8,
    /// 1ラインまるごと送る(非黒範囲の最適化を切る)
    pub tune_full_line: bool,
    /// フレーム間引き 0=毎フレーム / 1=2フレームに1回 …
    pub tune_frame_skip: u8,
    /// 間引きをフィールド単位にする(インターレースのとき)。既定は false =
    /// 2フィールドずつ(対モード。CONFIG 0x35 bit4)。フィールド単位は fps が
    /// 倍になる代わりに片方の極性しか届かず、織り込みが崩れる
    pub frame_skip_fields: bool,
    /// ジャンボフレームで受ける(ボードが対応していれば SUBSCRIBE で頼む)。
    /// 受け手の NIC と経路(ハブ)が対応している必要があるので既定は使わない
    pub jumbo: bool,
    /// 複数のラインを1つの UDP にまとめて受ける(試作。ボードが対応していれば頼む)
    pub bundle: bool,
    /// コンポジットの3次元コム。既定は使う(モバイルでは重くて追いつかないことがある)
    pub ntsc_comb3d: bool,
    /// X68000 の 31.5kHz は分周 1104 のまま、512 ドットのモードを見分けて復元する
    pub dots512: bool,
    /// インターレースの出し方(assembler::Deint)
    pub deint_mode: crate::assembler::Deint,
    /// 選んでいる入力端子
    pub input_port: Port,
    /// 端子ごとに選んでいる機種(プロファイルのキー)。空文字は「汎用」
    /// (機種を決めずに広く探す)。端子を切り替えて戻ってきたとき、前の機種に戻る。
    pub port_profiles: BTreeMap<Port, String>,
    /// ボードごとの端子と機種。キーは MAC。
    ///
    /// ★**入力の選択はボードに付く。** 2枚目のボードを持つのは別の機械を繋ぐ
    ///   ためなので、ボード1をコンポジット・ボード2をアナログRGBで使う。ウィンドウに
    ///   1つだけ持っていると、ボードを替えてもコンポジットのまま繋がった。
    ///   `input_port` / `port_profiles` は「いま掴んでいるボードの値」で、初めて
    ///   掴んだボードはそれを引き継ぐ(1枚だけの人の設定がそのまま残るように)
    pub board_inputs: BTreeMap<[u8; 6], BoardInput>,
    /// 画面回転 0/1/2/3 = 時計回りに 0/90/180/270 度(縦画面のゲーム用)
    pub rotate: u32,
    pub rotations: BTreeMap<String, u32>,
    /// 管面(表示領域)の縦横比 幅/高さ。0 なら有効映像の比をそのまま使う。
    /// 実際のCRTは「何ドットか」を知らず、偏向で決まった管面いっぱいに描く。
    /// ここを 4/3 にすれば 512x256 でも 768x512 でも同じ形で表示される。
    pub tube_aspect: f32,
    /// 見た目の調整。**復調の校正とは別**で、好みで動かす値。
    /// 既定(0,1,0,1)は「信号どおり」を指す
    pub adj_hue_deg: f32,
    pub adj_saturation: f32,
    pub adj_brightness: f32,
    pub adj_contrast: f32,
    /// ガンマ。1.0 = 信号どおり。2.2 にすると符号化済みの値を二重符号化した
    /// 見え方(明るい液晶向け)になる
    pub adj_gamma: f32,
    /// 右の操作パネルを表示するか
    pub show_panel: bool,
    /// NIC受信バッファーの警告ダイアログを二度と出さない。
    /// 管理者権限が無くて直せない人に毎回出すのは敵対的なので、逃げ道を用意する
    /// (パネル内の表示は消さない)
    pub netcheck_muted: bool,
    /// 手入力のボードIP(モバイル)。空ならブロードキャストだけで探す。
    /// iOS はブロードキャストを送れないことがあるので、その逃げ道
    /// (receiver::Shared::extra_dest)
    pub board_ip: String,
    /// モニタの枠(ベゼル)の名前。空文字は枠なし
    pub bezel: String,
    /// 枠を一時的に隠す(bezel の選択は保つ)
    pub bezel_off: bool,
    /// 管面の外(余白)の描き方。`letterbox::Style::key()` の値
    pub letterbox: String,
    /// 補間 0=ニアレスト 1=バイリニア 2=sharp-bilinear
    pub filter: u32,
    /// ドット復元(1タップ逆フィルタ)の係数 a ×1000。0 = 無効。
    /// R/G/B 独立に掛かる(劣化も3経路で独立に起きているため)。
    /// 既定値の根拠は default_dot_a() を参照。
    pub dot_a_milli: u32,
    pub dots: BTreeMap<(String, Port, u32), DotSettings>,
    /// インターレース時の残光。1.0=前フィールドの行をそのまま残す(既定、チラつき無し)。
    /// 下げるとCRTの残光に近づくが、面全体がフィールドレートでちらつく。
    pub interlace_decay: f32,
    /// 表示する切り出し範囲[画素]。w か h が 0 なら切り出さない(全体を表示)
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
    /// 管面が映す時間窓 [h0,h1,v0,v1](ラインとフレームに対する割合)。
    /// tube_time_based=false のときだけ使う(旧方式)。
    pub window: [f32; 4],
    /// 管面を時間ベースで決める(実CRTと同じ挙動)
    pub tube_time_based: bool,
    /// いまの帯域のモニタプロファイル [H幅, H位置, V幅, V位置]。
    /// pll_divide と位相は帯域ごとに別途持つ(mon_pll)。
    ///
    /// 3モードディスプレイの偏向は「1HSYNC周期でブラウン管の左右をちょうど掃引する」
    /// ように周波数ごとに速度が切り替わる。だから管面の横幅は 1/fH そのもので、
    /// 掃引時間は自由パラメータではない。ここで持つのは「その周期のうち実際に
    /// 管面へ出る割合」と「位置」だけ。1.0なら周期全体が見えるので何も切れない。
    pub mon: [f32; 4],
    /// 機種 × 帯域ごとのモニタプロファイル(CZ-612Dのような3モードディスプレイに相当)。
    /// キーは (`profiles::geo_key`, 帯域[kHz])。垂直周波数でも分けたものは
    /// 帯域の所が `geometry::band_fv_key`(31kHz・55Hz なら 31055)になる。
    ///
    /// ★**帯域だけをキーにしていた頃は、同じ帯域の別機種が値を共有していた。**
    ///   31kHz で X68000 に合わせた管面が、31kHz の FM-TOWNS にもそのまま使われ、
    ///   横位置や幅が大きくずれた。機種を足すたびに起きるので、機種もキーに入れる。
    pub mon_bands: BTreeMap<(String, u32), [f32; 4]>,
    /// 機種 × 帯域ごとの [pll_divide, 位相]。キーは `mon_bands` と同じ。
    ///
    /// pll_divide はモードごとに正解が違い(31kHz 768x512 は1104、15kHz 512x512 は
    /// 1216 など)、位相も帯域ごとに最適値が変わる(ケーブルとTVP内部の遅延は固定[ns]
    /// だが、位相レジスタはドット周期の1/32刻みなのでドットクロックが変われば
    /// 同じ遅延が別の目盛りになる)。1つだけ持つと帯域を切り替えるたびに合わせ直しに
    /// なるので、帯域ごとに覚える。
    pub band_pll: BTreeMap<(String, u32), [u32; 2]>,
    /// 機種ごとに Viewer で選んだデジタルRGB の色の方式(キーは `profiles::geo_key`)。
    /// 選んでいなければプロファイルの既定(main.rs の palette_of)
    pub palettes: BTreeMap<String, crate::palette::Palette>,
    /// 機種ごとに、ユーザーが Viewer で変えた入力設定(伝送形式・ゲインなど)。
    /// キーは (機種のキー, CONFIG キー)。プロファイルの値と同じものは持たない。
    ///
    /// ★**入力設定は Viewer が持ち主。** ボードのレジスタは電源や FPGA の書き直しで
    ///   既定値に戻る。以前は起動時にボードの値を読み込んで受け入れていたので、
    ///   既定値のまま(X68000 の VSOUT がフィールドごとにならず、フィールド極性も
    ///   反転しない)で映し、15kHz のインターレースの偶奇が入れ替わった(2026-11-10)。
    ///   いまはボードを掴むたびに「プロファイル + ここ」を送る
    pub reg_overrides: BTreeMap<(String, u16), u32>,
    /// 管面の位置合わせ(実CRTのH位置/V位置つまみ)

    /// モードごとの設定。キーは "fH[100Hz単位]_vtotal_htotal"。
    /// 同じ31kHzでも 768x512 と 256x256 は同期信号が同一なので、htotal
    /// (= pll_divide)まで含めないと区別できない。pll_divide を合わせた時点で
    /// モードが確定するので、それ以降は自動で復元される。
    /// 値は crop_x,crop_y,crop_w,crop_h,rotate,phase
    /// (古い設定ファイルは phase を持たないので、その場合は既定16を入れる)
    pub modes: BTreeMap<String, [u32; 6]>,
    /// 前回のウィンドウ内寸。次回起動時に復元する
    /// 接続先。番号ごとに覚える(3画面の並びが再起動で入れ替わらないように)
    pub board_sel: BoardSel,
    /// このウィンドウを最後に使っていた時刻(UNIX秒)。**復元の判断に使う。**
    ///
    /// ★**「閉じたら false」では駄目だった。** ウィンドウは別プロセスなので、
    ///   3つ開いて順に閉じると、最後の1つ以外が「個別に閉じられた」ことになり、
    ///   次の起動で1つしか戻らない。閉じた**順序**で結果が変わってしまう。
    /// ★**時刻なら順序に依らない。** 起動時に「最後に使われた時刻」から一定
    ///   時間内に生きていたウィンドウを戻す。3つまとめて終了すれば3つ戻り、
    ///   1つを閉じてしばらく使い続けてから終了すれば、その1つは戻らない。
    ///   クラッシュしても最後の心拍が残るので、そのまま復元できる。
    pub last_used: u64,
    /// ウィンドウ位置。**大きさだけでは並びが戻らない。**
    /// 未知(初回)は None にして OS に任せる
    pub window_x: Option<f32>,
    pub window_y: Option<f32>,
    pub window_w: f32,
    pub window_h: f32,
    /// 配信用クリーン出力ウィンドウを開くか(次回起動時に復元する)
    pub clean_open: bool,
    /// クリーン出力ウィンドウの内寸。**モード切替では変えない**。
    /// 変えると OBS 側のソースサイズが動いて配信が破綻する。
    pub clean_size: [f32; 2],
    /// 録画の動画の画素数。一覧は配信窓と同じ(cleanout::PRESET_GROUPS)
    pub record_size: [f32; 2],
    /// 録画の保存先のフォルダ。空なら「ムービー」の中の RetroCastX
    pub record_dir: String,
    /// 低遅延全画面で present をリフレッシュに合わせるか(`--vsync`)
    pub fullscreen_vsync: bool,
    /// 低遅延全画面で、1フレームを何本の帯に分けて届いたそばから出すか(0 = 分けない)。
    /// 既定は `DEFAULT_FULLSCREEN_SLICES`
    pub fullscreen_slices: u32,
    /// 低遅延全画面を、信号の整数倍で可変リフレッシュのモニタに同期させるか(実験)。
    /// 倍率は自動。使えないモニタでは `fullscreen_slices` と `fullscreen_vsync` に従う
    pub fullscreen_vrr: bool,
    /// ボードのLEDを Viewer から設定するか。false ならボードの既定に任せる
    pub led_control: bool,
    /// ボードのLEDの設定。**ボードには残らない**(電源で既定に戻る)ので、
    /// 繋ぐたびに Viewer が送り直す
    pub leds: crate::leds::LedSettings,
    /// 詳細表示。調査用の数値と細かい設定を出すか。
    /// 既定は off(常用時に見たいものだけにする)。
    pub show_advanced: bool,
    /// クリーン出力ウィンドウのタイトルバーを消すか。
    /// OBS のウィンドウキャプチャはタイトルバーごと取り込むので既定で消す。
    pub clean_undecorated: bool,
}

fn default_clean_size() -> [f32; 2] {
    crate::cleanout::DEFAULT_SIZE
}

/// 端子 `port` で鳴らす系統の既定(bit n = source n)。配線で組になっている1系統
/// (`Port::audio_src`)。表で言えば斜めのチェック
pub fn default_route(port: Port) -> u8 {
    1 << port.audio_src()
}

/// 設定ファイルでの系統の名前(添字 = source)
const SOURCE_KEYS: [&str; crate::audio::N_SOURCES] = ["rgb", "msx", "spdif", "rca"];

/// `rgb+spdif` → bit。`off` は 0。`auto` はその端子の既定の系統
/// (表に「自動」の列があった開発版の書き方。リリースはしていない)
fn parse_route(port: Port, v: &str) -> Option<u8> {
    if v == "off" {
        return Some(0);
    }
    let mut m = 0u8;
    for t in v.split('+') {
        let t = t.trim();
        m |= if t == "auto" { default_route(port) } else { parse_sources(t)? };
    }
    Some(m)
}

/// `rgb+spdif` → bit。`off` は 0
fn parse_sources(v: &str) -> Option<u8> {
    if v == "off" {
        return Some(0);
    }
    let mut m = 0u8;
    for t in v.split('+') {
        m |= 1 << SOURCE_KEYS.iter().position(|k| *k == t.trim())?;
    }
    Some(m)
}

fn format_sources(m: u8) -> String {
    let v: Vec<&str> = SOURCE_KEYS.iter().enumerate()
        .filter(|(i, _)| m & (1 << i) != 0).map(|(_, k)| *k).collect();
    if v.is_empty() { "off".into() } else { v.join("+") }
}

/// 端子ごとの音声を持つ前の設定(`audio_source` / `audio_auto` / `spdif_mix` / `spdif_volume`)
#[derive(Default)]
struct LegacyAudio {
    /// Some(None) は off
    source: Option<Option<u8>>,
    /// None は行が無い(当時の既定は「自動」)
    auto: Option<bool>,
    spdif_mix: bool,
    spdif_volume: Option<f32>,
}

impl LegacyAudio {
    /// ★**前と同じ鳴り方で始まるように移す。** 「自動」の人は既定(斜め)のまま、
    ///   手で選んでいた人はその系統を全部の端子に、S/PDIF を混ぜていた人は全部の
    ///   端子に S/PDIF を足す(混ぜる設定は端子に依らなかったので)。
    fn migrate(&self, s: &mut Settings, has_routes: bool, has_mask: bool, has_gains: bool) {
        let auto = self.auto.unwrap_or(true);
        let manual = match self.source {
            Some(Some(n)) if (n as usize) < crate::audio::N_SOURCES => 1u8 << n,
            _ => 0,
        };
        let spdif = if self.spdif_mix { 1u8 << 2 } else { 0 };
        if !has_routes && (!auto || self.spdif_mix) {
            for p in Port::ALL {
                let m = if auto { default_route(p) } else { manual };
                s.audio_routes.insert(p, m | spdif);
            }
        }
        if !has_mask && self.source.is_some() {
            s.audio_mask = manual | spdif;
        }
        if !has_gains {
            if let Some(v) = self.spdif_volume {
                s.audio_gains[2] = v;
            }
        }
    }
}

#[cfg(test)]
mod audio_route_tests {
    use super::*;

    #[test]
    fn route_parses() {
        assert_eq!(parse_route(Port::Rgb15, "rgb+spdif"), Some(0b0101));
        assert_eq!(parse_route(Port::Rgb15, "off"), Some(0));
        assert_eq!(parse_route(Port::Video, "auto+spdif"), Some(0b1100));
        assert_eq!(parse_route(Port::Rgb15, "bogus"), None);
        assert_eq!(format_sources(0b1001), "rgb+rca");
        assert_eq!(format_sources(0), "off");
    }

    /// 既定は斜め: ビデオ=RCA、21ピン=MSX、15ピン=RGB、デジタルRGB=RCA
    #[test]
    fn default_is_the_wired_source() {
        assert_eq!(default_route(Port::Video), 1 << 3);
        assert_eq!(default_route(Port::Rgb21), 1 << 1);
        assert_eq!(default_route(Port::Rgb15), 1 << 0);
        assert_eq!(default_route(Port::Digital), 1 << 3);
    }

    /// 古い設定(S/PDIF を混ぜる)は、全部の端子で「既定 + S/PDIF」になる
    #[test]
    fn legacy_spdif_mix_becomes_default_plus_spdif() {
        let s = Settings::parse("audio_auto = true\naudio_source = 0\nspdif_mix = true\nspdif_volume = 0.5\n");
        for p in Port::ALL {
            assert_eq!(s.audio_routes.get(&p), Some(&(default_route(p) | 1 << 2)));
        }
        assert_eq!(s.audio_gains[2], 0.5);
        assert_eq!(s.audio_mask, 0b0101);
    }

    /// 手で選んでいた系統は全部の端子に写す。「自動」だけの人は何も書かない
    #[test]
    fn legacy_manual_source_is_kept() {
        let s = Settings::parse("audio_auto = false\naudio_source = 3\n");
        assert_eq!(s.audio_routes.get(&Port::Rgb15), Some(&(1 << 3)));
        let s = Settings::parse("audio_auto = true\naudio_source = 0\n");
        assert!(s.audio_routes.is_empty());
    }

    #[test]
    fn new_keys_round_trip() {
        let mut s = Settings::default();
        s.audio_routes.insert(Port::Rgb15, 1 << 2);
        s.audio_gains = [1.0, 0.8, 1.2, 0.5];
        s.audio_mask = 0b0100;
        s.fullscreen_vrr = true;
        let dir = std::env::temp_dir().join(format!("rcx-audio-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("viewer.conf");
        s.save_to(&path);
        let r = Settings::parse(&std::fs::read_to_string(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r.audio_routes, s.audio_routes);
        assert_eq!(r.audio_gains, s.audio_gains);
        assert_eq!(r.audio_mask, 0b0100);
        assert!(r.fullscreen_vrr);
        // 前の版の設定には項目が無い。勝手にオンにしない
        assert!(!Settings::parse("fullscreen_slices = 8\n").fullscreen_vrr);
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            audio_routes: BTreeMap::new(),
            audio_gains: [1.0; crate::audio::N_SOURCES],
            audio_mask: 0b0001,
            audio_device: None,
            audio_buffer_ms: DEFAULT_AUDIO_BUFFER_MS,
            adj_hue_deg: 0.0,
            adj_saturation: 1.0,
            adj_brightness: 0.0,
            adj_contrast: 1.0,
            adj_gamma: 1.0,
            tune_vbp: 0,
            // ゲートウェアの既定と同じ 0(ラインの頭から取り込む)。以前は 152 で、設定が
            // 新しいときに、ボードの値を読む前の PLL の切り替えで送られて絵の左が欠けた
            tune_hs_offset: 0,
            tune_pll_divide: 1104,
            tune_video_bw: 15,
            tune_phase: 16,
            tune_full_line: false,
            tune_frame_skip: 0,
            frame_skip_fields: false,
            jumbo: false,
            bundle: false,
            ntsc_comb3d: true,
            dots512: true,
            deint_mode: Default::default(),
            // 既定は D-SUB15 の汎用。配っている基板で一番多く使われる端子で、
            // 機種を選ばなくても X68000 / VGA / PC-9801 のどれかとして探せる
            input_port: Port::Rgb15,
            port_profiles: BTreeMap::new(),
            board_inputs: BTreeMap::new(),
            rotate: 0,
            rotations: BTreeMap::new(),
            window: [0.22, 0.94, 0.07, 0.98],
            tube_time_based: true,

            mon: [1.0, 0.0, 1.0, 0.0],
            mon_bands: BTreeMap::new(),
            band_pll: BTreeMap::new(),
            palettes: BTreeMap::new(),
            reg_overrides: BTreeMap::new(),
            modes: BTreeMap::new(),
            // ★**既定は 4:3。** 0(有効映像の比のまま)だと、初めて開いたボードの
            //   管面が 768x512 なら横長・ドット比によってはほぼ正方形になり、
            //   CRT の形にならなかった(2026-11-14 実機)。縦画面は回転で扱う
            tube_aspect: 4.0 / 3.0,
            show_panel: true,
            netcheck_muted: false,
            board_ip: String::new(),
            bezel: String::new(),
            bezel_off: false,
            letterbox: "ruler".into(),
            clean_open: false,
            clean_size: default_clean_size(),
            clean_undecorated: true,
            record_size: [1440.0, 1080.0],
            record_dir: String::new(),
            show_advanced: false,
            fullscreen_vsync: false,
            fullscreen_slices: DEFAULT_FULLSCREEN_SLICES,
            fullscreen_vrr: false,
            led_control: true,
            leds: Default::default(),
            filter: 2,
            dot_a_milli: default_dot_a(),
            dots: BTreeMap::new(),
            interlace_decay: 1.0,
            crop_x: 0,
            crop_y: 0,
            crop_w: 0,
            crop_h: 0,
            // 既定は「自動」。ボードを1枚しか持っていない人が大半なので、
            // 何も設定しなくても繋がるのが正しい
            board_sel: BoardSel::Auto,
            last_used: 0,
            window_x: None,
            window_y: None,
            window_w: 1160.0,
            window_h: 820.0,
        }
    }
}

/// Profile and local settings share the same payload. Keep phase when disabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DotSettings {
    pub mode: crate::dots::Mode,
    pub phase: u32,
    pub inverse: u32,
    pub native_enabled: bool,
    pub native_right: u32,
    pub tail_enabled: bool,
    pub tail: crate::tail::Controls,
}

impl DotSettings {
    pub fn parse(v: &str) -> Option<Self> {
        let mut fields = v.split(',').map(str::trim);
        use crate::dots::Mode;
        let mode = match fields.next()? {
            "0" => Mode::Off, "1" => Mode::Four, "2" => Mode::Two, "3" => Mode::Auto,
            _ => return None,
        };
        let phase = fields.next()?.parse().ok()?;
        let inverse = fields.next()?.parse().ok()?;
        if !(1..=4).contains(&phase) || (mode==Mode::Two && phase>2) || inverse>900 {return None;}
        let field=fields.next().unwrap_or("0");
        let (tail_enabled,tail)=if matches!(field,"rgb"|"linked") {
            use crate::tail::{Coeff,Controls};
            let enabled=match fields.next()? {"1"=>true,"0"=>false,_=>return None};
            let mut value=|max:u8|fields.next()?.parse::<u8>().ok().filter(|v|*v<=max);
            let mut tail=Controls::default();
            for k in &mut tail.two {*k=Coeff(value(80)?,value(45)?);}
            for k in &mut tail.four {*k=Coeff(value(80)?,0);}
            if field=="rgb" {
                tail.migrate_rgb();
            }else{
                tail.common=[Coeff(value(80)?,value(45)?),Coeff(value(80)?,0)];
                tail.individual=[value(1)?==1,value(1)?==1];
            }
            (enabled,tail)
        } else {
            // Migrate the old shared slider into effective coefficients.
            let active=field.parse::<u32>().ok()?;
            let percent=if active==0 {fields.next().unwrap_or("80").parse().ok()?}else{active};
            if !(1..=100).contains(&percent){return None;}
            (active!=0,crate::tail::Controls::legacy(percent))
        };
        // Older profiles encoded the native off state as a zero coefficient.
        let native_enabled = match fields.next() {
            None => inverse != 0,
            Some("0") if field=="linked" => false,
            Some("1") if field=="linked" => true,
            _ => return None,
        };
        let native_right = fields.next().unwrap_or("0").parse::<u32>().ok()?;
        if native_right>450 {return None;}
        fields.next().is_none().then_some(Self{mode,phase,inverse,native_enabled,native_right,tail_enabled,tail})
    }
}

impl std::fmt::Display for DotSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{},{},{}", self.mode as u8, self.phase, self.inverse)?;
        let save_switch = self.native_enabled != (self.inverse != 0) || self.native_right != 0;
        if self.tail_enabled || self.tail!=Default::default() || save_switch {
            write!(f,",linked,{}",self.tail_enabled as u8)?;
            for k in self.tail.two {write!(f,",{},{}",k.0,k.1)?;}
            for k in self.tail.four {write!(f,",{}",k.0)?;}
            let [two,four]=self.tail.common;
            write!(f,",{},{},{},{},{}",two.0,two.1,four.0,self.tail.individual[0] as u8,self.tail.individual[1] as u8)?;
            if save_switch { write!(f,",{}",self.native_enabled as u8)?; }
            if self.native_right != 0 { write!(f,",{}",self.native_right)?; }
        }
        Ok(())
    }
}

/// `mon` の値(H幅, H位置, V幅, V位置)
pub fn parse_mon(v: &str) -> Option<[f32; 4]> {
    let n: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    (n.len() >= 4).then(|| [n[0], n[1], n[2], n[3]])
}

/// `bandpll` の値(pll_divide, 位相)
pub fn parse_pll(v: &str) -> Option<[u32; 2]> {
    let n: Vec<u32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    (n.len() >= 2).then(|| [n[0], n[1].min(31)])
}

/// これだけ離れていたら「別のとき」。1つ閉じてしばらく使い続けたなら、その
/// ウィンドウは前回のセッションに含まれない ─ という線引き。
const RESTORE_GRACE: u64 = 120;

/// 心拍の時刻から「前回いっしょに使われていたウィンドウ」を選ぶ。
///
/// ★**閉じた順序に依らないこと。** 「閉じたら開いていない印を付ける」方式だと、
///   3つ開いて順に閉じたときに最後の1つ以外が個別に閉じられた扱いになり、
///   次の起動で1つしか戻らない。時刻を見れば、まとめて終了したのか、1つだけ
///   閉じてから使い続けたのかを区別できる。
pub fn restore_from_stamps(self_id: u32, stamps: &[(u32, u64)]) -> Vec<u32> {
    let newest = stamps.iter().map(|(_, t)| *t).max().unwrap_or(0);
    if newest == 0 {
        return Vec::new();
    }
    stamps
        .iter()
        .filter(|(id, t)| *id != self_id && *t > 0 && t + RESTORE_GRACE >= newest)
        .map(|(id, _)| *id)
        .collect()
}

impl Settings {
    /// ウィンドウ番号ごとの設定ファイル。
    ///
    /// ★**番号0は従来どおり `viewer.conf`。** ボードを1枚しか持っていない人は
    ///   ずっと0番を使うので、ファイル名が変わって設定が消えたように見えるのは
    ///   避ける。
    /// ★**2つ同時に開くと同じファイルを取り合う。** 後から保存した方が勝つので、
    ///   片方のウィンドウで詰めた画枠パラメータがもう片方に消される。
    /// ★**そもそも画枠パラメータは接続先ごとの値。** 別の機械が繋がっている
    ///   のだから pll_divide も位相もゲインも違って当たり前。
    pub fn path_for_slot(id: u32) -> PathBuf {
        let p = Self::path();
        if id == 0 {
            p
        } else {
            p.with_file_name(format!("viewer-{id}.conf"))
        }
    }

    /// 番号 `id` の設定を読む(いま使っている設定とは別に覗く。復元の判断用)。
    pub fn peek_slot(id: u32) -> Self {
        Self::parse(&std::fs::read_to_string(Self::path_for_slot(id)).unwrap_or_default())
    }

    pub fn now_unix() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// 前回いっしょに使われていたウィンドウ番号(自分は除く)。
    ///
    /// 「最後に使われた時刻」から `GRACE` 秒以内に生きていたものを、同じ
    /// セッションだったとみなす。
    pub fn slots_to_restore(self_id: u32, max: u32) -> Vec<u32> {
        let stamps: Vec<(u32, u64)> =
            (0..max).map(|id| (id, Self::peek_slot(id).last_used)).collect();
        restore_from_stamps(self_id, &stamps)
    }

    pub fn path() -> PathBuf {
        // Windows では XDG_CONFIG_HOME も HOME も無いことが多い。そのまま
        // フォールバックすると「.」= カレントディレクトリに作ってしまい、
        // 起動した場所ごとに設定が散らばる(実機のWindowsで確認)。
        // APPDATA(= C:\Users\<user>\AppData\Roaming)を先に見る。
        let base = BASE_DIR.get().cloned()
            .or_else(platform_base)
            .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|h| PathBuf::from(h).join("AppData").join("Roaming"))
            })
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("retrocastx").join("viewer.conf")
    }

    pub fn load_slot(id: u32) -> Self {
        Self::parse(&std::fs::read_to_string(Self::path_for_slot(id)).unwrap_or_default())
    }

    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        // 端子を持つ前の設定ファイル(source_profile と帯域だけのキー)。読み終えてから
        // 新しい形へ移す(行の順序に依らないように)
        let mut legacy_profile: Option<String> = None;
        let mut has_port = false;
        let mut legacy_mon: BTreeMap<u32, [f32; 4]> = BTreeMap::new();
        let mut legacy_pll: BTreeMap<u32, [u32; 2]> = BTreeMap::new();
        // 端子ごとの音声を持つ前の設定(1系統 + S/PDIF を混ぜる)。読み終えてから移す
        let mut legacy_audio = LegacyAudio::default();
        let mut separate_arcade_gains = false;
        let mut has_routes = false;
        let mut has_mask = false;
        let mut has_gains = false;
        let text = text.to_string();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "volume" => {
                    if let Ok(x) = v.parse::<f32>() {
                        s.volume = x.clamp(0.0, 1.5);
                    }
                }
                "muted" => s.muted = v == "true",
                "tune_vbp" => { if let Ok(x) = v.parse() { s.tune_vbp = x } }
                "tune_hs_offset" => { if let Ok(x) = v.parse() { s.tune_hs_offset = x } }
                "tune_pll_divide" => { if let Ok(x) = v.parse() { s.tune_pll_divide = x } }
                // 表示倍率まわりの設定は撤去した。表示の形は管面(tube_aspect と
                // モニタプロファイル)が決めるので、ドット数に対する倍率や整数倍の
                // 概念が要らない。枠線と外側の色も、幾何がGPU側へ移って
                // キャプチャ範囲ではなく管面の外周を指すようになったのでやめた。
                "integer_scale" | "show_border" | "backdrop" | "vscale" => {}
                // pll_divide の比例計算(target w)は撤去した。実測が信用できないと
                // 上限まで走るので、いまはスペクトルから求める「自動調整」を使う
                "tune_target_w" | "tune_snap8" => {}
                // インターレースの設定は撤去した(すべて測定から決まる)。
                // 古い設定ファイルにこれらの行が残っていても読み捨てる
                "tune_interlace" | "tune_f2_row" | "tune_field_swap"
                    | "tune_field_src" => {}
                "tune_video_bw" => { if let Ok(x) = v.parse() { s.tune_video_bw = x } }
                "tune_phase" => { if let Ok(x) = v.parse::<u8>() { s.tune_phase = x.min(31) } }
                // 古い版へ戻したときのために書き続けている。新しい版は input_port と
                // port_profile.* を正とし、これは端子を持たない設定からの移行にだけ使う
                "separate_arcade_gains" => separate_arcade_gains = v == "true",
                "source_profile" => legacy_profile = Some(v.to_string()),
                "input_port" => {
                    if let Some(p) = Port::from_key(v) {
                        s.input_port = p;
                        has_port = true;
                    }
                }
                k if k.starts_with("port_profile.") => {
                    if let Some(p) = Port::from_key(&k[13..]) {
                        s.port_profiles.insert(p, v.to_string());
                    }
                }
                // ボードごとの端子と機種: `board_input@<mac>` / `board_profile@<mac>.<端子>`
                k if k.starts_with("board_input@") => {
                    if let (Some(m), Some(p)) = (parse_mac_key(&k[12..]), Port::from_key(v)) {
                        s.board_inputs.entry(m).or_default().port = p;
                    }
                }
                k if k.starts_with("board_profile@") => {
                    let Some((m, port)) = k[14..].split_once('.') else { continue };
                    if let (Some(m), Some(p)) = (parse_mac_key(m), Port::from_key(port)) {
                        s.board_inputs.entry(m).or_default().profiles.insert(p, v.to_string());
                    }
                }
                "tune_full_line" => s.tune_full_line = v == "true",
                "tune_frame_skip" => { if let Ok(x) = v.parse::<u8>() { s.tune_frame_skip = x.min(7) } }
                "frame_skip_fields" => s.frame_skip_fields = v == "true",
                "jumbo" => s.jumbo = v == "true",
                "bundle" => s.bundle = v == "true",
                "ntsc_comb3d" => s.ntsc_comb3d = v != "false",
                "dots512" => s.dots512 = v != "false",
                "deint_mode" => {
                    if let Some(d) = crate::assembler::Deint::from_key(v) { s.deint_mode = d }
                }
                k if k.starts_with("rotate@") => {
                    if let Ok(r @ 0..=3) = v.parse::<u32>() {
                        s.rotations.insert(k[7..].to_string(), r);
                    }
                }
                "rotate" => {
                    if let Ok(x) = v.parse::<u32>() {
                        s.rotate = if x < 4 { x } else { 0 };
                    }
                }
                k if k.starts_with("mode.") => {
                    let nums: Vec<u32> =
                        v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if nums.len() >= 5 {
                        let ph = if nums.len() >= 6 { nums[5].min(31) } else { 16 };
                        s.modes.insert(k[5..].to_string(),
                                       [nums[0], nums[1], nums[2], nums[3], nums[4], ph]);
                    }
                }
                "tube_time_based" => { s.tube_time_based = v == "true" }
                // 旧方式(掃引時間を絶対時間で持つ)のキーは読み捨てる。
                // 管面の横幅は 1/fH そのものなので、掃引時間は設定項目ではない。
                "tube_span_us" | "tube_span_ms" | "tube_link_v" | "tube_v_trim"
                    | "tube_fit_margin" | "tube_off_us" | "tube_off_ms" => {}
                k if k.starts_with("band.") => {}
                "mon" => {
                    let n: Vec<f32> =
                        v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if n.len() >= 4 { s.mon = [n[0], n[1], n[2], n[3]] }
                }
                // 機種 × 帯域: `bandpll@x68000.31` / `mon@auto-rgb15.24`
                // 機種 × 帯域 × 垂直周波数: `mon@x68000.31v55`(geometry::key_to_str)
                k if k.starts_with("bandpll@") || k.starts_with("mon@") => {
                    let rest = &k[k.find('@').unwrap() + 1..];
                    let Some((geo, khz)) = rest.rsplit_once('.') else { continue };
                    let Some(khz) = crate::geometry::key_from_str(khz) else { continue };
                    if k.starts_with("mon@") {
                        if let Some(m) = parse_mon(v) {
                            s.mon_bands.insert((geo.to_string(), khz), m);
                        }
                    } else if let Some(p) = parse_pll(v) {
                        s.band_pll.insert((geo.to_string(), khz), p);
                    }
                }
                // 機種ごとのデジタルRGB の色の方式: `palette@pc6001mk2sr = pc6001`
                k if k.starts_with("palette@") => {
                    if let Some(p) = crate::palette::Palette::from_key(v) {
                        s.palettes.insert(k[8..].to_string(), p);
                    }
                }
                // 機種ごとの入力設定の変更: `reg@x68000.0x0036 = 0`
                k if k.starts_with("reg@") => {
                    let Some((prof, key)) = k[4..].rsplit_once('.') else { continue };
                    let key = key.trim_start_matches("0x");
                    if let (Ok(key), Ok(v)) = (u16::from_str_radix(key, 16), v.parse::<u32>()) {
                        s.reg_overrides.insert((prof.to_string(), key), v);
                    }
                }
                // 帯域だけのキー(旧形式)
                k if k.starts_with("bandpll.") => {
                    if let (Ok(khz), Some(p)) = (k[8..].parse::<u32>(), parse_pll(v)) {
                        legacy_pll.insert(khz, p);
                    }
                }
                k if k.starts_with("mon.") => {
                    if let (Ok(khz), Some(m)) = (k[4..].parse::<u32>(), parse_mon(v)) {
                        legacy_mon.insert(khz, m);
                    }
                }
                "window" => {
                    let v: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if v.len() == 4 { s.window = [v[0], v[1], v[2], v[3]] }
                }
                "tube_aspect" => {
                    if let Ok(x) = v.parse::<f32>() {
                        s.tube_aspect = if (0.0..=10.0).contains(&x) { x } else { 0.0 };
                    }
                }
                "bezel" => s.bezel = v.to_string(),
                "show_panel" => s.show_panel = v != "false",
                "netcheck_muted" => s.netcheck_muted = v == "true",
                "board_ip" => s.board_ip = v.to_string(),
                "bezel_off" => s.bezel_off = v == "true",
                "letterbox" => s.letterbox = v.to_string(),
                "clean_open" => s.clean_open = v == "true",
                "clean_undecorated" => s.clean_undecorated = v == "true",
                "show_advanced" => s.show_advanced = v == "true",
                "audio_auto" => legacy_audio.auto = Some(v != "false"),
                "spdif_mix" => legacy_audio.spdif_mix = v == "true",
                "audio_mask" => {
                    if let Some(m) = parse_sources(v) {
                        s.audio_mask = m;
                        has_mask = true;
                    }
                }
                "audio_gains" => {
                    let a: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if a.len() == crate::audio::N_SOURCES {
                        for (g, x) in s.audio_gains.iter_mut().zip(a) {
                            *g = x.clamp(0.0, 2.0);
                        }
                        has_gains = true;
                    }
                }
                k if k.starts_with("audio_route.") => {
                    let p = Port::from_key(&k[12..]);
                    if let Some((p, m)) = p.and_then(|p| Some((p, parse_route(p, v)?))) {
                        if m != default_route(p) {
                            s.audio_routes.insert(p, m);
                        }
                        has_routes = true;
                    }
                }
                "fullscreen_vsync" => s.fullscreen_vsync = v == "true",
                "fullscreen_vrr" => s.fullscreen_vrr = v == "true",
                "fullscreen_slices" => {
                    s.fullscreen_slices = v.parse().unwrap_or(DEFAULT_FULLSCREEN_SLICES).min(32)
                }
                "led_control" => s.led_control = v != "false",
                "leds" => {
                    // led_idle が先に読まれていることもあるので、切断中は残す
                    if let Some(l) = crate::leds::LedSettings::parse(v) {
                        s.leds = crate::leds::LedSettings { idle: s.leds.idle, ..l };
                    }
                }
                // 小亀のLEDの切断中の動作。leds の行とは分けてある(leds.rs の format)
                "led_idle" => {
                    if let Some(i) = crate::leds::Idle::from_key(v) { s.leds.idle = i }
                }
                "spdif_volume" => {
                    if let Ok(x) = v.parse::<f32>() { legacy_audio.spdif_volume = Some(x.clamp(0.0, 1.5)) }
                }
                "clean_size" => {
                    let a: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    // 極端な値で開くと画面外に出て閉じられなくなるので範囲を切る
                    if a.len() == 2 && (160.0..=8192.0).contains(&a[0])
                        && (120.0..=8192.0).contains(&a[1]) {
                        s.clean_size = [a[0], a[1]];
                    }
                }
                // 一覧にある大きさだけ。エンコーダが受けない値(奇数など)を入れない
                "record_size" => {
                    let a: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if let Some((_, p)) = crate::cleanout::presets().find(|(_, p)| p[..] == a[..]) {
                        s.record_size = *p;
                    }
                }
                "record_dir" => s.record_dir = v.to_string(),
                "filter" => { if let Ok(x) = v.parse::<u32>() { s.filter = x.min(2) } }
                k if k.starts_with("dots@") => {
                    let Some((owner, pll)) = k[5..].rsplit_once('.') else { continue };
                    let Some((key, port)) = owner.rsplit_once('.') else { continue };
                    if let (Some(port), Ok(pll), Some(d)) =
                        (Port::from_key(port), pll.parse(), DotSettings::parse(v)) {
                        s.dots.insert((key.to_string(), port, pll), d);
                    }
                }
                "dot_a_milli" => { if let Ok(x) = v.parse::<u32>() { s.dot_a_milli = x.min(900) } }
                "interlace_decay" => {
                    if let Ok(x) = v.parse::<f32>() { s.interlace_decay = x.clamp(0.0, 1.0) }
                }
                "crop_x" => { if let Ok(x) = v.parse() { s.crop_x = x } }
                "crop_y" => { if let Ok(x) = v.parse() { s.crop_y = x } }
                "crop_w" => { if let Ok(x) = v.parse() { s.crop_w = x } }
                "crop_h" => { if let Ok(x) = v.parse() { s.crop_h = x } }
                "board_sel" => {
                    if let Some(x) = BoardSel::parse(v) { s.board_sel = x }
                }
                "last_used" => { if let Ok(x) = v.parse() { s.last_used = x } }
                "window_x" => { s.window_x = v.parse::<f32>().ok() }
                "window_y" => { s.window_y = v.parse::<f32>().ok() }
                "window_w" => {
                    if let Ok(x) = v.parse::<f32>() {
                        s.window_w = x.clamp(480.0, 8192.0);
                    }
                }
                "window_h" => {
                    if let Ok(x) = v.parse::<f32>() {
                        s.window_h = x.clamp(360.0, 8192.0);
                    }
                }
                "audio_source" => {
                    legacy_audio.source = Some(if v == "off" { None } else { v.parse().ok() });
                }
                "audio_device" => {
                    s.audio_device = if v.is_empty() { None } else { Some(v.to_string()) };
                }
                "audio_buffer_ms" => {
                    if let Ok(x) = v.parse::<u32>() {
                        s.audio_buffer_ms = x.clamp(5, 500);
                    }
                }
                _ => {}
            }
        }
        legacy_audio.migrate(&mut s, has_routes, has_mask, has_gains);
        // 端子を持たない設定からの移行。選んでいた機種の端子へ置く
        // (「自動」は D-SUB15 の汎用)
        if !has_port {
            if let Some(key) = legacy_profile {
                let port = profiles::by_key(&key).map_or(Port::Rgb15, |p| p.port);
                s.input_port = port;
                s.port_profiles.insert(port, key);
            }
        }
        // ★**旧形式の帯域ごとの値は、全部の機種へ写す。** どの機種で合わせた値かは
        //   ファイルに残っていないので、選んでいた機種にだけ渡すと、ほかの機種へ
        //   切り替えたときに合わせ直しになる。全部へ写せば、更新した直後は以前と
        //   同じ見え方で始まり、以後は機種ごとに分かれていく。
        //
        // ★**ただし漂った帯域は写さない。** 何も繋がっていない入力では fH が
        //   範囲外をゆっくり漂うので、`mon.40`〜`mon.75` のような実在しない帯域が
        //   既定値のまま大量に残っている(実際の設定ファイルで37帯域あった)。
        //   既定値の管面は写さなくても同じ既定値が使われるので、捨てても何も
        //   失わない。PLL は、意味のある管面を持つ帯域と標準の 15/24/31kHz だけ写す。
        //
        // ★**`input_port` のあるファイル(この版が書いたもの)では写さない。** 旧形式の
        //   値は古い版へ戻したとき用にいまの機種の分だけ書いているので、写すと
        //   その機種の値がほかの機種の空いている帯域へ毎回染み出す。
        legacy_mon.retain(|_, m| *m != Self::default().mon);
        legacy_pll.retain(|b, _| legacy_mon.contains_key(b) || [15, 24, 31].contains(b));
        if !has_port && (!legacy_mon.is_empty() || !legacy_pll.is_empty()) {
            let geos = profiles::PROFILES
                .iter()
                .map(|p| p.key.to_string())
                .chain(Port::ALL.into_iter().filter(|p| p.has_generic() && p.uses_tvp())
                           .map(|p| profiles::geo_key(p, "")));
            for g in geos {
                for (khz, m) in &legacy_mon {
                    s.mon_bands.entry((g.clone(), *khz)).or_insert(*m);
                }
                for (khz, p) in &legacy_pll {
                    s.band_pll.entry((g.clone(), *khz)).or_insert(*p);
                }
            }
        }
        // ★**合わせる前の既定(1/0/1/0)と同じ管面は捨てる。** 0.18.0 より前の版は、
        //   映しただけのモードでもそのときの値を覚えていたので、合わせていない
        //   「1周期まるごと」の値が「その帯域で合わせた値」として残っている。0.18.0 は
        //   帯域ごとの値を組み込みの既定(有効映像が管面の 90%)より先に引くので、
        //   それが既定を隠し、目盛りが 0 から始まって絵が中央からずれた(iPhone で発生。
        //   「既定に戻す」で直った)。1/0/1/0 は既定そのものなので、捨てても何も失わない
        let untouched = Self::default().mon;
        s.mon_bands.retain(|_, m| *m != untouched);
        s.migrate_merged_profiles();
        if !separate_arcade_gains && s.reg_overrides.keys().any(|(_, k)| profiles::GAIN_KEYS.contains(k)) {
            s.migrate_arcade_gains(&crate::userprof::load_all());
        }
        s
    }

    fn migrate_arcade_gains(&mut self, users: &[crate::userprof::UserProfile]) {
        for port in [Port::Rgb21, Port::Rgb15] {
            let base = profiles::regs_profile(port, profiles::by_key(profiles::ARCADE)).unwrap();
            // 旧版の自作機種は作成した端子だけで選べた。その端子の調整を引き継ぐ。
            let machines = users.iter().filter(|u| u.port == port && u.base == profiles::ARCADE)
                .map(|u| u.key.as_str()).chain(std::iter::once(profiles::ARCADE));
            for machine in machines {
                let owner = profiles::arcade_gain_owner(port, machine);
                for key in profiles::GAIN_KEYS {
                    if let Some(&value) = self.reg_overrides.get(&(base.key.into(), key)) {
                        self.reg_overrides.entry((owner.clone(), key)).or_insert(value);
                    }
                }
            }
        }
    }

    /// 1つにまとめた機種の古いキーを新しいキーへ移す(`profiles::migrate_key`)。
    ///
    /// 選んでいた機種は新しいキーに、その機種で覚えた管面・PLL・色の方式は
    /// 端子付きの `geo_key`(`msx15` → `msx-rgb15`)に移す。入力設定の変更
    /// (`reg@`)は入力設定を書くプロファイルのキーで覚えているので、その端子で
    /// 実際に書くプロファイル(`profiles::regs_profile`)へ移す。どれも新しいキーに
    /// 値があれば、そちらを残す
    fn migrate_merged_profiles(&mut self) {
        let fix = |key: &mut String| {
            if let Some((new, _)) = profiles::migrate_key(key) {
                *key = new.to_string();
            }
        };
        self.port_profiles.values_mut().for_each(fix);
        for bi in self.board_inputs.values_mut() {
            bi.profiles.values_mut().for_each(fix);
        }
        fn rekey<K: Ord + Clone, V>(m: &mut BTreeMap<K, V>, f: impl Fn(&K) -> Option<K>) {
            let old: Vec<K> = m.keys().filter(|k| f(k).is_some()).cloned().collect();
            for k in old {
                let v = m.remove(&k).unwrap();
                m.entry(f(&k).unwrap()).or_insert(v);
            }
        }
        let geo = |g: &String| profiles::migrate_key(g).map(|(k, p)| profiles::geo_key(p, k));
        rekey(&mut self.mon_bands, |(g, b)| geo(g).map(|g| (g, *b)));
        rekey(&mut self.band_pll, |(g, b)| geo(g).map(|g| (g, *b)));
        rekey(&mut self.palettes, geo);
        rekey(&mut self.reg_overrides, |(g, r)| {
            let (k, p) = profiles::migrate_key(g)?;
            Some((profiles::regs_profile(p, profiles::by_key(k))?.key.to_string(), *r))
        });
    }

    /// いま選んでいる機種のキー。空文字は汎用
    pub fn source_profile(&self) -> &str {
        self.port_profiles
            .get(&self.input_port)
            .map_or(self.input_port.default_profile(), |s| s.as_str())
    }

    /// いまの機種の、帯域ごとの管面(低遅延全画面へ渡す)
    pub fn mon_bands_for_current(&self) -> BTreeMap<u32, [f32; 4]> {
        let geo = profiles::geo_key(self.input_port, self.source_profile());
        self.mon_bands
            .iter()
            .filter(|((g, _), _)| *g == geo)
            .map(|((_, k), v)| (*k, *v))
            .collect()
    }

    pub fn save_slot(&self, id: u32) {
        self.save_to(&Self::path_for_slot(id));
    }

    fn save_to(&self, path: &std::path::Path) {
        if let Some(dir) = path.parent() {
            if std::fs::create_dir_all(dir).is_err() {
                return;
            }
        }
        let body = format!(
            "# RetroCast X settings (自動生成。消しても既定値で起動する)\n\
             volume = {:.3}\n\
             muted = {}\n\
             audio_mask = {}\n\
             audio_gains = {}\n\
             audio_device = {}\n\
             audio_buffer_ms = {}\n\
             tune_vbp = {}\n\
             tune_hs_offset = {}\n\
             tune_pll_divide = {}\n\
             tune_video_bw = {}\n\
             tune_phase = {}\n\
             source_profile = {}\n\
             tune_full_line = {}\n\
             tune_frame_skip = {}\n\
             frame_skip_fields = {}\n\
             jumbo = {}\n\
             bundle = {}\n\
             ntsc_comb3d = {}\n\
             dots512 = {}\n\
             deint_mode = {}\n\
             tube_time_based = {}\n\
             mon = {:.4},{:.4},{:.4},{:.4}\n\
             rotate = {}\n\
             window = {:.4},{:.4},{:.4},{:.4}\n\
             tube_aspect = {:.4}\n\
             bezel = {}\n\
             show_panel = {}\n\
             netcheck_muted = {}\n\
             board_ip = {}\n\
             bezel_off = {}\n\
             letterbox = {}\n\
             filter = {}\n\
             dot_a_milli = {}\n\
             interlace_decay = {}\n\
             crop_x = {}\n\
             crop_y = {}\n\
             crop_w = {}\n\
             crop_h = {}\n\
             board_sel = {}\n\
             last_used = {}\n\
             window_x = {}\n\
             window_y = {}\n\
             window_w = {:.0}\n\
             window_h = {:.0}\n\
             clean_open = {}\n\
             clean_size = {:.0},{:.0}\n\
             clean_undecorated = {}\n\
             record_size = {:.0},{:.0}\n\
             record_dir = {}\n\
             show_advanced = {}\n\
             fullscreen_vsync = {}\n\
             fullscreen_slices = {}\n\
             fullscreen_vrr = {}\n\
             led_control = {}\n\
             leds = {}\n\
             led_idle = {}\n",
            self.volume,
            self.muted,
            format_sources(self.audio_mask),
            self.audio_gains.iter().map(|g| format!("{g:.3}")).collect::<Vec<_>>().join(","),
            self.audio_device.clone().unwrap_or_default(),
            self.audio_buffer_ms,
            self.tune_vbp,
            self.tune_hs_offset,
            self.tune_pll_divide,
            self.tune_video_bw,
            self.tune_phase,
            self.source_profile(),
            self.tune_full_line,
            self.tune_frame_skip,
            self.frame_skip_fields,
            self.jumbo,
            self.bundle,
            self.ntsc_comb3d,
            self.dots512,
            self.deint_mode.key(),
            self.tube_time_based,
            self.mon[0], self.mon[1], self.mon[2], self.mon[3],
            self.rotate,
            self.window[0],
            self.window[1],
            self.window[2],
            self.window[3],
            self.tube_aspect,
            self.bezel,
            self.show_panel,
            self.netcheck_muted,
            self.board_ip,
            self.bezel_off,
            self.letterbox,
            self.filter,
            self.dot_a_milli,
            self.interlace_decay,
            self.crop_x,
            self.crop_y,
            self.crop_w,
            self.crop_h,
            self.board_sel.to_text(),
            self.last_used,
            self.window_x.map(|v| format!("{v:.0}")).unwrap_or_default(),
            self.window_y.map(|v| format!("{v:.0}")).unwrap_or_default(),
            self.window_w,
            self.window_h,
            self.clean_open,
            self.clean_size[0], self.clean_size[1],
            self.clean_undecorated,
            self.record_size[0], self.record_size[1],
            self.record_dir,
            self.show_advanced,
            self.fullscreen_vsync,
            self.fullscreen_slices,
            self.fullscreen_vrr,
            self.led_control,
            self.leds.format(),
            self.leds.idle.key(),
        );
        let mut body = body;
        body.push_str(&format!("input_port = {}\n", self.input_port.key()));
        for (port, key) in &self.port_profiles {
            body.push_str(&format!("port_profile.{} = {key}\n", port.key()));
        }
        for (port, m) in &self.audio_routes {
            body.push_str(&format!("audio_route.{} = {}\n", port.key(), format_sources(*m)));
        }
        for (mac, bi) in &self.board_inputs {
            let m = mac_key(mac);
            body.push_str(&format!("board_input@{m} = {}\n", bi.port.key()));
            for (port, key) in &bi.profiles {
                body.push_str(&format!("board_profile@{m}.{} = {key}\n", port.key()));
            }
        }
        use crate::geometry::{key_fv, key_to_str};
        for ((geo, khz), v) in &self.band_pll {
            body.push_str(&format!("bandpll@{geo}.{} = {},{}\n", key_to_str(*khz), v[0], v[1]));
        }
        for ((key, port, pll), d) in &self.dots {
            body.push_str(&format!("dots@{key}.{}.{pll} = {d}\n", port.key()));
        }
        body.push_str("separate_arcade_gains = true\n");
        for ((prof, key), v) in &self.reg_overrides {
            body.push_str(&format!("reg@{prof}.0x{key:04x} = {v}\n"));
        }
        for (key, r) in &self.rotations {
            body.push_str(&format!("rotate@{key} = {r}\n"));
        }
        for (geo, p) in &self.palettes {
            body.push_str(&format!("palette@{geo} = {}\n", p.key()));
        }
        for ((geo, khz), v) in &self.mon_bands {
            body.push_str(&format!(
                "mon@{geo}.{} = {},{},{},{}\n", key_to_str(*khz), v[0], v[1], v[2], v[3]));
        }
        // ★**古い版の形でも、いまの機種の分だけ書く。** 0.14 以前の Viewer は
        //   `mon@…` を知らず、無いと管面を全帯域とも既定値(1,0,1,0)で始めて
        //   そのまま保存する(実機で発生: この版を試したあと入れてある版に戻したら、
        //   X68000 の管面が消えた)。読むときは `mon@…` が優先なので害は無い
        let geo = profiles::geo_key(self.input_port, self.source_profile());
        // 旧形式は帯域だけのキーしか表せない(垂直周波数付きは書かない)
        for ((g, khz), v) in &self.band_pll {
            if *g == geo && key_fv(*khz).is_none() {
                body.push_str(&format!("bandpll.{khz} = {},{}\n", v[0], v[1]));
            }
        }
        for (khz, v) in self.mon_bands_for_current() {
            if key_fv(khz).is_none() {
                body.push_str(&format!("mon.{khz} = {},{},{},{}\n", v[0], v[1], v[2], v[3]));
            }
        }
        for (k, v) in &self.modes {
            body.push_str(&format!(
                "mode.{k} = {},{},{},{},{},{}\n",
                v[0], v[1], v[2], v[3], v[4], v[5]));
        }
        // 書けなくても致命的ではないので黙って諦める(次回は既定値で起動する)
        if let Ok(mut f) = std::fs::File::create(path) {
            let _ = f.write_all(body.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ★**まとめて終了したら全部戻る。** 3画面筐体では並びそのものが設定で、
    ///   毎回開き直すのでは使い物にならない。
    #[test]
    fn restores_windows_closed_together() {
        let t = 1_800_000_000u64;
        // 3つを数秒差で閉じた
        let stamps = [(0, t), (1, t - 3), (2, t - 7)];
        assert_eq!(restore_from_stamps(0, &stamps), vec![1, 2]);
        // ★**閉じた順序で結果が変わらないこと。** どれが最後でも同じ3つ。
        let stamps = [(0, t - 7), (1, t), (2, t - 3)];
        assert_eq!(restore_from_stamps(0, &stamps), vec![1, 2]);
    }

    /// 1つ閉じてしばらく使い続けたなら、その1つは戻らない。
    #[test]
    fn does_not_restore_a_window_closed_long_ago() {
        let t = 1_800_000_000u64;
        let stamps = [(0, t), (1, t - RESTORE_GRACE - 1), (2, t - 10)];
        assert_eq!(restore_from_stamps(0, &stamps), vec![2]);
    }

    /// 使ったことのない番号(心拍0)は戻さない。
    #[test]
    fn ignores_never_used_slots() {
        let t = 1_800_000_000u64;
        let stamps = [(0, t), (1, 0), (2, 0)];
        assert!(restore_from_stamps(0, &stamps).is_empty());
        assert!(restore_from_stamps(0, &[(0, 0), (1, 0)]).is_empty());
    }

    #[test]
    fn board_sel_roundtrips() {
        for v in [
            BoardSel::Auto,
            BoardSel::None,
            BoardSel::Mac([0x74, 0xc9, 0x0f, 0x7c, 0x84, 0x29]),
        ] {
            assert_eq!(BoardSel::parse(&v.to_text()), Some(v), "{v:?}");
        }
        // 読めない値は既定へ落とさず None を返す(呼び側が既定を保つ)
        assert_eq!(BoardSel::parse("zzz"), None);
    }

    /// 端子を持つ前の設定ファイルを読んだとき、選んでいた機種の端子へ移り、
    /// 帯域だけの管面・PLL が全部の機種へ写ること。
    #[test]
    fn migrates_band_only_settings_to_every_profile() {
        let s = Settings::parse(
            "source_profile = msx\nmon.15 = 0.9,0.1,0.95,0\nbandpll.31 = 1104,12\n");
        assert_eq!(s.input_port, Port::Rgb21);
        assert_eq!(s.source_profile(), "msx");
        for geo in ["msx", "x68000", "pc98", "auto-rgb15", "auto-rgb21"] {
            assert_eq!(s.mon_bands.get(&(geo.into(), 15)), Some(&[0.9, 0.1, 0.95, 0.0]), "{geo}");
            assert_eq!(s.band_pll.get(&(geo.into(), 31)), Some(&[1104, 12]), "{geo}");
        }
        // 「自動」は D-SUB15 の汎用
        let s = Settings::parse("source_profile = \n");
        assert_eq!((s.input_port, s.source_profile()), (Port::Rgb15, ""));
    }

    /// 未接続で漂ってできた帯域(既定値の管面)は写さない。実在の帯域は写す
    #[test]
    fn migration_drops_drifted_bands() {
        let s = Settings::parse(
            "source_profile = composite\n\
             mon.31 = 0.697,-0.086,0.788,-0.022\nmon.47 = 1,0,1,0\nmon.1000 = 0.8,0,1,0\n\
             bandpll.31 = 1104,16\nbandpll.47 = 1104,16\nbandpll.15 = 1820,10\n");
        assert_eq!(s.input_port, Port::Video);
        assert!(s.mon_bands.contains_key(&("x68000".into(), 31)));
        assert!(s.mon_bands.contains_key(&("composite".into(), 1000)));
        assert!(s.band_pll.contains_key(&("msx".into(), 15)));
        assert!(!s.mon_bands.keys().any(|(_, b)| *b == 47), "漂った帯域の管面が残った");
        assert!(!s.band_pll.keys().any(|(_, b)| *b == 47), "漂った帯域の PLL が残った");
    }

    /// 新しい形は書いて読み直しても同じになる。機種ごとの値が混ざらないこと
    #[test]
    fn port_and_per_profile_geometry_roundtrip() {
        let mut s = Settings::default();
        s.input_port = Port::Video;
        s.port_profiles.insert(Port::Video, "svideo".into());
        s.port_profiles.insert(Port::Rgb15, "pc98".into());
        s.mon_bands.insert(("x68000".into(), 31), [0.9, -0.05, 0.95, 0.0]);
        s.mon_bands.insert(("vga".into(), 31), [0.95, 0.01, 1.0, 0.0]);
        s.dots.insert(("u:msx.test".into(), Port::Rgb21, 1368), DotSettings::parse("1,3,120").unwrap());
        s.dots.insert(("u:msx.test".into(), Port::Rgb15, 1368), DotSettings::parse("0,4,0").unwrap());
        for payload in ["1,4,100", "2,2,50", "3,3,0", "3,2,0,80", "2,1,250,100"] {
            let parsed=DotSettings::parse(payload).unwrap();
            assert_eq!(DotSettings::parse(&parsed.to_string()),Some(parsed));
        }
        for payload in ["0,2,0","0,2,305"] {
            let mut parsed=DotSettings::parse(payload).unwrap();
            assert_eq!(parsed.native_enabled,parsed.inverse!=0);
            assert_eq!(parsed.native_right,0);
            parsed.native_enabled=!parsed.native_enabled;
            parsed.native_right=85;
            assert_eq!(DotSettings::parse(&parsed.to_string()),Some(parsed));
        }
        let mut dots=DotSettings::parse("3,2,0,0,63").unwrap();
        assert!(!dots.tail_enabled);
        assert_eq!(dots.tail.two[0],crate::tail::Coeff(35,12));
        dots.tail.two[1]=crate::tail::Coeff(51,7);
        dots.tail.four[2]=crate::tail::Coeff(33,0);
        dots.tail.individual=[false,true];
        let legacy=DotSettings::parse("3,2,0,rgb,1,50,9,43,11,44,15,20,20,20").unwrap();
        assert_eq!(legacy.tail.common[0],crate::tail::Coeff(46,12));
        assert_eq!(legacy.tail.individual,[false,false]);
        assert_eq!(legacy.tail.two[0],crate::tail::Coeff(50,9));
        assert_eq!(DotSettings::parse(&dots.to_string()),Some(dots));
        assert!(DotSettings::parse("3,2,0,rgb,1,81,0,0,0,0,0,0,0,0").is_none());
        assert!(DotSettings::parse("3,2,0,0,101").is_none());
        assert!(DotSettings::parse("2,3,0").is_none());
        assert!(DotSettings::parse("3,1,0,101").is_none());
        assert!(DotSettings::parse("1,5,0").is_none());
        assert!(DotSettings::parse("0,2,901").is_none());
        s.band_pll.insert(("auto-rgb15".into(), 24), [848, 7]);
        // 帯域 × 垂直周波数のキーも残る(31kHz の 55Hz と 60Hz を別に持つ)
        let k55 = crate::geometry::band_fv_key(31, 55);
        let k60 = crate::geometry::band_fv_key(31, 60);
        s.mon_bands.insert(("x68000".into(), k55), [0.8, -0.04, 0.9, 0.0]);
        s.mon_bands.insert(("x68000".into(), k60), [0.7, -0.03, 0.8, 0.0]);
        s.band_pll.insert(("x68000".into(), k60), [800, 9]);
        let dir = std::env::temp_dir().join(format!("rcx-settings-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("viewer.conf");
        s.save_to(&path);
        let r = Settings::parse(&std::fs::read_to_string(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r.input_port, Port::Video);
        assert_eq!(r.source_profile(), "svideo");
        assert_eq!(r.port_profiles.get(&Port::Rgb15).map(|s| s.as_str()), Some("pc98"));
        assert_eq!(r.mon_bands, s.mon_bands);
        assert_eq!(r.band_pll, s.band_pll);
        assert_eq!(r.dots, s.dots);
    }

    /// ボードごとの端子と機種は、書いて読み直しても混ざらない
    #[test]
    fn board_inputs_roundtrip() {
        let mut s = Settings::default();
        let (a, b) = ([0x02, 0, 0, 0, 0, 0x0a], [0x02, 0, 0, 0, 0, 0x0b]);
        s.board_inputs.insert(a, BoardInput {
            port: Port::Video,
            profiles: [(Port::Video, "composite".to_string())].into(),
        });
        s.board_inputs.insert(b, BoardInput {
            port: Port::Rgb15,
            profiles: [(Port::Rgb15, "x68000".to_string()), (Port::Video, "svideo".to_string())]
                .into(),
        });
        let dir = std::env::temp_dir().join(format!("rcx-board-inputs-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("viewer.conf");
        s.save_to(&path);
        let r = Settings::parse(&std::fs::read_to_string(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r.board_inputs, s.board_inputs);
    }

    /// 1つにまとめた機種(入力3 の `msx15`)の設定は、入力3 の MSX へ移る
    #[test]
    fn migrates_msx15_to_msx_on_rgb15() {
        let s = Settings::parse(
            "input_port = rgb15\n\
             port_profile.rgb15 = msx15\n\
             port_profile.rgb21 = msx\n\
             board_profile@0a0b0c0d0e0f.rgb15 = msx15\n\
             mon@msx15.15v60 = 0.8,-0.05,0.9,-0.01\n\
             mon@msx.15v60 = 0.87,-0.06,0.95,-0.02\n\
             bandpll@msx15.15 = 1368,7\n\
             reg@msx15.0x0050 = 9\n",
        );
        assert_eq!(s.source_profile(), "msx");
        assert_eq!(s.port_profiles.get(&Port::Rgb21).map(String::as_str), Some("msx"));
        let bi = s.board_inputs.values().next().unwrap();
        assert_eq!(bi.profiles.get(&Port::Rgb15).map(String::as_str), Some("msx"));
        let v60 = crate::geometry::key_from_str("15v60").unwrap();
        assert_eq!(s.mon_bands.get(&("msx-rgb15".into(), v60)), Some(&[0.8, -0.05, 0.9, -0.01]));
        assert_eq!(s.mon_bands.get(&("msx".into(), v60)), Some(&[0.87, -0.06, 0.95, -0.02]),
                   "入力2 の MSX の値はそのまま");
        assert_eq!(s.band_pll.get(&("msx-rgb15".into(), 15)), Some(&[1368, 7]));
        // 入力3 の MSX は4線(アーケードの入力設定)で受ける
        assert_eq!(s.reg_overrides.get(&("arcade_csync".into(), 0x0050)), Some(&9));
        let all = |k: &str| s.mon_bands.keys().any(|(g, _)| g == k)
            || s.band_pll.keys().any(|(g, _)| g == k)
            || s.reg_overrides.keys().any(|(g, _)| g == k);
        assert!(!all("msx15"), "古いキーが残った");
    }

    #[test]
    fn legacy_arcade_gains_are_copied_once_per_port() {
        let text = "reg@msx.0x005f = 52\nreg@arcade_csync.0x005f = 86\n";
        let s = Settings::parse(text);
        let gain = |port| (profiles::arcade_gain_owner(port, profiles::ARCADE), 0x005f);
        assert_eq!(s.reg_overrides[&gain(Port::Rgb21)], 52);
        assert_eq!(s.reg_overrides[&gain(Port::Rgb15)], 86);
        let reset = Settings::parse(&format!("{text}separate_arcade_gains = true\n"));
        assert!(!reset.reg_overrides.contains_key(&gain(Port::Rgb21)));
    }

    /// 機種ごとの入力設定の変更は、書いて読み直しても残る
    #[test]
    fn reg_overrides_roundtrip() {
        let mut s = Settings::default();
        s.rotations.insert("arcade_truxton2".into(), 0);
        s.rotations.insert("arcade_mahoudai".into(), 1);
        s.reg_overrides.insert(("x68000".into(), 0x0036), 0);
        s.reg_overrides.insert(("msx".into(), 0x0013), 61);
        s.reg_overrides.insert((profiles::arcade_gain_owner(Port::Rgb21, "u:a"), 0x005f), 0x36);
        s.reg_overrides.insert((profiles::arcade_gain_owner(Port::Rgb15, "u:a"), 0x005f), 0x58);
        let dir = std::env::temp_dir().join(format!("rcx-regs-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("viewer.conf");
        s.save_to(&path);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.contains("\nreg@x68000.0x0036 = 0\n"), "{text}");
        assert_eq!(Settings::parse(&text).rotations, s.rotations);
        assert_eq!(Settings::parse(&text).reg_overrides, s.reg_overrides);
    }

    /// 合わせる前の既定(1/0/1/0)と同じ管面は読み込むときに捨てる。合わせた値は残す
    #[test]
    fn drops_untouched_geometry_on_load() {
        let text = "input_port = rgb15\n\
                    mon@x68000.31 = 1,0,1,0\n\
                    mon@x68000.31v55 = 1.0,0.0,1.0,0.0\n\
                    mon@x68000.24v53 = 0.808,-0.068,1.013,-0.027\n\
                    mon@composite.1000 = 1,0,1,0\n";
        let s = Settings::parse(text);
        assert_eq!(s.mon_bands.len(), 1, "{:?}", s.mon_bands);
        assert!(s.mon_bands.contains_key(&("x68000".into(), crate::geometry::band_fv_key(24, 53))));
    }

    /// 古い版へ戻しても管面が残るよう旧形式も書く。読み直しても他機種へ染み出さない
    #[test]
    fn writes_legacy_keys_for_downgrade_without_spilling() {
        let mut s = Settings::default();
        s.input_port = Port::Rgb15;
        s.port_profiles.insert(Port::Rgb15, "x68000".into());
        s.mon_bands.insert(("x68000".into(), 31), [0.697, -0.086, 0.788, -0.022]);
        s.band_pll.insert(("x68000".into(), 31), [1104, 16]);
        let dir = std::env::temp_dir().join(format!("rcx-legacy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("viewer.conf");
        s.save_to(&path);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.contains("\nmon.31 = 0.697,-0.086,0.788,-0.022\n"));
        assert!(text.contains("\nbandpll.31 = 1104,16\n"));
        let r = Settings::parse(&text);
        assert_eq!(r.mon_bands, s.mon_bands);
        assert_eq!(r.band_pll, s.band_pll);
        assert_eq!(r.dots, s.dots);
        // 旧形式(`mon.31` など)には垂直周波数付きを書かない(古い Viewer が読めない)
        let mut t = s.clone();
        t.mon_bands.insert(("x68000".into(), crate::geometry::band_fv_key(31, 55)),
                           [0.8, -0.04, 0.9, 0.0]);
        let dir = std::env::temp_dir().join(format!("rcx-settings-fv-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("viewer.conf");
        t.save_to(&path);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.contains("mon@x68000.31v55 = "), "{text}");
        assert!(!text.lines().any(|l| l.starts_with("mon.31v") || l.starts_with("mon.31055")));
    }

    /// ★**番号0は従来どおり `viewer.conf`。** ボードを1枚しか持っていない人は
    ///   ずっと0番なので、ファイル名が変わって設定が消えたように見えるのを防ぐ。
    /// 小亀のLEDの切断中の動作は leds の行と別のキー。どちらが先に来ても残ること
    #[test]
    fn led_idle_survives_either_order() {
        use crate::leds::Idle;
        let line = "leds = solid,ff0000,4000,50,3,64,32";
        let a = Settings::parse(&format!("led_idle = off\n{line}\n"));
        assert_eq!((a.leds.idle, a.leds.count), (Idle::Off, 3));
        let b = Settings::parse(&format!("{line}\nled_idle = breathe\n"));
        assert_eq!((b.leds.idle, b.leds.count), (Idle::Breathe, 3));
        // 無ければ「そのまま」
        assert_eq!(Settings::parse(&format!("{line}\n")).leds.idle, Idle::Keep);
    }

    #[test]
    fn slot_zero_keeps_the_original_filename() {
        assert_eq!(Settings::path_for_slot(0), Settings::path());
        assert_eq!(
            Settings::path_for_slot(2).file_name().unwrap(),
            "viewer-2.conf"
        );
    }

    /// 録画の大きさと保存先が残る。一覧に無い大きさは既定のまま
    #[test]
    fn record_settings_round_trip() {
        let mut a = Settings::default();
        a.record_size = [810.0, 1080.0];
        a.record_dir = "/Volumes/録画 用/a=b".into();
        let dir = std::env::temp_dir().join(format!("rcx-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("viewer.conf");
        a.save_to(&path);
        let b = Settings::parse(&std::fs::read_to_string(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(b.record_size, a.record_size);
        assert_eq!(b.record_dir, a.record_dir);
        assert_eq!(Settings::parse("record_size = 1441,1080\n").record_size, [1440.0, 1080.0]);
    }
}

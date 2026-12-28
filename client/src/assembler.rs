//! Frame reassembly (mirror of `host/python/retrocastx/receiver.py` FrameAssembler).
//! Output is RGBA8 so the frame can go straight to a GPU texture.

use crate::decode_worker::DecodeWorker;
use crate::ntsc;
use crate::protocol::{self as proto, Packet};

#[derive(Clone, Default)]
pub struct CompletedFrame {
    pub grid: Option<crate::dots::Grid>,
    pub dot_scores: Option<crate::dots::Scores>,
    /// 512 ドットとして復元したときの格子(dots512.rs)
    pub dots512: Option<crate::dots512::Grid>,
    /// その判定値。見ていなければ None
    pub dots512_verdict: Option<crate::dots512::Verdict>,
    pub raw_rgb: Option<crate::loupe::RawFrame>,
    pub frame_idx: u16,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub fill_ratio: f32,
    /// 遅延計測用の時刻。受信側が Shared へ渡す直前に埋める
    pub stamps: Option<crate::latency::FrameStamps>,
    /// このフレームで届いた最大のライン番号 + 1。
    /// モードの切り替わりを MODE より早く知るのに使う(modeswitch.rs)
    pub lines: u32,
    /// デインターレースの行ごとの内訳(`DeintRows`)。調査表示を出しているときだけ
    pub deint_rows: Option<Vec<u8>>,
}

/// フレームの途中で切り出した行の帯(届いたラインから順に描く用)。
///
/// `rgba` は `y0` 行目から `rgba.len() / (width * 4)` 行ぶん。fb の写しなので、
/// まだ届いていない行は含まない(描画側は前のフレームの行をそのまま残す)。
pub struct Slice {
    pub frame_idx: u16,
    pub width: usize,
    pub height: usize,
    pub y0: usize,
    pub rgba: Vec<u8>,
    /// 切り出した時刻(=帯の最後の行が届いた時刻)。調査用
    pub t: std::time::Instant,
}

#[derive(Default)]
pub struct Stats {
    pub lost_packets: u64,
    pub orphan_lines: u64,
    pub packets: u64,
    pub bytes: u64,
    pub frames: u64,
    /// 復調が追いつかず、復調せずに飛ばしたフィールドの数
    pub decode_skipped: u64,
}

pub struct FrameAssembler {
    pub loupe_enabled: bool,
    loupe: Option<crate::loupe::RawFrame>,
    pub loupe_spare: Option<crate::loupe::RawFrame>,
    pub mode: Option<proto::Mode>,
    pub stats: Stats,
    fb: Vec<u8>, // RGBA
    /// YC8のときだけ使う生サンプル(2B/px: 下位=緑ch=CVBS/Y、上位=赤ch=C)。
    ///
    /// **1本ずつ復調できないので溜める。** Y/C分離のコムは上下のラインを
    /// 使うので、フィールドが揃うまで待つ必要がある。フレーム完成時に
    /// まとめて復調して fb へ書く。
    raw: Vec<u8>,
    /// 3次元(フレームコム)用の履歴。**同じライン番号は2ボードフレームおきに
    /// しか来ない**(フィールドごとにパリティが反転する)ので、
    ///   `raw_p2` = 2ボードフレーム前 = 1 NTSCフレーム前 → 副搬送波の位相が180°
    ///   `raw_p4` = 4ボードフレーム前 = 2 NTSCフレーム前 → 位相が0°
    /// になる(実測 175.8° / 4.2°)。前者でフレームコム、後者で動き検出。
    raw_p2: Vec<u8>,
    raw_p4: Vec<u8>,
    /// 行ごとに「何回書かれたか」。3(=p2とp4の両方が実データ)で3次元が使える
    hist_n: Vec<u8>,
    /// 復調の結果(パネル表示と診断用)
    pub ntsc_info: Option<ntsc::Info>,
    width: usize,
    height: usize,
    cur_frame: Option<u16>,
    px_filled: usize,
    last_seq: Option<u16>,
    last_seq_rx: Option<std::time::Instant>,
    // bit 0 は最新の seq。窓から出た欠番だけを lost に確定する。
    seen_seq: u64,
    line_clock: crate::latency::LineClock,
    line_seen: Vec<bool>, // このフレームで各lineを受信したか
    /// 太らせても埋まらなかった行数(診断用)
    pub unfilled_rows: u32,
    /// 直前に閉じたフレームで届いた最大のライン番号 + 1。
    ///
    /// ★**バッファの範囲外の行も数える。** MODE は1秒おきなので、モードが
    ///   変わった直後はバッファが前のモードの大きさのまま。範囲外の行は捨てるが、
    ///   届いたこと自体が「ライン数が変わった」印になる
    pub last_frame_lines: u32,
    frame_max_line: u32,
    /// 直前のフレームで埋まっていた行のパリティ(None=偏りが無く判定不能)
    last_parity: Option<usize>,
    /// パリティが交互になった確度。閾値を超えたらインタレースとみなす
    parity_alt: i32,
    /// 測定で「インタレースの1フィールド」と判定しているか(診断用)
    pub interlace_measured: bool,
    /// **ドット復元(1タップ逆フィルタ)の係数 a を ×1000 した値。0 = 無効。**
    ///
    /// X68000 の 768x512(ドットクロック 34.776MHz)では、**本体の出力段で
    /// 既に1ドットのパルスが立ち切っていない**。2026-09-02 に v0.9.0 実機で実測:
    ///
    ///   1ドット幅 → 白の 64% / 2ドット幅 → 82% / 4ドット以上 → 100%
    ///
    /// オシロでコネクタ直後と基板フィルタ通過後を比べて差が無かったので、
    /// **基板の RC(220Ω×33pF, τ=7.26ns)ではなく信号源側**が原因と確定した。
    ///
    /// 一次ローパスを通った信号をサンプルすると、理想のドット値 d[n] とは
    ///   v[n] = a·v[n-1] + (1-a)·d[n]
    /// の関係になる。孤立1ドットパルスの到達率がそのまま (1-a) なので、
    /// 実測 64% から **a = 0.36** が直接決まる(τ を推定する必要が無い)。
    /// 逆算は1タップで済む:
    ///   d[n] = (v[n] - a·v[n-1]) / (1-a)
    ///
    /// 汎用のピーキングと違い**劣化モデルの厳密な逆演算**なので、a が実測と
    /// 合っていればオーバーシュート(輪郭のリンギング)は出ない。
    /// 高域が 1/(1-a) 倍に持ち上がるぶん雑音も増えるが、実測 noise 0.4% なら問題ない。
    pub dot_a_milli: u32,
    pub dot_right_milli: u32,
    pub dot_code: u32,
    pub tail: Option<crate::tail::Controls>,
    tracker: crate::dots::Tracker,
    /// 分周 1104 のまま 512 ドットのモードを見分けて復元するか(dots512.rs)
    pub dots512: bool,
    tracker512: crate::dots512::Tracker,
    /// このフレームのにじみ軽減を、組み立ての後まで遅らせているか。
    /// ★512 の判定と復元には補正前の値が要る。補正は 0..=255 で切るので、後からは戻せない
    defer_native: bool,
    /// RGB888 の3チャンネルが **Pr/Y/Pb**(コンポーネント)か。
    ///
    /// TVP7002 は YPbPr→RGB の色空間変換を持たない(RGB→YCbCr の向きだけ)ので、
    /// ボードは赤ch=Pr / 緑ch=Y / 青ch=Pb をそのまま RGB888 の枠で送ってくる。
    /// ここで BT.601 のスタジオレンジ(Y 16〜235 / 色差 128±112)として RGB に直す。
    /// レベルの根拠は profiles.rs の REGS_COMPONENT(粗ゲイン1.2倍・粗オフセット+16)。
    pub ycbcr: bool,
    /// デジタルRGB(RGBI4)の色の方式(8色 / RGBI / PC-6001 系)。
    /// UI が選んでいる機種から毎フレーム書く
    pub palette: crate::palette::Palette,
    /// コンポーネントの黒の基準(行ごと)。[Y, Cb, Cr] の生コード。
    ///
    /// ★**ライン先頭のバックポーチを毎ライン測って、そこを Y=16 / 色差=128 とみなす**
    ///   (デジタルのクランプ)。TVP の粗オフセットで黒は 16 付近に来る設計だが、
    ///   実機では 17〜20、ラインごとにも 19〜23 と揺れ、色差の中心も 126〜127 だった
    ///   (2026-11-08)。黒が (2,7,2) の緑がかった灰色になるのを、固定値ではなく
    ///   実測で消す。ラインごとに測るので、ライン間の揺れも一緒に取れる。
    ///   (行が始まる断片(offset 0)が来たときに更新し、来なければ前回の値を使う)
    ycc_ref: Vec<[i32; 3]>,
    /// ycc_ref の全体の目安(×16 の固定小数)。行の値が信用できないときに使う
    ycc_ref_avg: [i32; 3],
    /// 行ごとの「直前に書いた生の値」と「その次のx」。断片化したラインで
    /// v[n-1] を跨いで繋ぐために持つ。**復元後ではなく生の値**を保つこと。
    last_raw: Vec<[u8; 3]>,
    penultimate: Vec<[u8; 3]>,
    last_x: Vec<usize>,
    decay: f32,           // 欠損ラインの減衰率(1.0=前フレーム保持のまま, 0.8=毎フレーム80%へ暗転)
    /// インターレース時の減衰率。既定 1.0(=減衰しない)。
    ///
    /// インターレースでは「毎フレーム半分の行が来ない」のが正常状態なので、
    /// パケットロス用の減衰(decay)をそのまま適用すると全行が 100%⇄80% を
    /// フィールドレートで往復し、面全体がちらつく(実機で確認)。プロトコルの
    /// 想定も「前フィールドの行が残るため自然に weave 合成になる」なので、
    /// 既定は減衰なしにする。
    /// 一方、CRTの残光を模すなら少し減衰させるのが実物に近いという見方もあり、
    /// プログレッシブ変換的にチラつき無しで見たい人もいる。好みの幅があるので
    /// 設定で変えられるようにしてある。
    interlace_decay: f32,
    /// 復調を止めて生のYをそのまま見る(切り分け用)
    raw_view: bool,
    /// 3次元コム(前後のフレームを使う Y/C 分離)を使うか。切ると2次元だけになる。
    ///
    /// ★**モバイルの CPU では追いつかない。** Pixel 10 で 8fsc のコンポジットを
    ///   復調すると組立が 720ms まで遅れ、受信キューから溢れた。静止部分の色の
    ///   にじみが少し増える代わりに負担が減る
    pub comb3d: bool,
    /// 見た目の調整(彩度・明るさ・コントラスト・色相)
    adjust: ntsc::Adjust,
    /// 表示するフィールド。0=織り込み(通常) / 1=偶数スロットのみ / 2=奇数スロットのみ。
    /// 選んだ側の行を隣のスロットへ複製して全高で出す(=ラインダブラ)。
    field_view: u8,
    /// インターレースの出し方(deinterlace の注記)
    pub deint: Deint,
    /// deinterlace が比べる過去の fb
    deint_hist: DeintHist,
    /// 行ごとの内訳を出すか(調査表示。計測帯の色分けに使う)
    pub deint_debug: bool,
    /// 補間で目に見えて変わった画素に色を重ねるか(調査表示)
    pub deint_tint: bool,
    /// 公開用バッファの使い回し先。UIが使い終わったものを recycle() で戻す。
    /// 毎フレームの確保をなくすためだけのもので、中身に意味は無い。
    spare: Option<Vec<u8>>,
    /// **1フレームを何本の帯に分けて渡すか。0 = 分けない(フレーム全体だけ)。**
    ///
    /// フレーム全体は次のフレームの先頭が届いたときにしか閉じられないので、
    /// 画面の上端でも1フレームぶん(55Hz なら 18ms)待つ。帯で渡せば、
    /// 低遅延全画面はそのたびに画面へ出せる(fullscreen.rs)。帯の高さは
    /// 前のフレームのライン数 / slices。YC8 は復調がフィールド単位なので分けない
    pub slices: u32,
    /// このフレームで、まだ帯として渡していない最初の行
    slice_next: usize,
    /// 切り出した帯。受信側が take_slice() で持っていく
    slice_out: Option<Slice>,
    /// 復調を任せる常駐スレッド。None なら emit() の中で復調する
    worker: Option<DecodeWorker>,
    /// まだ復調へ渡せていないフィールドの届いた行
    pending_seen: Vec<bool>,
    /// まだ復調へ渡せていないフィールドの仕上げの条件
    pending: Option<Pending>,
}

struct Pending {
    stamps: Option<crate::latency::FrameStamps>,
    lines: u32,
    interlaced: bool,
    decay: f32,
    frame_idx: u16,
    fill_ratio: f32,
}

impl FrameAssembler {
    pub fn new() -> Self {
        Self {
            loupe_enabled: false,
            loupe: None,
            loupe_spare: None,
            mode: None,
            stats: Stats::default(),
            fb: Vec::new(),
            raw: Vec::new(),
            raw_p2: Vec::new(),
            raw_p4: Vec::new(),
            hist_n: Vec::new(),
            ntsc_info: None,
            spare: None,
            slices: 0,
            slice_next: 0,
            slice_out: None,
            worker: None,
            pending_seen: Vec::new(),
            pending: None,
            width: 0,
            height: 0,
            cur_frame: None,
            px_filled: 0,
            last_seq: None,
            last_seq_rx: None,
            seen_seq: u64::MAX,
            line_clock: Default::default(),
            line_seen: Vec::new(),
            unfilled_rows: 0,
            last_frame_lines: 0,
            frame_max_line: 0,
            last_parity: None,
            parity_alt: 0,
            interlace_measured: false,
            dot_a_milli: 0,
            dot_right_milli: 0,
            dots512: false,
            tracker512: Default::default(),
            defer_native: false,
            dot_code: 0,
            tail: None,
            tracker: Default::default(),
            ycbcr: false,
            palette: Default::default(),
            ycc_ref: Vec::new(),
            ycc_ref_avg: [16 * 16, 128 * 16, 128 * 16],
            last_raw: Vec::new(),
            penultimate: Vec::new(),
            last_x: Vec::new(),
            decay: 0.8,
            interlace_decay: 1.0,
            raw_view: false,
            comb3d: true,
            field_view: 0,
            deint: Deint::default(),
            deint_hist: DeintHist::default(),
            deint_debug: false,
            deint_tint: false,
            adjust: ntsc::Adjust::default(),
        }
    }

    /// このフレームで埋まった行のパリティ。偏りが無ければ None。
    ///
    /// ボードは行位置を「フィールド内の行×2 + 極性」で送るので、
    /// **プログレッシブでもインタレースでも1つ飛びに埋まる**。違うのは:
    ///
    ///     プログレッシブ  極性が固定 → パリティが**常に同じ**
    ///     インタレース    フィールドごとに極性が反転 → パリティが**交互**
    ///
    /// なのでパリティ単体では判定できず、フレーム間の変化を見る必要がある。
    fn filled_parity(&self) -> Option<usize> {
        let (mut odd, mut even) = (0usize, 0usize);
        for (i, s) in self.line_seen.iter().enumerate() {
            if *s {
                if i & 1 == 1 { odd += 1 } else { even += 1 }
            }
        }
        let total = odd + even;
        // 片方が全体の1割未満なら「そのパリティに偏っている」とみなす。
        // 完全一致にすると、1本ドロップや迷子ラインで判定が飛ぶ
        if total < 16 || odd.min(even) * 10 >= total {
            return None;
        }
        Some(if odd > even { 1 } else { 0 })
    }

    /// **インタレースかどうかを測定で決める。** mflags では決まらない。
    ///
    /// `mflags bit0` は「スロットが vtotal 個(フレーム単位の織り込み)」の意味で、
    /// **VSYNCがフィールドごとに来る本物のインタレースでは 0** になる。それを
    /// 「インタレースではない」と読むと2つ壊れる(どちらも実機で出た):
    ///
    ///   1. 太らせが動いて、空いているスロット(=別フィールドの行)に**隣の行を
    ///      複製する**。次のフィールドでは逆向きに上書きされるので、各行が
    ///      「本物の内容」と「隣の行のコピー」をフィールドレートで往復する。
    ///      拡大すると同じラインに縞が交互に出てチラチラ見える
    ///   2. 欠損減衰(0.8)が半分の行に毎フィールド掛かる(1で全行が埋まって
    ///      しまうので実際には出番が無かったが、太らせを止めると効いてくる)
    ///
    /// 判定はパリティの交互性。非対称に増減させて、途切れたら早く抜ける。
    fn update_interlace_measure(&mut self) {
        let p = self.filled_parity();
        if let (Some(cur), Some(last)) = (p, self.last_parity) {
            self.parity_alt += if cur != last { 1 } else { -2 };
            self.parity_alt = self.parity_alt.clamp(0, 8);
        }
        if p.is_some() {
            self.last_parity = p;
        }
        self.interlace_measured = self.parity_alt >= 3;
    }

    /// 欠損ライン減衰率を設定(1.0で従来の前フレーム保持)。
    pub fn set_decay(&mut self, d: f32) {
        self.decay = d;
    }

    /// インターレース時の減衰率を設定(1.0=減衰しない)。
    /// 復調を止めて生のYを見るか。**artefactの出所を分けるための道具。**
    /// ライン受信時に fb へ書いているグレースケールがそのまま残る。
    pub fn set_raw_view(&mut self, v: bool) {
        self.raw_view = v;
    }

    /// 片方のフィールドだけを見る。0=織り込み / 1=偶数スロット / 2=奇数スロット。
    ///
    /// **織り込みの影響を外して見るための道具。** 縦線が二重に見えるとき、
    /// 2枚のフィールドがずれているのか、1枚の中で既に二重なのかを分けられる。
    /// 選んだ側を隣のスロットへ複製するので、縦解像度は半分だが全高で出る
    /// (黒で間引くとスキャンラインが乗って、かえって見分けにくい)。
    /// 見た目の調整を差し替える。**復調の校正は触らない**(数値で追えなくなるため)
    pub fn set_adjust(&mut self, a: ntsc::Adjust) {
        self.adjust = a;
    }

    pub fn set_field_view(&mut self, v: u8) {
        self.field_view = v;
    }

    pub fn set_interlace_decay(&mut self, d: f32) {
        self.interlace_decay = d;
    }

    /// seq の追跡をやり直す。受けるのを止めていた間に進んだ seq を lost に数えない
    pub fn resync_seq(&mut self) {
        self.stats.lost_packets += u64::from(self.seen_seq.count_zeros());
        self.last_seq_rx = None;
        self.last_seq = None;
        self.seen_seq = u64::MAX;
    }

    /// 最後のパケットまでに見つけた穴を確定する。休止中に進んだ番号は数えない。
    pub fn finish_seq_if_idle(&mut self, rx: std::time::Instant) {
        if self.last_seq_rx.is_some_and(|last| rx.saturating_duration_since(last) >= std::time::Duration::from_secs(1)) {
            self.resync_seq();
        }
    }

    /// 映像の流れではないパケット(ANNOUNCE・CONFIG 応答)の seq を追う。
    ///
    /// ★**大きな飛びは数えない。** ボードは送り先でない相手への応答にも「いまの seq」を
    ///   載せる。他の Viewer に奪われた後は映像が止まって応答だけが届き、その seq は
    ///   新しい相手への映像で進んでいるので、毎秒数万個を落としたように見えた。
    ///   こちらが送り先のままで本当に落としたなら、次の映像・音声の seq が同じ飛びを
    ///   示すので、そちらで数えられる
    fn track_reply_seq(&mut self, seq: u16, rx: std::time::Instant) {
        self.finish_seq_if_idle(rx);
        if self.last_seq.is_some_and(|last| {
            (u64::BITS..0x8000).contains(&u32::from(seq.wrapping_sub(last)))
        }) {
            return;
        }
        self.track_seq(seq, rx);
    }

    fn track_seq(&mut self, seq: u16, rx: std::time::Instant) {
        self.finish_seq_if_idle(rx);
        self.last_seq_rx = Some(rx);
        if let Some(last) = self.last_seq {
            let step = u32::from(seq.wrapping_sub(last));
            if step >= 0x8000 || step == 0 {
                let age = u32::from(last.wrapping_sub(seq));
                if age < u64::BITS {
                    self.seen_seq |= 1 << age;
                }
                return;
            }
            if step >= u64::BITS {
                self.stats.lost_packets += u64::from(self.seen_seq.count_zeros() + step - u64::BITS);
                self.seen_seq = 1;
            } else {
                let expired = !self.seen_seq >> (u64::BITS - step);
                self.stats.lost_packets += u64::from(expired.count_ones());
                self.seen_seq = (self.seen_seq << step) | 1;
            }
        }
        self.last_seq = Some(seq);
    }

    /// Feed one datagram; returns a frame completed by this packet, if any.
    /// コンポーネントの行の黒の基準を返す(行の頭の断片ならバックポーチで測り直す)。
    ///
    /// `px` は RGB888 の枠(byte0=Pr / byte1=Y / byte2=Pb)で、ラインの `off` 画素目
    /// から始まる。バックポーチの位置は BT.601 の 858 サンプル/ラインで、ボードが
    /// 同期の立ち下がりからラインを取る(hs_offset=0)前提。480i(13.5MHz)も
    /// 480p(27MHz)も同期 0〜62・バックポーチ 62〜120 で同じ位置に来る(実測:
    /// 同期は 0〜61 がコード0)。
    ///
    /// ★**送出範囲を固定(0x38/0x39)していると、バックポーチは終わりの数サンプル
    ///   しか届かない**(1ラインを1パケットに収めるため 112 から送る)。届いた分と
    ///   測定窓 72..120 の重なりで測り、サンプルが少ないときは行ごとにフレームを
    ///   またいで均して雑音を抑える。
    fn update_ycc_ref(&mut self, row: usize, off: usize, px: &[u8]) -> [i32; 3] {
        const BP_START: usize = 72;
        const BP_END: usize = 120;
        /// これより少ないと測らない(1サンプルの雑音で黒が揺れる)
        const MIN_SAMPLES: usize = 4;
        let avg = self.ycc_ref_avg.map(|v| (v + 8) >> 4);
        let Some(slot) = self.ycc_ref.get_mut(row) else {
            return avg;
        };
        let lo = BP_START.max(off);
        let hi = BP_END.min(off + px.len() / 3);
        if hi >= lo + MIN_SAMPLES {
            let mut sum = [0i32; 3];
            for p in px[(lo - off) * 3..(hi - off) * 3].chunks_exact(3) {
                sum[0] += p[1] as i32;
                sum[1] += p[2] as i32;
                sum[2] += p[0] as i32;
            }
            let n = (hi - lo) as i32;
            let mut m = sum.map(|v| (v + n / 2) / n);
            // 少ないサンプルで測った行は、前フレームの同じ行と均す
            if hi - lo < 16 && *slot != [16, 128, 128] {
                for c in 0..3 {
                    m[c] = (m[c] + slot[c] + 1) / 2;
                }
            }
            // 垂直帰線の行(バックポーチに等化パルスが来る)や絵の頭が入り込んだ行は
            // 外れ値になる。目安から大きく離れたら使わない
            if (m[0] - avg[0]).abs() <= 12
                && (m[1] - avg[1]).abs() <= 12
                && (m[2] - avg[2]).abs() <= 12
            {
                *slot = m;
            } else {
                *slot = avg;
            }
            // 目安は外れ値も含めて少しずつ寄せる(1行で動くのは最大 1/4 コード)。
            // 外れ値で弾くだけにすると、本当の黒が目安から 12 以上離れていたときに
            // 二度と追いつけない
            for c in 0..3 {
                let d = (m[c] * 16 - self.ycc_ref_avg[c]) / 64;
                self.ycc_ref_avg[c] += d.clamp(-4, 4);
            }
        }
        *slot
    }

    #[cfg(test)]
    fn feed(&mut self, datagram: &[u8]) -> Option<CompletedFrame> {
        self.feed_at(datagram, std::time::Instant::now())
    }

    pub fn feed_at(&mut self, datagram: &[u8], rx: std::time::Instant) -> Option<CompletedFrame> {
        let pkt = proto::parse(datagram).ok()?;
        self.stats.packets += 1;
        self.stats.bytes += datagram.len() as u64;
        match pkt {
            // 音声は receiver 側で再生器へ渡す。ここでは共通seq空間の追跡だけ。
            Packet::Audio(a) => {
                self.track_seq(a.seq, rx);
                None
            }
            Packet::Announce(a) => {
                self.track_reply_seq(a.seq, rx); // ANNOUNCEも共通seq空間を消費する
                None
            }
            Packet::Mode(m) => {
                self.track_seq(m.seq, rx);
                // フレームバッファの作り直しは解像度が変わった時だけ(毎秒のMODEで
                // 描画中フレームを捨てないため)。
                // 幅は hactive ではなく htotal に絞る。
                //
                // hactive はボードのキャプチャ幅(2048固定。どのモードの htotal も
                // 入る大きさ)で、実際に画素が書かれるのは 0..htotal だけ。31kHz なら
                // 1104 で、残り944列は常に黒のまま毎フレーム確保・複製・GPU転送されて
                // いた。2048×1136×4 = 9.3MB/フレーム、54fpsで約500MB/秒がフレームの
                // clone とテクスチャ転送の両方にかかり、受信スレッドが詰まって
                // UDPを取りこぼした(Windowsの低スペック機で lost 9.9%)。
                // htotal に絞ると 1104×1136×4 = 5.0MB で46%削減できる。
                //
                // シェーダは絶対サンプル位置をテクスチャ幅で割って参照するので、
                // 幅が変わっても対応は崩れない(位置は 0..htotal に収まる)。
                let want_w = if m.htotal > 0 {
                    (m.htotal as usize).min(m.hactive as usize)
                } else {
                    m.hactive as usize
                };
                let resized = self.width != want_w
                    || self.height != m.vactive as usize;
                if self.mode.as_ref().map(|c| c.mode_id) != Some(m.mode_id) || resized {
                    self.tracker = Default::default();
                    self.width = want_w;
                    self.height = m.vactive as usize;
                    self.fb = vec![0u8; self.width * self.height * 4];
                    // alpha=255 で初期化
                    for px in self.fb.chunks_exact_mut(4) {
                        px[3] = 255;
                    }
                    // YC8のときだけ生サンプルを溜める(2B/px)。他の形式では
                    // 使わないので確保しない(1820×526×2 = 1.9MB)
                    let need = if proto::is_raw8(m.pixfmt) {
                        self.width * self.height * 2
                    } else {
                        0
                    };
                    self.raw = vec![0u8; need];
                    // 3次元コム用の履歴2面。1820×526×2 = 1.9MB ずつ
                    self.raw_p2 = vec![0u8; need];
                    self.raw_p4 = vec![0u8; need];
                    self.hist_n = vec![0u8; if need > 0 { self.height } else { 0 }];
                    self.ntsc_info = None;
                    self.line_seen = vec![false; self.height];
                    self.last_raw = vec![[0u8; 3]; self.height];
                    self.penultimate = vec![[0;3]; self.height];
                    self.ycc_ref = vec![[16, 128, 128]; self.height];
                    self.last_x = vec![usize::MAX; self.height];
                    self.cur_frame = None;
                    self.line_clock = Default::default();
                    self.px_filled = 0;
                    self.slice_next = 0;
                }
                // 諸元(dotclk/hfreq/vfreq/htotal/vtotal)はボードが毎秒実測して送るので
                // mode_idが同じでも必ず取り込む。以前はmode_id変化時のみ更新していたため
                // 起動後に測定値が更新されても表示が古いままだった。
                self.mode = Some(m);
                None
            }
            Packet::Line(mut l) => {
                let native_rgb = matches!(l.pixfmt, proto::PIXFMT_RGB888 | proto::PIXFMT_RGB555) && !self.ycbcr;
                self.track_seq(l.seq, rx);
                // 帯域を減らす形式は、既存の形式に展開してから同じ処理に流す
                // (YCC422 → RGB888 の Pr/Y/Pb、CVBS8 → YC8)。復調・色変換・黒の
                // 基準取りを形式ごとに複製しないため
                let expanded: Vec<u8>;
                match l.pixfmt {
                    proto::PIXFMT_YCC422 => {
                        expanded = expand_ycc422(l.pixels);
                        l.pixfmt = proto::PIXFMT_RGB888;
                        l.pixels = &expanded;
                    }
                    proto::PIXFMT_CVBS8 => {
                        expanded = l.pixels.iter().flat_map(|&v| [v, 0]).collect();
                        l.pixfmt = proto::PIXFMT_YC8;
                        l.pixels = &expanded;
                    }
                    proto::PIXFMT_RGBI4 => {
                        expanded = expand_rgbi4(l.pixels, l.count_px as usize, self.palette);
                        l.pixfmt = proto::PIXFMT_RGB888;
                        l.pixels = &expanded;
                    }
                    _ => {}
                }
                let mode = match &self.mode {
                    Some(m) if m.mode_id == l.mode_id => m,
                    _ => {
                        self.stats.orphan_lines += 1;
                        return None;
                    }
                };
                let vactive = mode.vactive;
                // 休止中に基板が再起動してフレーム番号が戻った場合も受信を再開する。
                if self.line_clock.idle_at(rx) {
                    self.cur_frame = None;
                    self.line_clock = Default::default();
                    self.frame_max_line = 0;
                    self.slice_next = 0;
                    self.px_filled = 0;
                    self.line_seen.fill(false);
                }
                if self.cur_frame.is_some_and(|cur| l.frame.wrapping_sub(cur) >= 0x8000) {
                    return None;
                }
                let boundary = self.cur_frame.is_some_and(|cur| cur != l.frame);
                let stamps = self.line_clock.on_line(rx, boundary).map(|(first, last, trigger)| {
                    crate::latency::FrameStamps { first, last, trigger, published: trigger }
                });
                let completed = if boundary { self.emit(stamps) } else { None };
                if self.cur_frame != Some(l.frame) {
                    self.loupe = if self.loupe_enabled && native_rgb {
                        let mut raw = self.loupe_spare.take().unwrap_or_default();
                        raw.begin(self.width, self.height, l.pixfmt);
                        Some(raw)
                    } else { None };
                    let woven = self.mode.as_ref().is_some_and(|m| m.mflags & 0x0001 != 0);
                    self.defer_native = self.dots512_enabled(woven || self.interlace_measured);
                }
                self.cur_frame = Some(l.frame);
                // 前のフレームを閉じてから、このラインの形式に生サンプルの置き場を合わせる
                // (先に合わせると、閉じるフレームを新しい形式で扱ってしまう)
                self.match_raw_to(l.pixfmt == proto::PIXFMT_YC8);
                self.frame_max_line = self.frame_max_line.max(l.line as u32 + 1);
                if l.line >= vactive {
                    return completed; // 行がモードの範囲外
                }
                // 範囲がバッファ幅を超えていても、ラインごと捨てずに入る分だけ書く。
                //
                // 捨てると line_seen が立たず、太らせの対象からも外れるので、その行は
                // 前フレームの残りを保持し続けて薄い影として見える。しかもボード側で
                // HSYNCを取り逃がした行は範囲が右へ伸びるため、絵の内容が増えるほど
                // 該当行が増える(実機で「U>を増やすほど未充填の行が増える」形で出た)。
                // 幅は htotal に絞ってあるので、範囲がそれを超える行は入る分だけ書く
                let off = (l.offset_px as usize).min(self.width);
                let fit = (self.width - off).min(l.count_px as usize);
                // このフレームでその行を初めて受けたら、行全体を黒で消してから書く。
                //
                // ボードはライン毎に「黒でない範囲」だけを送る(offset_px/count_px が
                // 内容に応じて変わる)。範囲の外側を消さないと前フレームの内容が
                // 残る。黒判定のしきい値付近の画素はノイズで揺れるので範囲の端も
                // ラインごと・フレームごとに2画素単位で動き、結果として絵の端が
                // ラインごとにギザギザに見えた(実機で発生)。
                // 固定幅を送っていた頃には無かった副作用。
                if !self.line_seen.get(l.line as usize).copied().unwrap_or(true) {
                    let row = &mut self.fb[l.line as usize * self.width * 4
                        ..(l.line as usize + 1) * self.width * 4];
                    for px in row.chunks_exact_mut(4) {
                        px[0] = 0;
                        px[1] = 0;
                        px[2] = 0;
                        // alpha(px[3])は不変
                    }
                    // 行を消したので、ドット復元の「左隣」の連結も切る。
                    // 残すと前フレームの右端が今フレームの左端の v[n-1] になる。
                    if let Some(x) = self.last_x.get_mut(l.line as usize) {
                        *x = usize::MAX;
                    }
                }
                if let Some(raw) = &mut self.loupe {
                    if native_rgb && raw.format == l.pixfmt {
                        raw.line(off, l.line as usize, fit, l.pixels);
                    } else {
                        self.loupe = None;
                    }
                }
                let base = (l.line as usize * self.width + off) * 4;
                match l.pixfmt {
                    proto::PIXFMT_RGB888 => {
                        // Native RGB is corrected after expansion, with right-hand lookahead.
                        // Component input keeps its original causal filter.
                        let row = l.line as usize;
                        let a = if native_rgb { 0 } else { self.dot_a_milli.min(900) as i32 };
                        let mut prev: [i32; 3] =
                            if a > 0 && self.last_x.get(row) == Some(&off) {
                                let p = self.last_raw[row];
                                [p[0] as i32, p[1] as i32, p[2] as i32]
                            } else {
                                [0, 0, 0]
                            };
                        let yref = if self.ycbcr {
                            self.update_ycc_ref(row, off, &l.pixels[..fit * 3])
                        } else {
                            [16, 128, 128]
                        };
                        for (i, px) in l.pixels.chunks_exact(3).enumerate().take(fit) {
                            let o = base + i * 4;
                            let px = if self.ycbcr {
                                ypbpr_to_rgb(
                                    px[1] as i32 - yref[0] + 16,
                                    px[2] as i32 - yref[1] + 128,
                                    px[0] as i32 - yref[2] + 128,
                                )
                            } else {
                                [px[0], px[1], px[2]]
                            };
                            if a == 0 {
                                self.fb[o..o + 3].copy_from_slice(&px);
                            } else {
                                let raw = [px[0] as i32, px[1] as i32, px[2] as i32];
                                // d[n] = (v[n] - a·v[n-1]) / (1-a)
                                for c in 0..3 {
                                    let d = crate::tail::inverse(prev[c], raw[c], a);
                                    self.fb[o + c] = d.clamp(0, 255) as u8;
                                }
                                prev = raw;
                            }
                        }
                        if a > 0 && fit > 0 && row < self.last_x.len() {
                            self.last_raw[row] =
                                [prev[0] as u8, prev[1] as u8, prev[2] as u8];
                            self.last_x[row] = off + fit;
                        }
                    }
                    proto::PIXFMT_RGB555 => {
                        let row = l.line as usize;
                        // a は 0.9 で頭打ち。1 に近づけると 1/(1-a) が発散する
                        let a = if native_rgb { 0 } else { self.dot_a_milli.min(900) as i32 };
                        // 断片の左隣の**生の**値。前の断片が直前まで書いていれば
                        // それを継ぐ。そうでなければ 0(ボードは非黒範囲だけを
                        // 送るので、範囲の外は黒とみなして良い)。
                        let mut prev: [i32; 3] =
                            if a > 0 && self.last_x.get(row) == Some(&off) {
                                let p = self.last_raw[row];
                                [p[0] as i32, p[1] as i32, p[2] as i32]
                            } else {
                                [0, 0, 0]
                            };
                        for (i, px) in l.pixels.chunks_exact(2).enumerate().take(fit) {
                            let v = u16::from_le_bytes([px[0], px[1]]);
                            let (r5, g5, b5) = ((v >> 10) & 0x1F, (v >> 5) & 0x1F, v & 0x1F);
                            // 5bit→8bit はビット複製(受信リファレンスと同一)
                            let raw = [
                                ((r5 << 3) | (r5 >> 2)) as i32,
                                ((g5 << 3) | (g5 >> 2)) as i32,
                                ((b5 << 3) | (b5 >> 2)) as i32,
                            ];
                            let o = base + i * 4;
                            if a == 0 {
                                self.fb[o] = raw[0] as u8;
                                self.fb[o + 1] = raw[1] as u8;
                                self.fb[o + 2] = raw[2] as u8;
                            } else {
                                // d[n] = (v[n] - a·v[n-1]) / (1-a)
                                for c in 0..3 {
                                    let d = crate::tail::inverse(prev[c], raw[c], a);
                                    self.fb[o + c] = d.clamp(0, 255) as u8;
                                }
                                prev = raw;
                            }
                        }
                        if a > 0 && fit > 0 && row < self.last_x.len() {
                            self.last_raw[row] =
                                [prev[0] as u8, prev[1] as u8, prev[2] as u8];
                            self.last_x[row] = off + fit;
                        }
                    }
                    proto::PIXFMT_YC8 => {
                        // 生ADC値。byte0 = 緑ch(コンポジットならCVBSそのもの、
                        // S-VideoならY)、byte1 = 赤ch(S-VideoならC)。
                        //
                        // **ここでは復調しない。** Y/C分離のコムが上下のラインを
                        // 使うので、フィールドが揃うまで待つ必要がある。生のまま
                        // 溜めて、フレーム完成時(emit)にまとめて復調する。
                        //
                        // 同時にYをグレースケールで fb にも置く。復調がロックする
                        // 前や、バーストが無い信号(モノクロ/同期だけ)でも波形が
                        // そのまま絵になり、クランプとゲインを目で確認できる。
                        // この行のこのフレームでの**最初の断片**なら、履歴を1段ずらす。
                        // いま raw[row] に入っているのは2ボードフレーム前の内容
                        // (同じ行は2フレームおきにしか書かれない)。
                        // line_seen はフレーム頭で false に戻るので、これで
                        // 「フレーム内の初回」を判定できる。
                        let row = l.line as usize;
                        if !self.raw.is_empty() && row < self.height
                            && !self.line_seen.get(row).copied().unwrap_or(true)
                        {
                            let (a, b) = (row * self.width * 2, (row + 1) * self.width * 2);
                            self.raw_p4[a..b].copy_from_slice(&self.raw_p2[a..b]);
                            self.raw_p2[a..b].copy_from_slice(&self.raw[a..b]);
                            if let Some(n) = self.hist_n.get_mut(row) {
                                *n = (*n + 1).min(3);
                            }
                        }
                        let rowbase = (l.line as usize * self.width + off) * 2;
                        for (i, px) in l.pixels.chunks_exact(2).enumerate().take(fit) {
                            if rowbase + i * 2 + 1 < self.raw.len() {
                                self.raw[rowbase + i * 2] = px[0];
                                self.raw[rowbase + i * 2 + 1] = px[1];
                            }
                            let o = base + i * 4;
                            self.fb[o] = px[0];
                            self.fb[o + 1] = px[0];
                            self.fb[o + 2] = px[0];
                        }
                    }
                    _ => return completed,
                }
                if native_rgb && self.dot_code==0 && !self.defer_native && fit>0 && (self.dot_a_milli!=0 || self.dot_right_milli!=0) {
                    let row=l.line as usize;
                    let contiguous=off>0 && self.last_x[row]==off;
                    let start=if contiguous {base-4} else {base};
                    let left=if contiguous {
                        // Revisit the last sample now that its right neighbor has arrived.
                        self.fb[start..start+3].copy_from_slice(&self.last_raw[row]);
                        self.penultimate[row]
                    } else { [0;3] };
                    let pixels=&mut self.fb[start..base+fit*4];
                    (self.penultimate[row],self.last_raw[row]) =
                        crate::tail::Native(self.dot_a_milli,self.dot_right_milli).restore_fragment(pixels,left);
                    self.last_x[row]=off+fit;
                }
                self.px_filled += fit;
                if (l.line as usize) < self.line_seen.len() {
                    self.line_seen[l.line as usize] = true;
                }
                // ★**帯に入れるのは書き終わった行まで。** 1行は複数の断片で届く
                //   (720画素の RGB555 なら2つ)。最初の断片で帯を切るとその行は
                //   右側が消したての黒のまま帯に入り、しかも帯に出した行はフレーム
                //   全体でも描き直さないので、低遅延全画面にだけ帯の境目ごとに
                //   右半分の黒い横線が出た(2026-12-06)。最後の断片(flags bit0)が
                //   落ちても、次の行が届いた時点でその行までは切れる
                let done = if l.flags & proto::LINE_FLAG_LAST_FRAGMENT != 0 {
                    l.line as usize + 1
                } else {
                    l.line as usize
                };
                self.cut_slice(l.frame, done);
                completed
            }
            Packet::Other { ptype, flags, seq } => {
                // AUDIO/CONFIG応答もボードの共通seq空間を消費する。
                // SUBSCRIBE(アプリ発、自分のブロードキャストが返ってくることがある)
                // と非応答CONFIGは追跡しない
                if ptype == proto::TYPE_AUDIO
                    || (ptype == proto::TYPE_CONFIG
                        && flags & proto::CFG_FLAG_REPLY != 0)
                {
                    self.track_reply_seq(seq, rx);
                }
                None
            }
        }
    }

    /// 公開し終わったバッファを返してもらう。次の emit() で使い回す。
    ///
    /// 大きさが変わっている(モード切替)ときは捨てる。捨てても次で確保し直す
    /// だけなので害はない。
    pub fn recycle(&mut self, buf: Vec<u8>) {
        if buf.len() == self.fb.len() {
            self.spare = Some(buf);
        }
    }

    /// 直前の feed() で切り出した帯があれば返す
    pub fn take_slice(&mut self) -> Option<Slice> {
        self.slice_out.take()
    }

    /// `y1` 行目の手前まで届いた。帯1本ぶん溜まったか、前のフレームの最後の行に
    /// 達したら切り出す
    fn cut_slice(&mut self, frame_idx: u16, y1: usize) {
        if self.slices == 0 || !self.raw.is_empty() || crate::lifecycle::paused() {
            return;
        }
        let y1 = y1.min(self.height);
        if y1 <= self.slice_next {
            return;
        }
        // 前のフレームのライン数で割る。バッファの高さ(キャプチャ窓の最大)で割ると、
        // 実際の絵の行数よりずっと大きく、最後の帯がフレームの終わりまで出ない
        let lines = (self.last_frame_lines as usize).clamp(1, self.height.max(1));
        let rows = lines.div_ceil(self.slices as usize).max(1);
        if y1 < self.slice_next + rows && y1 < lines {
            return;
        }
        let w4 = self.width * 4;
        let mut rgba = self.fb[self.slice_next * w4..y1 * w4].to_vec();
        // フレーム全体と同じくデインターレースする。帯の写しはそのまま描かれ、
        // 後から届くフレーム全体はまだ帯で出していない行しか描かないため
        // (fullscreen.rs)。インタレースかどうかは前のフィールドまでの判定で見る
        let woven = self.mode.as_ref().map_or(false, |m| m.mflags & 0x0001 != 0);
        if (woven || self.interlace_measured) && self.field_view == 0 {
            deinterlace_rows(&mut rgba, self.slice_next..y1, &self.fb, &self.deint_hist,
                             &self.line_seen, self.width, self.height, self.deint, None,
                             false);
        }
        // Slices precede frame completion, so use the last confirmed grid.
        if self.rgb_dots_enabled() {
            let grid = if self.dot_code == crate::dots::AUTO_CODE {
                self.tracker.current()
            } else {
                crate::dots::Grid::manual(self.dot_code)
            };
            if let Some(g) = grid { g.restore(&mut rgba, self.width, self.tail); }
        }
        if self.defer_native {
            let g = self.tracker512.current()
                .filter(|_| self.dots512_enabled(woven || self.interlace_measured));
            self.finish_native(&mut rgba, g);
        }
        self.slice_out = Some(Slice {
            frame_idx,
            width: self.width,
            height: self.height,
            y0: self.slice_next,
            rgba,
            t: std::time::Instant::now(),
        });
        self.slice_next = y1;
    }

    fn rgb_dots_enabled(&self) -> bool {
        self.dot_code != 0 && !self.ycbcr && self.mode.as_ref().is_some_and(|m|
            matches!(m.pixfmt, proto::PIXFMT_RGB888 | proto::PIXFMT_RGB555))
    }

    /// ドット復元(2倍・4倍)と同時には使わない
    fn dots512_enabled(&self, interlaced: bool) -> bool {
        self.dots512 && self.dot_code == 0 && !self.ycbcr && !interlaced
            && self.width == crate::dots512::PLL as usize
            && self.mode.as_ref().is_some_and(|m|
                matches!(m.pixfmt, proto::PIXFMT_RGB888 | proto::PIXFMT_RGB555))
    }

    /// 遅らせていた補正を掛ける。512 ドットなら復元(専用の係数で補正も兼ねる)、
    /// そうでなければ設定どおりのにじみ軽減
    fn finish_native(&self, img: &mut [u8], grid: Option<crate::dots512::Grid>) {
        if let Some(g) = grid {
            g.restore(img, self.width);
        } else if self.dot_a_milli != 0 || self.dot_right_milli != 0 {
            crate::tail::Native(self.dot_a_milli, self.dot_right_milli).restore_rows(img, self.width);
        }
    }

    fn emit(&mut self, stamps: Option<crate::latency::FrameStamps>) -> Option<CompletedFrame> {
        self.slice_next = 0;
        // --- YC8 なら、まず復調して fb を RGB に置き換える ---
        //
        // ここでやるのは、Y/C分離のコムが上下のラインを要るのでフィールドが
        // 揃ってからでないと計算できないため。欠損ラインの減衰・太らせは
        // この後に走るので、復調結果に対して掛かる(順序はこれで正しい)。
        //
        // ロックしなかったとき(バーストが無い信号など)は fb を触らないので、
        // ライン受信時に書いてあるYのグレースケールがそのまま残る。
        let (w, h) = (self.width, self.height);
        self.last_frame_lines = std::mem::take(&mut self.frame_max_line);
        // 太らせるかどうかはインタレースの判定で決まる(finish_frame のコメント)
        self.update_interlace_measure();
        let woven = self.mode.as_ref().map_or(false, |m| m.mflags & 0x0001 != 0);
        let interlaced = woven || self.interlace_measured;
        // インターレースでは半分の行が来ないのが正常なので、減衰は別の値を使う
        let d = if interlaced { self.interlace_decay } else { self.decay };
        let decode = !self.raw.is_empty() && !self.raw_view;
        let total = (self.width * self.height).max(1);
        let fill_ratio = self.px_filled as f32 / total as f32;
        let frame_idx = self.cur_frame.unwrap_or(0);
        self.stats.frames += 1;
        self.cur_frame = None;
        self.px_filled = 0;

        // 前面を離れているあいだは復調も受け渡しもしない(lifecycle.rs)。
        // 届いた行の印だけ消し、次のフィールドを最初から溜め直す
        if crate::lifecycle::paused() {
            for s in self.line_seen.iter_mut() {
                *s = false;
            }
            return None;
        }

        // 常駐スレッドで復調するときは、届いた行を溜めて渡すだけ。結果は
        // take_decoded() で受け取る
        if decode && self.worker.is_some() {
            if self.pending.is_some() {
                // 前のフィールドがまだ渡せていない(復調が追いついていない)。
                // **新しい方だけを復調する。** 飛ばしたフィールドの行は前の
                // 復調結果が残る(送られなかった行と同じ扱い)。
                //
                // ★届いた行を足して1回にまとめると、インタレースでは2フィールド
                //   分(Pixel 10 の 480i で 524行)を復調することになり、1回が
                //   倍かかってさらに遅れる。実機で 46ms/回・22fps に落ちた。
                //   スレッドは空いた時点で次を始めるので、飛ばすフィールドの
                //   極性は偏らない
                self.stats.decode_skipped += 1;
            }
            if self.pending_seen.len() != h {
                self.pending_seen = vec![false; h];
            }
            self.pending_seen.copy_from_slice(&self.line_seen);
            for s in self.line_seen.iter_mut() {
                *s = false;
            }
            self.pending = Some(Pending { stamps, lines: self.last_frame_lines, interlaced, decay: d, frame_idx, fill_ratio });
            self.dispatch();
            return None;
        }

        if decode {
            let dotclk = self.mode.as_ref().map(|m| m.dotclk_hz).unwrap_or(0);
            let hist = ntsc::History {
                p2: &self.raw_p2, p4: &self.raw_p4, hist_n: &self.hist_n,
            };
            let info = ntsc::decode_field(
                &self.raw, self.width, self.height, &self.line_seen, dotclk,
                &mut self.fb, self.comb3d.then_some(hist), self.adjust);
            self.ntsc_info = Some(info);
        }
        self.unfilled_rows = finish_frame(&mut self.fb, &mut self.line_seen, w, h,
                                          interlaced, d, self.field_view);
        // 公開用のバッファは使い回す。
        //
        // 以前は self.fb.clone() で毎フレーム新規確保していた。31kHzなら
        // 1104x1136x4 = 4.8MB を 55回/秒、つまり毎秒263MBを確保+コピーする。
        // この大きさだとアロケータがOSから取り直し、初回書き込みでページ
        // フォールトも起きるので、単純なmemcpyよりずっと重い。その間
        // recv_from が呼ばれないので、OSのUDPバッファが溢れて取りこぼす
        // (実測: Windowsの低スペック機で lost 9.9%)。
        //
        // UIが使い終わったバッファを recycle() で戻してもらい、それへ
        // copy_from_slice する。確保もページフォールトも起きず、memcpy 1回で済む。
        // fb 自体は次フレームへ持ち越す必要がある(受信していない行は前の内容を
        // 保つ設計)ので、move ではなくコピーが要る。
        let need = self.fb.len();
        let mut out = match self.spare.take() {
            Some(v) if v.len() == need => v,
            _ => vec![0u8; need],
        };
        out.copy_from_slice(&self.fb);
        // 届いた行の印は deinterlace が使うので、消すのはその後
        let mut deint_rows = None;
        if interlaced && self.field_view == 0 {
            let mut rows = self.deint_debug.then(|| vec![0u8; h]);
            deinterlace(&mut out, &self.fb, &mut self.deint_hist, &self.line_seen, w, h,
                        self.deint, rows.as_deref_mut(), self.deint_tint);
            deint_rows = rows;
        }
        for s in self.line_seen.iter_mut() {
            *s = false;
        }
        // Absolute line coordinates keep the phase stable across packet boundaries
        // and variable black cropping. Never alter the raw probes or history.
        let mut raw_rgb = self.loupe.take();
        let enabled = self.rgb_dots_enabled();
        let dot_scores = (enabled && self.dot_code == crate::dots::AUTO_CODE).then(|| crate::dots::Scores::measure(&out,w));
        let grid = if let Some(scores) = dot_scores {
            self.tracker.update(scores,w)
        } else {
            self.tracker = Default::default();
            crate::dots::Grid::manual(self.dot_code).filter(|g| enabled && w % g.step == 0)
        };
        if let Some(raw) = &mut raw_rgb {
            raw.grid = grid;
            raw.tail = self.tail;
        }
        if let Some(g) = grid { g.restore(&mut out, w, self.tail); }
        let dots512_verdict = (self.defer_native && self.dots512_enabled(interlaced)).then(|| {
            let v = crate::dots512::measure(&out, w);
            let was = self.tracker512.current();
            let g = self.tracker512.update(&v);
            if was.is_some() != g.is_some() {
                eprintln!("DOTS512 {} (判定値 {:.3} / 輪郭 {} 列)",
                          if g.is_some() { "768 → 512" } else { "512 → 768" }, v.score(), v.cols);
            }
            v
        });
        if dots512_verdict.is_none() { self.tracker512 = Default::default(); }
        if self.defer_native { self.finish_native(&mut out, self.tracker512.current()); }
        if let Some(raw) = &mut raw_rgb { raw.progressive = !interlaced; }
        Some(CompletedFrame {
            grid, dot_scores, dots512_verdict,
            dots512: dots512_verdict.and_then(|_| self.tracker512.current()),
            raw_rgb,
            frame_idx,
            width: self.width,
            height: self.height,
            rgba: out,
            fill_ratio,
            stamps,
            lines: self.last_frame_lines,
            deint_rows,
        })
    }

    /// 復調を常駐スレッドへ移す。受信ループから使う(テストは同期のまま)。
    pub fn enable_decode_worker(&mut self) {
        if self.worker.is_none() {
            self.worker = Some(DecodeWorker::spawn());
        }
    }

    /// 常駐スレッドの復調が終わっていれば、そのフレームを返す。
    pub fn take_decoded(&mut self) -> Option<CompletedFrame> {
        let done = self.worker.as_mut()?.try_take()?;
        if let Some(wk) = self.worker.as_mut() {
            wk.free = done.job;
        }
        // 復調している間に入力を切り替えた(もうコンポジットではない、解像度が
        // 変わった)なら、切り替え前の絵なので出さない。出すと RGB の絵の間に
        // 古いコンポジットの絵が1枚挟まる
        if self.raw.is_empty() || done.frame.width != self.width
            || done.frame.height != self.height
        {
            return None;
        }
        self.ntsc_info = Some(done.info);
        self.unfilled_rows = done.unfilled_rows;
        // 待っていた分があればすぐ渡す
        self.dispatch();
        Some(done.frame)
    }

    /// 生サンプルの置き場(復調用)を、届いているラインの形式に合わせる。
    ///
    /// ★**MODE ではなくラインで決める。** ボードの mode_id は固定(1)で、MODE は
    ///   1秒ごと。入力を切り替えると、解像度の変わった MODE が伝送形式の変更より
    ///   先に届くことがあり、そのあと形式が変わっても解像度は同じなので MODE を
    ///   手掛かりに作り直す機会が無い。MODE の形式で決めていたときは:
    ///     X68000 → コンポジット  置き場が無いまま輝度だけを書き、白黒のまま
    ///     コンポジット → RGB     置き場が残り、フレームを閉じるたびに古い生サンプルを
    ///                            復調して RGB の絵を上書きする
    ///   になった。ラインは常にいまの形式で届くので、こちらが正しい
    fn match_raw_to(&mut self, yc8: bool) {
        let need = if yc8 { self.width * self.height * 2 } else { 0 };
        if self.raw.len() == need {
            return;
        }
        self.raw = vec![0u8; need];
        self.raw_p2 = vec![0u8; need];
        self.raw_p4 = vec![0u8; need];
        self.hist_n = vec![0u8; if need > 0 { self.height } else { 0 }];
        self.ntsc_info = None;
        // 前の形式のまま渡せていないフィールドは捨てる
        self.pending = None;
    }

    /// 溜めたフィールドを、スレッドが空いていれば材料を写して渡す。
    fn dispatch(&mut self) {
        let Some(wk) = self.worker.as_mut() else { return };
        if wk.busy {
            return;
        }
        let Some(p) = self.pending.take() else { return };
        if self.raw.is_empty() || self.raw_view {
            // 渡すまでの間に YC8 でなくなった
            return;
        }
        let mut job = std::mem::take(&mut wk.free);
        fn copy<T: Copy>(dst: &mut Vec<T>, src: &[T]) {
            dst.clear();
            dst.extend_from_slice(src);
        }
        job.width = self.width;
        job.height = self.height;
        job.dotclk_hz = self.mode.as_ref().map(|m| m.dotclk_hz).unwrap_or(0);
        copy(&mut job.raw, &self.raw);
        copy(&mut job.gray, &self.fb);
        copy(&mut job.seen, &self.pending_seen);
        job.comb3d = self.comb3d;
        if self.comb3d {
            copy(&mut job.p2, &self.raw_p2);
            copy(&mut job.p4, &self.raw_p4);
            copy(&mut job.hist_n, &self.hist_n);
        }
        job.adjust = self.adjust;
        job.interlaced = p.interlaced;
        job.decay = p.decay;
        job.field_view = self.field_view;
        job.deint = self.deint;
        job.deint_debug = self.deint_debug;
        job.deint_tint = self.deint_tint;
        job.stamps = p.stamps;
        job.lines = p.lines;
        job.frame_idx = p.frame_idx;
        job.fill_ratio = p.fill_ratio;
        job.out = self.spare.take().unwrap_or_default();
        for s in self.pending_seen.iter_mut() {
            *s = false;
        }
        wk.send(job);
    }
}

/// YCC422(2画素で Y0 Cb0 Y1 Cr0)を RGB888 の枠(Pr, Y, Pb)に展開する。
/// 色差は2画素で共有する(ボードは偶数画素の値を送っている)
/// RGBI4(1バイト2画素、下位4bitが先。bit0=R bit1=G bit2=B bit3=I)→ RGB888。
///
/// 4本目の線の意味は機種で違う(8色の機種には無い / RGBI の明るさ / PC-6001 系の
/// 色相制御)。どの色にするかは `palette.rs`。
/// ★**8色の機種を16色で見ると、白が 170 の灰色になる。** だから機種で選ぶ
fn expand_rgbi4(px: &[u8], count: usize, palette: crate::palette::Palette) -> Vec<u8> {
    let t = palette.table();
    let mut out = Vec::with_capacity(count * 3);
    for i in 0..count.min(px.len() * 2) {
        let v = (px[i / 2] >> ((i & 1) * 4)) & 0xF;
        out.extend_from_slice(&t[v as usize]);
    }
    out
}

fn expand_ycc422(px: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(px.len() / 2 * 3);
    for q in px.chunks_exact(4) {
        let (y0, cb, y1, cr) = (q[0], q[1], q[2], q[3]);
        out.extend_from_slice(&[cr, y0, cb, cr, y1, cb]);
    }
    out
}

/// BT.601 スタジオレンジの Y/Cb/Cr(8bit)を RGB に直す。
///
/// 係数は ITU-R BT.601 の逆変換を 256 倍した整数(Y 16〜235 → 0〜255、
/// 色差 16〜240 → ±0.5)。SDTV/EDTV(240p/480i/480p)は全部 601 の行列で良い。
fn ypbpr_to_rgb(y: i32, cb: i32, cr: i32) -> [u8; 3] {
    let y = 298 * (y - 16);
    let cb = cb - 128;
    let cr = cr - 128;
    let r = (y + 409 * cr + 128) >> 8;
    let g = (y - 100 * cb - 208 * cr + 128) >> 8;
    let b = (y + 516 * cb + 128) >> 8;
    [r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8]
}

/// フィールドを閉じるときの仕上げ(太らせ・欠損行の減衰・片フィールド表示)。
/// 戻り値は太らせても埋まらなかった行数。`seen` は太らせた行も立つ。
///
/// 組立側で復調するときと常駐スレッドで復調するときの両方で使う。
pub(crate) fn finish_frame(
    fb: &mut [u8],
    seen: &mut [bool],
    w: usize,
    h: usize,
    interlaced: bool,
    d: f32,
    field_view: u8,
) -> u32 {
    // 行位置は半ライン単位のスロットなので、プログレッシブでは1つ飛びに埋まる。
    // 空くスロットは「次のラインまでの間隔」ぶん太らせて埋める(ビームには
    // 太さがあるので物理的にも正しい)。インターレースでは間隔が1スロットに
    // なるので、この処理は何もしない。
    //
    // 埋めるのは「隙間がちょうど1スロットで両隣が埋まっている」場合だけ。
    // 構造的な空きは1つ飛びで規則的に現れるので必ずこの形になる。
    //
    // 織り込み済み(mflags bit0)のときは全スロットが埋まるので、この処理は本来
    // 発動しない。ところが1本だけドロップすると発動し、**別フィールドの行**を
    // 複製してしまう(隣のスロットは別フィールド)。実機で「ところどころ開始位置が
    // 他の行と合わない」形で出た。織り込み時は太らせない。
    //
    // ★判定は mflags ではなく**測定**で行う。mflags bit0 は「フレーム単位の
    //   織り込み」の意味で、VSYNCがフィールドごとに来る本物のインタレースでは
    //   0 になる。詳細は update_interlace_measure のコメント。
    if !interlaced {
        let seen0: Vec<bool> = seen.to_vec();
        for line in 1..h {
            let below = if line + 1 < h { seen0[line + 1] } else { true };
            if !seen0[line] && seen0[line - 1] && below {
                let (a, b) = fb.split_at_mut(line * w * 4);
                let src = &a[(line - 1) * w * 4..];
                b[..w * 4].copy_from_slice(&src[..w * 4]);
                seen[line] = true;
            }
        }
    }
    // このフレームで受信できなかったライン(=送信側でドロップ)を前値×decayで減衰。
    // 継続的に欠損するラインは 0.8^n で徐々に暗転し「しばらくすると消える」。
    // 1回だけの欠損は80%でほぼ気づかず、次に受信すれば満輝度へ復帰。
    if d < 1.0 {
        for line in 0..h {
            if !seen.get(line).copied().unwrap_or(true) {
                let row = &mut fb[line * w * 4..(line + 1) * w * 4];
                for px in row.chunks_exact_mut(4) {
                    px[0] = (px[0] as f32 * d) as u8;
                    px[1] = (px[1] as f32 * d) as u8;
                    px[2] = (px[2] as f32 * d) as u8;
                    // alpha(px[3])は不変
                }
            }
        }
    }
    // 片方のフィールドだけを見る(切り分け用)。選んだパリティの行を
    // 隣のスロットへ複製する = ラインダブラ。
    if field_view != 0 {
        let par = (field_view - 1) as usize;   // 1→0(偶数) / 2→1(奇数)
        let mut line = par;
        while line < h {
            let dst = line ^ 1;                     // 隣のスロット
            if dst < h {
                let s = line * w * 4;
                fb.copy_within(s..s + w * 4, dst * w * 4);
            }
            line += 2;
        }
    }
    // 太らせても埋まらなかった行を数える。0でないと前フレームの残りが減衰して
    // 薄い影として見える。診断用に統計へ出す
    seen.iter().filter(|s| !**s).count() as u32
}

/// インターレースの出し方(settings の deint_mode)。
///
/// ★**ブラウン管に近いのは Bob。** ブラウン管は各フィールドを自分の行にだけ
///   1/60秒光らせ、480i のビームは 240本ぶんの太さがあるので、1フィールドの
///   行が隣の行まで覆う。「今のフィールドだけを全高で出す」のがその近似で、
///   細かい横線のちらつき(ラインツイッタ)も実物どおりに出る。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Deint {
    /// 素の織り込み。動く物は1行おきの縞になる
    Weave,
    /// 上下の今の行が変わった所だけ補間する(最初に入れた方式)
    Simple,
    /// 残っている行自身の動きも見て、縞になっているぶんだけ直す(既定)
    #[default]
    Adaptive,
    /// 残っている行を常に補間する(ブラウン管寄り。縦の解像度は半分)
    Bob,
}

impl Deint {
    pub const ALL: [Deint; 4] = [Deint::Weave, Deint::Simple, Deint::Adaptive, Deint::Bob];

    pub fn key(self) -> &'static str {
        match self {
            Deint::Weave => "weave",
            Deint::Simple => "simple",
            Deint::Adaptive => "adaptive",
            Deint::Bob => "bob",
        }
    }

    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.key() == k)
    }

    pub fn label(self) -> &'static str {
        match self {
            Deint::Weave => "織り込み",
            Deint::Simple => "動き適応(簡易)",
            Deint::Adaptive => "動き適応",
            Deint::Bob => "Bob(CRT寄り)",
        }
    }

    /// Shared の AtomicU8 で受け渡すための番号。**0 は「UI が書いていない」**
    /// (全画面・headless)で、既定として読む
    pub fn to_u8(self) -> u8 {
        Self::ALL.iter().position(|d| *d == self).unwrap_or(0) as u8 + 1
    }

    pub fn from_u8(v: u8) -> Self {
        v.checked_sub(1).and_then(|i| Self::ALL.get(i as usize).copied()).unwrap_or_default()
    }
}

/// デインターレースが比べる過去の fb。フィールドを閉じるたびに1つずつずらす
#[derive(Default)]
pub(crate) struct DeintHist {
    /// 1フィールド前に閉じたときの fb
    p1: Vec<u8>,
    /// 2フィールド前に閉じたときの fb
    p2: Vec<u8>,
}

/// Simple で動きと数え始める差(8bit、3チャンネルの最大)。コンポーネントの行ごとの
/// 黒の揺れ(2〜4コード)やコンポジットの復調の揺れより上に置く
const DEINT_MOTION_LO: i32 = 12;
/// Simple でここから上は完全に補間へ切り替える。間は混ぜる(境目を目立たせない)
const DEINT_MOTION_HI: i32 = 40;
/// Adaptive で動きの量から差し引くノイズのぶん。静止部分を動きと読まないため
const DEINT_CORE: i32 = 6;

/// **デインターレース。** 公開用の `out` だけを書き換え、`fb` は素の
/// 織り込みのまま残す(次のフィールドで残る行の元になるため)。
///
/// ★**weave のままだと、動くものが1行おきに食い違って縞になる。** 残っている
///   行は1/60秒前の絵なので、横に飛ぶ弾は今の行と前の行で位置がずれ、1本ずつが
///   縞に見える(2026-11-17、PS2 の R-TYPE Final をコンポーネントで確認。
///   偶数のみ・奇数のみのどちらにも弾が出たので、点滅ではなく動きと確定)。
///   ブラウン管では各フィールドの行は1/60秒しか光らないので縞に見えない。
///
/// 書き換えるのは残っている行(今のフィールドで来なかった行)だけ。補間値は
/// 上下の**今届いた行**の平均(bob)。方式ごとの違いは「どれだけ bob に寄せるか」:
///
///   Simple    上下の今の行が2フィールド前から変わった量で、閾値の間を混ぜる。
///             残っている行だけに映った動き(1フィールド前にだけ弾が通った所)は
///             上下の今の行が変わらないので拾えない
///   Adaptive  動きの量 m に、**残っている行自身の変化**(1フィールド前と
///             3フィールド前の比較)も加える。そのうえで YADIF と同じく
///             出力を「織り込みの値 ± m」に収める。縞になっていない所は bob と
///             織り込みの値がもともと近いので変わらず、**縞になっているぶん
///             だけ**が動きの量を上限に直る
///   Bob       常に bob
///
/// 過去の値は `hist` から取る。今届いた行は前のフィールドでは残っていた行
/// なので p1 のその行が2フィールド前の値、残っている行は2フィールド前に
/// 閉じたときも残っていた行なので p2 のその行が3フィールド前の値になる。
/// 動きは横に1画素ずつ広げて見る。動く物の輪郭のすぐ外側(差は小さいが
/// 縞は出る)も拾うため。
///
/// `rows_out` を渡すと、行ごとの内訳(`DeintRows`)を書く。`tint` なら、補間で
/// 目に見えて変わった画素(内訳で数えるのと同じ画素)に橙を重ねる(調査表示)。
pub(crate) fn deinterlace(
    out: &mut [u8],
    fb: &[u8],
    hist: &mut DeintHist,
    seen: &[bool],
    w: usize,
    h: usize,
    mode: Deint,
    rows_out: Option<&mut [u8]>,
    tint: bool,
) {
    // ★**行の範囲ごとにスレッドへ分ける。** 残っている行ごとに独立なので分けても
    //   同じ絵になる。TS-P330(i7-8700T)で S 端子の 480i を受けると、1フィールド
    //   25ms のうちここだけで 15ms かかり、復調が間に合わなかった(2026-12-28)
    let n = if rows_out.is_some() { 1 } else { ntsc::decode_threads() };
    if n <= 1 || h < n * 2 {
        deinterlace_rows(out, 0..h, fb, hist, seen, w, h, mode, rows_out, tint);
    } else {
        let per = h.div_ceil(n);
        let hist = &*hist;
        std::thread::scope(|sc| {
            let mut chunks = out[..w * h * 4].chunks_mut(per * w * 4).enumerate();
            let first = chunks.next();
            let work = move |i: usize, out: &mut [u8]| {
                let rows = i * per..((i + 1) * per).min(h);
                deinterlace_rows(out, rows, fb, hist, seen, w, h, mode, None, tint);
            };
            for (i, out) in chunks {
                sc.spawn(move || {
                    crate::receiver::raise_thread_qos();
                    work(i, out)
                });
            }
            // 1つ目は呼んだスレッドが受け持つ
            if let Some((i, out)) = first {
                work(i, out);
            }
        });
    }
    // 織り込みでも履歴は進める(切り替えた直後に古い絵と比べないように)
    hist.advance(fb);
}

/// 行ごとの内訳(`deinterlace` の `rows_out`)。計測帯の色分けに使う。
///
/// 今届いた行は `DEINT_ROW_FRESH`。残っている行は、補間で**織り込みの値から
/// `DEINT_ROW_VISIBLE` 以上動いた画素**の数を `DEINT_ROW_GAIN` 倍して
/// `DEINT_ROW_MAX` で頭打ちにした値(0 = 織り込みのまま)。
/// ★**動きの判定が開いた画素を数えない。** コンポーネントの静止画でも、ノイズで
///   閾値をわずかに超える画素が1行(2048サンプル)に何十もあり、ほぼ全行が
///   「補間」に見えた。そこでの補間幅はノイズ程度で絵は変わらない。
/// ★**割合ではなく数で見る。** 横に飛ぶ弾は1行の数%しかなく、割合では見えない。
///   32画素(弾1つ分ほど)で頭打ちにする。
pub(crate) const DEINT_ROW_FRESH: u8 = u8::MAX;
pub(crate) const DEINT_ROW_MAX: u8 = 254;
const DEINT_ROW_GAIN: usize = 8;
const DEINT_ROW_VISIBLE: i32 = 16;
/// 調査表示で補間した画素に重ねる色(計測帯の橙と同じ)。元の絵と半々に混ぜる
const DEINT_TINT: [u8; 3] = [0xFF, 0x8C, 0x1A];

/// Adaptive の速い経路(内訳も色も付けないとき。普段はこちら)。
///
/// やることは `deinterlace_rows` の一般の経路と同じで、結果も1ビットも変わらない
/// (`adaptive_fast_path_matches_general`)。行ごとに「動きの量」を先に作り、画素の
/// 計算を分岐の無い8ビットの引き算・比較だけにして、CPU がまとめて計算できる形にしてある
fn adaptive_rows(out: &mut [u8], rows: std::ops::Range<usize>, fb: &[u8], hist: &DeintHist,
                 have_p2: bool, seen: &[bool], w: usize, h: usize) {
    let row_seen = |y: usize| seen.get(y).copied().unwrap_or(false);
    let row = |y: usize| (y * w * 4)..((y + 1) * w * 4);
    // 過去からの差(3チャンネルの最大)を m に重ねる
    fn add_diff(m: &mut [u8], a: &[u8], b: &[u8]) {
        for ((m, a), b) in m.iter_mut().zip(a.chunks_exact(4)).zip(b.chunks_exact(4)) {
            let d = a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2]));
            *m = (*m).max(d);
        }
    }
    let y0 = rows.start;
    // 両端に1つずつ余白を置き、横に1画素ずつ広げるときの端の処理を無くす
    let mut m = vec![0u8; w + 2];
    let mut lim = vec![0u8; w];
    for s in rows {
        if row_seen(s) {
            continue;
        }
        let up = (s > 0 && row_seen(s - 1)).then(|| s - 1);
        let dn = (s + 1 < h && row_seen(s + 1)).then(|| s + 1);
        let (Some(a), Some(b)) = (up.or(dn), dn.or(up)) else { continue };
        m.fill(0);
        for y in [up, dn].into_iter().flatten() {
            add_diff(&mut m[1..=w], &fb[row(y)], &hist.p1[row(y)]);
        }
        if have_p2 {
            add_diff(&mut m[1..=w], &fb[row(s)], &hist.p2[row(s)]);
        }
        for (l, m) in lim.iter_mut().zip(m.windows(3)) {
            *l = m[0].max(m[1]).max(m[2]).saturating_sub(DEINT_CORE as u8);
        }
        // 片側しか無い行は a == b なので、平均がその行の値になる
        let (a, b, cur) = (&fb[row(a)], &fb[row(b)], &fb[row(s)]);
        let o = &mut out[(s - y0) * w * 4..(s - y0 + 1) * w * 4];
        for ((((o, a), b), c), &d) in o.chunks_exact_mut(4).zip(a.chunks_exact(4))
            .zip(b.chunks_exact(4)).zip(cur.chunks_exact(4)).zip(&lim)
        {
            for k in 0..3 {
                let bob = ((a[k] as u16 + b[k] as u16 + 1) >> 1) as u8;
                // bob は 0..=255 なので、下限・上限が 0 と 255 で止まっても同じ
                o[k] = bob.max(c[k].saturating_sub(d)).min(c[k].saturating_add(d));
            }
        }
    }
}

/// `deinterlace` の本体。`rows` の行だけを処理し、`out` はその行の範囲の絵
/// (`rows.start` 行目から)。履歴は進めない。
///
/// フィールドの途中で切り出す帯(cut_slice)にも使う。帯の最後の行の下がまだ
/// 届いていなければ、上の行だけで補間する(その行は次の帯では描き直さない)。
pub(crate) fn deinterlace_rows(
    out: &mut [u8],
    rows: std::ops::Range<usize>,
    fb: &[u8],
    hist: &DeintHist,
    seen: &[bool],
    w: usize,
    h: usize,
    mode: Deint,
    mut rows_out: Option<&mut [u8]>,
    tint: bool,
) {
    if let Some(r) = rows_out.as_deref_mut() {
        for y in rows.clone() {
            if let Some(v) = r.get_mut(y) {
                *v = if seen.get(y).copied().unwrap_or(false) { DEINT_ROW_FRESH } else { 0 };
            }
        }
    }
    let fresh = hist.p1.len() == fb.len();
    let have_p2 = fresh && hist.p2.len() == fb.len();
    let y0 = rows.start;
    if mode == Deint::Adaptive && fresh && rows_out.is_none() && !tint {
        adaptive_rows(out, rows, fb, hist, have_p2, seen, w, h);
        return;
    }
    if mode != Deint::Weave && (fresh || mode == Deint::Bob) {
        let row_seen = |y: usize| seen.get(y).copied().unwrap_or(false);
        let row = |y: usize| (y * w * 4)..((y + 1) * w * 4);
        let diff_row = |a: &[u8], b: &[u8]| -> Vec<u8> {
            a.chunks_exact(4).zip(b.chunks_exact(4))
                .map(|(a, b)| a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2])))
                .collect()
        };
        // 画素ごとの「過去からの差」(3チャンネルの最大)。今届いた行は上下2本の
        // 残っている行から使われるので、行ごとに1回だけ求める
        let mut motion: Vec<Vec<u8>> = vec![Vec::new(); h];
        if mode != Deint::Bob {
            for y in rows.start.saturating_sub(1)..(rows.end + 1).min(h) {
                if row_seen(y) {
                    motion[y] = diff_row(&fb[row(y)], &hist.p1[row(y)]);
                } else if mode == Deint::Adaptive && have_p2 {
                    motion[y] = diff_row(&fb[row(y)], &hist.p2[row(y)]);
                }
            }
        }
        let mut m = vec![0u8; w];
        for s in rows {
            if row_seen(s) {
                continue;
            }
            let up = (s > 0 && row_seen(s - 1)).then(|| s - 1);
            let dn = (s + 1 < h && row_seen(s + 1)).then(|| s + 1);
            if up.is_none() && dn.is_none() {
                continue;
            }
            if mode != Deint::Bob {
                // 上下(Adaptive では自分の行も)の差の大きい方
                m.fill(0);
                for y in [up, dn, Some(s)].into_iter().flatten() {
                    for (d, v) in m.iter_mut().zip(&motion[y]) {
                        *d = (*d).max(*v);
                    }
                }
            }
            let (mut left, mut here) = (0u8, m[0]);
            // 補間で目に見えて変わった画素の数(内訳用)
            let mut changed = 0usize;
            for x in 0..w {
                let right = if x + 1 < w { m[x + 1] } else { 0 };
                let mx = left.max(here).max(right) as i32;
                left = here;
                here = right;
                let mut moved = 0i32;
                let o = (s * w + x) * 4;
                let oo = ((s - y0) * w + x) * 4;
                for c in 0..3 {
                    let a = up.map(|y| fb[(y * w + x) * 4 + c] as i32);
                    let b = dn.map(|y| fb[(y * w + x) * 4 + c] as i32);
                    let bob = match (a, b) {
                        (Some(a), Some(b)) => (a + b + 1) >> 1,
                        (Some(v), None) | (None, Some(v)) => v,
                        (None, None) => unreachable!(),
                    };
                    let cur = fb[o + c] as i32;
                    let v = match mode {
                        Deint::Simple => {
                            if mx <= DEINT_MOTION_LO {
                                continue;
                            }
                            // 補間に寄せる割合(×256)
                            let k = ((mx - DEINT_MOTION_LO) * 256
                                / (DEINT_MOTION_HI - DEINT_MOTION_LO)).min(256);
                            cur + (((bob - cur) * k) >> 8)
                        }
                        Deint::Adaptive => {
                            let d = (mx - DEINT_CORE).max(0);
                            bob.clamp(cur - d, cur + d)
                        }
                        _ => bob,
                    };
                    out[oo + c] = v as u8;
                    moved = moved.max((v - cur).abs());
                }
                if moved >= DEINT_ROW_VISIBLE {
                    changed += 1;
                    if tint {
                        for c in 0..3 {
                            let v = &mut out[oo + c];
                            *v = ((*v as u16 + DEINT_TINT[c] as u16 + 1) >> 1) as u8;
                        }
                    }
                }
            }
            if let Some(v) = rows_out.as_deref_mut().and_then(|r| r.get_mut(s)) {
                *v = (changed * DEINT_ROW_GAIN).min(DEINT_ROW_MAX as usize) as u8;
            }
        }
    }
}

impl DeintHist {
    /// 履歴を1つずらす(p2 の領域を使い回して p1 を写し直す)。フィールドを
    /// 閉じるときだけ呼ぶ
    fn advance(&mut self, fb: &[u8]) {
        std::mem::swap(&mut self.p1, &mut self.p2);
        if self.p1.len() == fb.len() {
            self.p1.copy_from_slice(fb);
        } else {
            self.p1 = fb.to_vec();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::testutil::{pack_line, pack_mode};
    use crate::protocol::{Mode, PIXFMT_RGB555};

    fn test_mode() -> Mode {
        Mode {
            mode_id: 1, pixfmt: PIXFMT_RGB555, mflags: 0,
            hactive: 4, htotal: 5, vactive: 2, vtotal: 3,
            dotclk_hz: 450, hfreq_mhz_x1000: 90_000, vfreq_mhz_x1000: 30_000,
            frame_clocks: 0, frame_lines: 0, frame_vsyncs: 0, sys_clk_hz: 0, seq: 0,
        }
    }

    /// インターレース(VSYNCがフィールドごと)を受けて、閉じたフィールドの絵を返す。
    /// `px(field, slot, x)` が各画素の灰色の値。フィールド f の極性は f % 2。
    ///
    /// ★**実機と同じく mflags bit0 = 0 で流す。** インターレースかどうかは
    ///   組立がパリティの交互性から測る(update_interlace_measure)ので、
    ///   その判定を通った経路でデインターレースが走ることまで確かめる。
    fn run_interlaced(deint: Deint, w: u16, fields: u16,
                      px: impl Fn(u16, u16, u16) -> u8) -> Vec<CompletedFrame> {
        let mode = Mode { hactive: w, htotal: w + 2, vactive: 40, vtotal: 42, ..test_mode() };
        let mut asm = FrameAssembler::new();
        asm.deint = deint;
        // 内訳も作らせる(絵は変えない)
        asm.deint_debug = true;
        let mut seq = 0u16;
        asm.feed(&pack_mode(&mode, 0, seq));
        let mut out = Vec::new();
        for f in 0..=fields {
            for r in 0..20u16 {
                let slot = r * 2 + f % 2;
                seq += 1;
                let line: Vec<u8> = (0..w)
                    .flat_map(|x| { let v = px(f, slot, x); rgb555(v, v, v) })
                    .collect();
                if let Some(fr) = asm.feed(&pack_line(f, seq, slot, 0, PIXFMT_RGB555, 1, 0, &line)) {
                    out.push(fr);
                }
            }
        }
        assert!(asm.interlace_measured, "インタレースと判定されていない");
        out
    }

    fn gray_at(f: &CompletedFrame, slot: usize, x: usize) -> u8 {
        f.rgba[(slot * f.width + x) * 4 + 1]
    }

    /// 灰色(64)の地を、1フィールドに `speed` 画素ずつ右へ動く白い点。
    /// 最後に閉じたフィールド 12(極性0)の絵を返す
    fn moving_dot(deint: Deint, speed: u16) -> CompletedFrame {
        let px = move |f: u16, _slot: u16, x: u16| if x == f * speed { 255 } else { 64 };
        run_interlaced(deint, 40, 13, px).into_iter().last().unwrap()
    }

    /// 速い経路と、スレッドに分けた結果が、一般の経路と1ビットも違わない
    #[test]
    fn adaptive_fast_path_matches_general() {
        let (w, h) = (37usize, 41usize);
        let mut r = 0x1234_5678u32;
        let mut rnd = || { r ^= r << 13; r ^= r >> 17; r ^= r << 5; (r >> 8) as u8 };
        for case in 0..60 {
            // 静止に近い所・大きく動く所の両方が出るように、過去との差の幅を変える
            let span = [0u8, 3, 7, 20, 60, 255][case % 6];
            let fb: Vec<u8> = (0..w * h * 4).map(|_| rnd()).collect();
            let mut near = |src: &[u8]| -> Vec<u8> {
                src.iter().map(|&v| {
                    let d = if span == 0 { 0 } else { rnd() % span };
                    if rnd() & 1 == 0 { v.saturating_add(d) } else { v.saturating_sub(d) }
                }).collect()
            };
            let mut hist = DeintHist { p1: near(&fb), p2: if case % 5 == 0 { Vec::new() } else { near(&fb) } };
            // ふつうは1行おき。ときどき行が欠ける・続けて届く
            let seen: Vec<bool> = (0..h).map(|y| (y + case) % 2 == 0 && (case % 3 != 0 || y % 11 != 0))
                .collect();
            let mut want = fb.clone();
            let mut rows = vec![0u8; h];     // 内訳を頼むと一般の経路を通る
            deinterlace_rows(&mut want, 0..h, &fb, &hist, &seen, w, h, Deint::Adaptive,
                             Some(&mut rows), false);
            let mut got = fb.clone();
            deinterlace(&mut got, &fb, &mut hist, &seen, w, h, Deint::Adaptive, None, false);
            assert!(got == want, "case {case} で違う");
        }
    }

    /// 調査表示の行ごとの内訳: 今届いた行は FRESH、残っている行は動いている所
    /// だけ補間の度合いが立つ。Bob は全部、織り込みは全部 0。
    #[test]
    fn deinterlace_reports_rows() {
        // 点はスロット 10..20 の帯にだけある
        let px = |f: u16, slot: u16, x: u16| {
            if (10..20).contains(&slot) && x == f * 2 { 255 } else { 64 }
        };
        let rows_of = |d: Deint| run_interlaced(d, 40, 13, px)
            .into_iter().last().unwrap().deint_rows.expect("内訳が付いていない");
        let r = rows_of(Deint::Adaptive);
        assert_eq!(r.len(), 40);
        // フィールド 12(極性0)を閉じた絵なので、偶数が今届いた行
        for y in (0..40).step_by(2) {
            assert_eq!(r[y], DEINT_ROW_FRESH, "行 {y}");
        }
        for y in (1..40).step_by(2) {
            if (11..19).contains(&y) {
                assert!(r[y] > 0, "行 {y}: 動いているのに織り込みのまま");
            } else if !(9..=19).contains(&y) {
                assert_eq!(r[y], 0, "行 {y}: 止まっているのに補間した");
            }
        }
        // Bob も、点の行(上下の行と値が違う所)だけを変えたと出る
        let bob = rows_of(Deint::Bob);
        assert!(bob[13] > 0 && bob[31] == 0, "{bob:?}");
        // 止まっている地にノイズ程度の揺れがあっても織り込みのまま(実機で、
        // 静止画なのにほぼ全行が補間と出た)
        let noisy = |f: u16, slot: u16, x: u16| {
            let n = ((f as u32 * 7 + slot as u32 * 13 + x as u32 * 5) % 3) as u8 * 8;
            64 + n
        };
        let r = run_interlaced(Deint::Adaptive, 40, 13, noisy)
            .into_iter().last().unwrap().deint_rows.unwrap();
        assert!((1..39).step_by(2).all(|y| r[y] == 0), "{r:?}");
        let weave = rows_of(Deint::Weave);
        assert!((1..40).step_by(2).all(|y| weave[y] == 0), "{weave:?}");
    }

    /// 調査表示の色: 補間で変わった画素にだけ橙が乗り、他の画素は変わらない。
    #[test]
    fn deinterlace_tints_only_changed_pixels() {
        let w = 40;
        let (h, n) = (40usize, w * 40 * 4);
        // 残っている行(奇数)にだけ前のフィールドの点(x=11)、今の行は x=12
        let mut fb = vec![64u8; n];
        for y in 0..h {
            let x = if y % 2 == 0 { 12 } else { 11 };
            fb[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(255);
        }
        let seen: Vec<bool> = (0..h).map(|y| y % 2 == 0).collect();
        let hist = DeintHist { p1: vec![64u8; n], p2: vec![64u8; n] };
        let run = |tint: bool| {
            let mut out = fb.clone();
            deinterlace_rows(&mut out, 0..h, &fb, &hist, &seen, w, h, Deint::Adaptive, None, tint);
            out
        };
        let (plain, tinted) = (run(false), run(true));
        let px = |b: &[u8], y: usize, x: usize| b[(y * w + x) * 4..(y * w + x) * 4 + 3].to_vec();
        // 点の残り(x=11)と今の点(x=12)は補間で変わったので橙が乗る
        for x in [11, 12] {
            let (p, t) = (px(&plain, 21, x), px(&tinted, 21, x));
            assert_ne!(p, t, "x={x} に色が乗っていない");
            assert!(t[0] > t[2], "x={x} が橙でない: {t:?}");
        }
        // 止まっている所と今届いた行はそのまま
        assert_eq!(px(&plain, 21, 30), px(&tinted, 21, 30));
        assert_eq!(px(&plain, 20, 12), px(&tinted, 20, 12));
    }

    /// 横に動く点は、残っている行(1フィールド前)で位置が食い違って縞になる。
    /// どの動き適応でも、ゆっくりならその行を今のフィールドから補間して消す
    #[test]
    fn deinterlace_removes_combing_of_moving_dot() {
        // 点は今 x=12、残っている行(奇数)はフィールド 11 の点 x=11 を持っている
        let woven = moving_dot(Deint::Weave, 1);
        assert_eq!(gray_at(&woven, 21, 11), 255, "素の織り込みなら1フィールド前の点が残る");
        assert!(gray_at(&woven, 21, 12) < 80);
        for d in [Deint::Simple, Deint::Adaptive, Deint::Bob] {
            let f = moving_dot(d, 1);
            // 今の点は残っている行でも出る(上下の今の行から補間)
            assert!(gray_at(&f, 21, 12) > 200, "{d:?}: 動いた点が補間されていない");
            // 1フィールド前の点の残りは消える
            assert!(gray_at(&f, 21, 11) < 80, "{d:?}: 前のフィールドの点が縞で残る");
            // 動いていない所は触らない
            assert_eq!(gray_at(&f, 21, 30), gray_at(&woven, 21, 30), "{d:?}");
        }
    }

    /// **速い動きは、残っている行にだけ映る。** 3画素/フィールドで動くと、
    /// 1フィールド前の点の位置(x=33)は今の行でも2フィールド前の行でも地のまま
    /// なので、上下しか見ない Simple は動きと気づかず縞が残る。Adaptive は
    /// 残っている行自身を3フィールド前と比べて拾う
    #[test]
    fn adaptive_catches_motion_only_in_the_kept_field() {
        let simple = moving_dot(Deint::Simple, 3);
        assert_eq!(gray_at(&simple, 21, 33), 255, "前提: Simple はここを拾えない");
        let f = moving_dot(Deint::Adaptive, 3);
        assert!(gray_at(&f, 21, 33) < 80, "残っている行だけの動きが縞で残る: {}",
                gray_at(&f, 21, 33));
        assert!(gray_at(&f, 21, 36) > 200, "今の点が補間されていない");
    }

    /// **低遅延全画面の帯にも掛かる。** 帯の写しはそのまま描かれ、後から届く
    /// フレーム全体は帯で出していない行しか描かない(fullscreen.rs)ので、
    /// 帯の側でデインターレースしないと全画面だけ縞が残る
    #[test]
    fn deinterlace_applies_to_slices() {
        let w = 40u16;
        let mode = Mode { hactive: w, htotal: w + 2, vactive: 40, vtotal: 42, ..test_mode() };
        let px = |f: u16, x: u16| if x == f { 255u8 } else { 64 };
        for (deint, ghost_gone) in [(Deint::Weave, false), (Deint::Adaptive, true)] {
            let mut asm = FrameAssembler::new();
            asm.deint = deint;
            asm.slices = 4;
            let mut seq = 0u16;
            asm.feed(&pack_mode(&mode, 0, seq));
            // 最後のフィールド 13(極性1)の帯から組み立てた絵
            let mut img = vec![0u8; w as usize * 40 * 4];
            for f in 0..=13u16 {
                for r in 0..20u16 {
                    let slot = r * 2 + f % 2;
                    seq += 1;
                    let line: Vec<u8> = (0..w)
                        .flat_map(|x| { let v = px(f, x); rgb555(v, v, v) })
                        .collect();
                    asm.feed(&pack_line(f, seq, slot, 0, PIXFMT_RGB555, 1, 0, &line));
                    if let Some(sl) = asm.take_slice() {
                        if sl.frame_idx == 13 {
                            let o = sl.y0 * w as usize * 4;
                            img[o..o + sl.rgba.len()].copy_from_slice(&sl.rgba);
                        }
                    }
                }
            }
            // 残っている偶数行 20 は、フィールド 12 の点(x=12)を持っている
            let at = |x: usize| img[(20 * w as usize + x) * 4 + 1];
            if ghost_gone {
                assert!(at(12) < 80, "帯に前のフィールドの点が縞で残る: {}", at(12));
                assert!(at(13) > 200, "帯で今の点が補間されていない: {}", at(13));
            } else {
                assert_eq!(at(12), 255, "前提: 織り込みなら残る");
            }
        }
    }

    /// 静止した細かい横縞(1行おき)は、動き適応では織り込みのまま残す。
    /// Bob は残っている行を常に補間するので縞が潰れる(ブラウン管寄りの方式で、
    /// それが仕様)
    #[test]
    fn deinterlace_keeps_static_vertical_detail() {
        let px = |_f: u16, slot: u16, _x: u16| if slot % 2 == 0 { 200 } else { 32 };
        for d in [Deint::Simple, Deint::Adaptive] {
            let frames = run_interlaced(d, 8, 13, px);
            for f in frames.iter().skip(4) {
                for slot in 1..39 {
                    let want = if slot % 2 == 0 { 200 } else { 32 };
                    let got = gray_at(f, slot, 3) as i32;
                    assert!((got - want).abs() <= 8, "{d:?} slot {slot}: {got} (期待 {want})");
                }
            }
        }
        let f = run_interlaced(Deint::Bob, 8, 13, px).into_iter().last().unwrap();
        // 最後は極性0。残っている奇数行は上下の偶数行(200)で埋まる
        assert!(gray_at(&f, 21, 3) > 190, "Bob なのに織り込みのまま");
    }

    fn rgb555(r8: u8, g8: u8, b8: u8) -> [u8; 2] {
        let v = ((r8 as u16 >> 3) << 10) | ((g8 as u16 >> 3) << 5) | (b8 as u16 >> 3);
        v.to_le_bytes()
    }

    #[test]
    fn native_right_filter_crosses_fragments_without_changing_probes() {
        for fmt in [proto::PIXFMT_RGB888,PIXFMT_RGB555] {
            let mut asm=FrameAssembler::new();
            asm.loupe_enabled=true;
            asm.dot_right_milli=250;
            let mode=Mode{pixfmt:fmt,..test_mode()};
            asm.feed(&pack_mode(&mode,0,1));
            let pixel=|v| if fmt==PIXFMT_RGB555 {rgb555(v,v,v).to_vec()} else {vec![v;3]};
            asm.feed(&pack_line(0,2,0,1,fmt,1,0,&pixel(160)));
            asm.feed(&pack_line(0,3,0,2,fmt,1,0,&pixel(0)));
            let f=asm.feed(&pack_line(1,4,0,1,fmt,1,0,&pixel(0))).unwrap();
            let (expected,raw)=if fmt==PIXFMT_RGB555 {(206,20)}else{(200,160)};
            assert_eq!(f.rgba[4],expected);
            assert_eq!(f.raw_rgb.unwrap().pixel([1,0]),Some([raw;3]));
        }
    }

    /// にじみ軽減を組み立ての後へ遅らせても、断片ごとに掛けたときと同じ絵になる
    #[test]
    fn deferred_native_filter_matches_per_fragment() {
        let run = |dots512: bool| {
            let mut asm = FrameAssembler::new();
            (asm.dots512, asm.dot_a_milli, asm.dot_right_milli) = (dots512, 340, 150);
            let mode = Mode { pixfmt: PIXFMT_RGB555, htotal: 1104, hactive: 1104, ..test_mode() };
            asm.feed(&pack_mode(&mode, 0, 1));
            let px = |v: &[u8]| v.iter().flat_map(|&v| rgb555(v, v, v)).collect::<Vec<_>>();
            let (a, b) = (px(&[200, 40, 40, 255]), px(&[0, 120, 80]));
            let line = |frame, seq, off, data: &[u8]|
                pack_line(frame, seq, 0, off, PIXFMT_RGB555, 1, 0, data);
            asm.feed(&line(0, 2, 10, &a));
            asm.feed(&line(0, 3, 14, &b));
            let f = asm.feed(&line(1, 4, 0, &a)).unwrap();
            assert_eq!(f.dots512_verdict.is_some(), dots512, "対象の条件に入っていない");
            f.rgba
        };
        // 最後の画素だけは違ってよい(断片の終わりでは右隣を自分と同じとみなす)
        let (a, b) = (run(false), run(true));
        assert_eq!(a[..16 * 4], b[..16 * 4]);
        assert!(a[10 * 4] > 0);
    }

    #[test]
    fn loupe_reads_wire_codes_before_dot_restoration() {
        for (fmt, bytes, expected) in [
            (proto::PIXFMT_RGB888, vec![30, 60, 90], [30, 60, 90]),
            (PIXFMT_RGB555, rgb555(248, 120, 56).to_vec(), [31, 15, 7]),
        ] {
            let mut asm = FrameAssembler::new();
            asm.loupe_enabled = true;
            asm.dot_a_milli = 500;
            let mode = Mode { pixfmt: fmt, ..test_mode() };
            asm.feed(&pack_mode(&mode, 0, 1));
            asm.feed(&pack_line(0, 2, 0, 1, fmt, 1, 0, &bytes));
            let frame = asm.feed(&pack_line(1, 3, 0, 1, fmt, 1, 0, &bytes)).unwrap();
            let raw = frame.raw_rgb.unwrap();
            assert_eq!(raw.pixel([1,0]), Some(expected));
            assert_eq!(raw.pixel([1,1]), Some(expected)); // progressive の複製行
            assert_eq!(raw.pixel([0,0]), None); // 届かなかった画素
            assert_ne!(frame.rgba[4..7], expected);
        }
    }

    #[test]
    fn assembles_full_frames_and_counts_losses() {
        let mut asm = FrameAssembler::new();
        let mut seq = 0u16;
        let mut send = |asm: &mut FrameAssembler, d: Vec<u8>| asm.feed(&d);

        assert!(send(&mut asm, pack_mode(&test_mode(), 0, seq)).is_none());
        for frame in 0..2u16 {
            for line in 0..2u16 {
                seq += 1;
                let px: Vec<u8> = (0..4)
                    .flat_map(|x| rgb555(x * 8 + frame as u8, 0, line as u8 * 8))
                    .collect();
                let got = send(&mut asm, pack_line(frame, seq, line, 0, PIXFMT_RGB555, 1, 0, &px));
                if frame == 1 && line == 0 {
                    // 次フレームの最初のLINEで前フレームが完成する
                    let f = got.expect("frame 0 should complete");
                    assert_eq!((f.frame_idx, f.width, f.height), (0, 4, 2));
                    assert_eq!(f.fill_ratio, 1.0);
                    // 先頭ピクセル: r8=0→0, b8=0→0 のビット複製
                    assert_eq!(&f.rgba[..4], &[0, 0, 0, 255]);
                    // x=3: r8=24→r5=3→(3<<3)|(3>>2)=24
                    assert_eq!(f.rgba[3 * 4], 24);
                } else {
                    assert!(got.is_none());
                }
            }
        }
        assert_eq!(asm.stats.lost_packets, 0);
        assert_eq!(asm.stats.orphan_lines, 0);

        // 欠番は遅着を待つ窓の外へ出た時点で確定する
        seq += 2;
        let px: Vec<u8> = (0..4).flat_map(|_| rgb555(0, 0, 0)).collect();
        send(&mut asm, pack_line(1, seq, 1, 0, PIXFMT_RGB555, 1, 0, &px));
        assert_eq!(asm.stats.lost_packets, 0);
        for _ in 0..63 {
            seq += 1;
            asm.track_seq(seq, std::time::Instant::now());
        }
        assert_eq!(asm.stats.lost_packets, 1);

        // 未知mode_idのLINEは迷子扱い
        seq += 1;
        send(&mut asm, pack_line(1, seq, 0, 0, PIXFMT_RGB555, 9, 0, &px));
        assert_eq!(asm.stats.orphan_lines, 1);
    }

    #[test]
    fn late_line_at_wrap_does_not_close_or_retimestamp_the_new_frame() {
        use std::time::{Duration, Instant};
        let mut asm = FrameAssembler::new();
        asm.feed(&pack_mode(&test_mode(), 0, 65532));
        let start = Instant::now();
        let mut line = |frame, seq, row, ms| {
            let packet = pack_line(frame, seq, row, 0, PIXFMT_RGB555, 1, 0, &[0; 8]);
            asm.feed_at(&packet, start + Duration::from_millis(ms))
        };
        assert!(line(65535, 65533, 0, 0).is_none());
        assert_eq!(line(0, 65535, 0, 1).unwrap().frame_idx, 65535);
        assert!(line(0, 0, 1, 2).is_none());
        assert!(line(65535, 65534, 1, 3).is_none());
        let frame = line(1, 1, 0, 4).unwrap();
        assert_eq!((frame.frame_idx, frame.fill_ratio), (0, 1.0));
        let stamps = frame.stamps.unwrap();
        assert_eq!(stamps.last, start + Duration::from_millis(2));
        // 再起動で番号が戻ったときは、古い画を出さず新しい番号から再開する。
        assert!(line(0, 0, 0, 2000).is_none());
        assert_eq!(line(1, 1, 0, 2010).unwrap().frame_idx, 0);
    }

    #[test]
    fn seq_window_counts_only_expired_holes() {
        let mut asm = FrameAssembler::new();
        for seq in [65533, 0, 65535, 65535, 1, 64] {
            asm.track_seq(seq, std::time::Instant::now());
        }
        assert_eq!(asm.stats.lost_packets, 1); // 65534 だけが窓から出た
        asm.track_seq(200, std::time::Instant::now()); // 2..199 のうち 64 は受信済み、137..199 はまだ窓内
        assert_eq!(asm.stats.lost_packets, 135);
        asm.resync_seq();
        assert_eq!(asm.stats.lost_packets, 198);
        asm.track_seq(0, std::time::Instant::now());
        asm.track_seq(64, std::time::Instant::now());
        assert_eq!(asm.stats.lost_packets, 198);
    }

    #[test]
    fn idle_stream_finishes_pending_loss_before_restarted_board_sends_mode() {
        use std::time::{Duration, Instant};
        for old_seq in [1200, 40000] {
            let mut asm = FrameAssembler::new();
            let now = Instant::now();
            let later = now + Duration::from_secs(2);
            asm.feed_at(&pack_mode(&test_mode(), 0, old_seq), now);
            asm.feed_at(&pack_mode(&test_mode(), 0, old_seq + 2), now);
            assert_eq!(asm.stats.lost_packets, 0);
            asm.feed_at(&pack_mode(&test_mode(), 0, 0), later);
            assert_eq!(asm.stats.lost_packets, 1);
            asm.feed_at(&pack_mode(&test_mode(), 0, 2), later);
            asm.finish_seq_if_idle(later + Duration::from_secs(1));
            asm.resync_seq();
            assert_eq!(asm.stats.lost_packets, 2);
        }
    }

    #[test]
    fn queued_decode_returns_its_own_line_times_and_count() {
        use std::time::{Duration, Instant};
        let mut asm = FrameAssembler::new();
        asm.enable_decode_worker();
        asm.feed(&pack_mode(&test_mode(), 0, 0));
        let start = Instant::now();
        // 2枚目が閉じるまで1枚目の結果を取り出さず、ジョブを確実に保留させる。
        for (i, (frame, row)) in [(0, 0), (0, 1), (1, 0), (2, 0)].into_iter().enumerate() {
            let packet = pack_line(frame, i as u16 + 1, row, 0, proto::PIXFMT_YC8, 1, 0, &[0; 8]);
            asm.feed_at(&packet, start + Duration::from_millis(i as u64));
        }
        for (idx, lines, first, last, trigger) in [(0, 2, 0, 1, 2), (1, 1, 2, 2, 3)] {
            let frame = loop {
                if let Some(frame) = asm.take_decoded() { break frame; }
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            };
            assert_eq!((frame.frame_idx, frame.lines), (idx, lines));
            let stamps = frame.stamps.unwrap();
            assert_eq!([stamps.first, stamps.last, stamps.trigger],
                       [first, last, trigger].map(|ms| start + Duration::from_millis(ms)));
        }
    }

    /// 帯(届いたラインから順に描く用)。高さは前のフレームのライン数 / slices で、
    /// 最後の行に達したらフレームの終わりを待たずに残りを出す
    #[test]
    fn slices_follow_previous_frame_lines() {
        let mut asm = FrameAssembler::new();
        let mut m = test_mode();
        m.vactive = 8; // バッファは 8 行、実際の絵は 6 行
        asm.feed(&pack_mode(&m, 0, 0));
        asm.slices = 2;
        let px: Vec<u8> = (0..4).flat_map(|x| rgb555(x * 8, 0, 0)).collect();
        let mut seq = 0u16;
        let mut got: Vec<(u16, usize, usize)> = Vec::new();
        for frame in 0..3u16 {
            for line in 0..6u16 {
                seq += 1;
                asm.feed(&pack_line(frame, seq, line, 0, PIXFMT_RGB555, 1, 0, &px));
                if let Some(sl) = asm.take_slice() {
                    assert_eq!((sl.width, sl.height), (4, 8));
                    got.push((sl.frame_idx, sl.y0, sl.rgba.len() / (4 * 4)));
                }
            }
        }
        // 1フレーム目は前のライン数が分からないので1行ずつ出る。
        // 前のフレームの 6 行が分かってからは 3 行ずつの帯が2本
        assert_eq!(&got[got.len() - 4..], &[(1, 0, 3), (1, 3, 3), (2, 0, 3), (2, 3, 3)]);
    }

    /// **1行が複数の断片で届いても、帯に途中までの行を入れない。** 入れると
    /// その行の残りは消したての黒のまま全画面に出る(帯の境目の横線)
    #[test]
    fn slices_wait_for_last_fragment() {
        let mut asm = FrameAssembler::new();
        let mut m = test_mode();
        m.vactive = 4;
        asm.feed(&pack_mode(&m, 0, 0));
        asm.slices = 2;
        let half: Vec<u8> = (0..2).flat_map(|_| rgb555(255, 255, 255)).collect();
        let mut seq = 0u16;
        let mut got: Vec<Slice> = Vec::new();
        for frame in 0..3u16 {
            for line in 0..4u16 {
                for (off, last) in [(0u16, false), (2, true)] {
                    seq += 1;
                    let mut p = pack_line(frame, seq, line, off, PIXFMT_RGB555, 1, 0, &half);
                    if !last {
                        p[3] &= !proto::LINE_FLAG_LAST_FRAGMENT;
                    }
                    asm.feed(&p);
                    got.extend(asm.take_slice());
                }
            }
        }
        let tail: Vec<_> = got.iter().filter(|s| s.frame_idx == 2).collect();
        assert_eq!(tail.iter().map(|s| s.y0).collect::<Vec<_>>(), [0, 2]);
        for s in tail {
            assert!(s.rgba.chunks_exact(4).all(|px| px[0] > 200),
                    "帯 y0={} に書き終わっていない(黒い)画素がある", s.y0);
        }
    }

    /// YC8(生8bit)は byte0(緑ch=CVBS/Y)をグレースケールに置く。
    /// コンポジットの波形をそのまま目で見るための表示なので、Yが3成分に
    /// 等しく入り、byte1(赤ch=C)は色として混ざらないことを確かめる。
    #[test]
    fn yc8_maps_y_to_grayscale() {
        use crate::protocol::PIXFMT_YC8;
        let mut asm = FrameAssembler::new();
        let mut m = test_mode();
        m.pixfmt = PIXFMT_YC8;
        assert!(asm.feed(&pack_mode(&m, 0, 0)).is_none());

        // Y = 0, 64, 128, 255 / C は全て 0xFF(混ざったら気づく値)
        let ys = [0u8, 64, 128, 255];
        let px: Vec<u8> = ys.iter().flat_map(|&y| [y, 0xFF]).collect();
        assert!(asm.feed(&pack_line(0, 1, 0, 0, PIXFMT_YC8, 1, 0, &px)).is_none());
        assert!(asm.feed(&pack_line(0, 2, 1, 0, PIXFMT_YC8, 1, 0, &px)).is_none());
        // 次フレームの先頭で前フレームが完成する
        let f = asm
            .feed(&pack_line(1, 3, 0, 0, PIXFMT_YC8, 1, 0, &px))
            .expect("frame 0 should complete");
        assert_eq!(f.fill_ratio, 1.0);
        for (x, &y) in ys.iter().enumerate() {
            assert_eq!(&f.rgba[x * 4..x * 4 + 3], &[y, y, y],
                       "x={x} は Y をそのまま3成分に置く");
        }
    }

    /// コンポーネントの基準色が RGB の基準色に戻ること(BT.601 の75%カラーバー)
    #[test]
    fn ypbpr_bars_map_to_rgb() {
        use super::ypbpr_to_rgb;
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= 2);
        assert_eq!(ypbpr_to_rgb(16, 128, 128), [0, 0, 0]);
        assert_eq!(ypbpr_to_rgb(235, 128, 128), [255, 255, 255]);
        // 75% 赤 / 緑 / 青(Y, Cb, Cr は BT.601 の表の値)
        assert!(near(ypbpr_to_rgb(65, 100, 212), [191, 0, 0]), "{:?}", ypbpr_to_rgb(65, 100, 212));
        assert!(near(ypbpr_to_rgb(112, 72, 58), [0, 191, 0]), "{:?}", ypbpr_to_rgb(112, 72, 58));
        assert!(near(ypbpr_to_rgb(35, 212, 114), [0, 0, 191]), "{:?}", ypbpr_to_rgb(35, 212, 114));
    }

    /// コンポーネントの黒が浮いていても、バックポーチを基準に (0,0,0) に戻ること。
    /// 実機の値(黒 Y=20 / Cb=126 / Cr=127)で確かめる
    #[test]
    fn rgbi4_expands_low_nibble_first() {
        // 画素0 = 0x1(赤)、画素1 = 0xE(I+青+緑)、画素2 = 0x8(I だけ)
        let px = [0xE1, 0x08];
        use crate::palette::Palette;
        assert_eq!(expand_rgbi4(&px, 3, Palette::Rgb8), vec![255, 0, 0, 0, 255, 255, 0, 0, 0]);
        assert_eq!(expand_rgbi4(&px, 3, Palette::Rgbi16), vec![170, 0, 0, 85, 255, 255, 85, 85, 85]);
        // count が奇数なら最後の上位4bitは使わない
        assert_eq!(expand_rgbi4(&px, 4, Palette::Rgb8).len(), 12);
    }

    #[test]
    fn ycbcr_black_follows_back_porch() {
        use crate::protocol::PIXFMT_RGB888;
        let mut asm = FrameAssembler::new();
        asm.ycbcr = true;
        let mut m = test_mode();
        m.pixfmt = PIXFMT_RGB888;
        m.hactive = 858;
        m.htotal = 858;
        assert!(asm.feed(&pack_mode(&m, 0, 0)).is_none());
        // byte0=Pr byte1=Y byte2=Pb。同期 0..62 は Y=0、以降は黒(20/126/127)、
        // 300 番だけ白(黒+219)
        let mut px = Vec::new();
        for x in 0..858usize {
            let y = if x < 62 { 0 } else if x == 300 { 20 + 219 } else { 20 };
            px.extend_from_slice(&[127, y, 126]);
        }
        let mut seq = 0;
        let mut last = None;
        for frame in 0..3u16 {
            for line in 0..2u16 {
                seq += 1;
                if let Some(f) = asm.feed(&pack_line(frame, seq, line, 0, PIXFMT_RGB888, 1, 0, &px)) {
                    last = Some(f);
                }
            }
        }
        let f = last.expect("フレームが完成しない");
        assert_eq!(&f.rgba[200 * 4..200 * 4 + 3], &[0, 0, 0], "黒が浮いている");
        assert_eq!(&f.rgba[300 * 4..300 * 4 + 3], &[255, 255, 255], "白が白にならない");
    }

    /// 送出範囲を固定した YCC422(112 から 724画素。バックポーチは終わりの
    /// 8サンプルだけ)でも、黒がバックポーチ基準で (0,0,0) に戻り、白が白になる。
    /// 1ラインを1パケットに収める構成そのもの
    #[test]
    fn ycc422_window_black_follows_back_porch() {
        use crate::protocol::PIXFMT_YCC422;
        let mut asm = FrameAssembler::new();
        asm.ycbcr = true;
        let mut m = test_mode();
        m.pixfmt = PIXFMT_YCC422;
        m.hactive = 858;
        m.htotal = 858;
        assert!(asm.feed(&pack_mode(&m, 0, 0)).is_none());
        // 黒は実機の値(Y=20 / Cb=126 / Cr=127)、300 番だけ白(黒+219)。
        // Y0 Cb Y1 Cr の並びで 112..836 を送る
        let (start, len) = (112u16, 724usize);
        let mut px = Vec::new();
        for x in (start as usize..start as usize + len).step_by(2) {
            let y = |x: usize| if x == 300 { 20 + 219 } else { 20 };
            px.extend_from_slice(&[y(x), 126, y(x + 1), 127]);
        }
        let mut seq = 0;
        let mut last = None;
        for frame in 0..4u16 {
            for line in 0..2u16 {
                seq += 1;
                if let Some(f) = asm.feed(&pack_line(frame, seq, line, start, PIXFMT_YCC422, 1, 0, &px)) {
                    last = Some(f);
                }
            }
        }
        let f = last.expect("フレームが完成しない");
        assert_eq!(&f.rgba[200 * 4..200 * 4 + 3], &[0, 0, 0], "黒が浮いている");
        assert_eq!(&f.rgba[300 * 4..300 * 4 + 3], &[255, 255, 255], "白が白にならない");
    }

    /// CVBS8(1B/px)は YC8 の緑ch と同じ絵になる(赤ch は0として扱う)
    #[test]
    fn cvbs8_matches_yc8() {
        use crate::protocol::{PIXFMT_CVBS8, PIXFMT_YC8};
        let ys = [0u8, 64, 128, 255];
        let run = |fmt: u8, px: &[u8]| {
            let mut asm = FrameAssembler::new();
            let mut m = test_mode();
            m.pixfmt = fmt;
            assert!(asm.feed(&pack_mode(&m, 0, 0)).is_none());
            assert!(asm.feed(&pack_line(0, 1, 0, 0, fmt, 1, 0, px)).is_none());
            assert!(asm.feed(&pack_line(0, 2, 1, 0, fmt, 1, 0, px)).is_none());
            asm.feed(&pack_line(1, 3, 0, 0, fmt, 1, 0, px)).expect("frame 0 should complete")
        };
        let yc8: Vec<u8> = ys.iter().flat_map(|&y| [y, 0]).collect();
        let a = run(PIXFMT_YC8, &yc8);
        let b = run(PIXFMT_CVBS8, &ys);
        assert_eq!(a.rgba, b.rgba);
        for (x, &y) in ys.iter().enumerate() {
            assert_eq!(&b.rgba[x * 4..x * 4 + 3], &[y, y, y]);
        }
    }

    /// 試験用のコンポジット1行(YC8、2B/px)。ntsc.rs の試験と同じ合成: 同期・
    /// バースト・2色の帯。隣の行と、フレームごと(=1 NTSCフレームおき)に副搬送波を
    /// 180°反転させる。帯の境目をフレームごとにずらして、3次元コムの動き検出にも
    /// 差を出す
    fn composite_yc8(dotclk_hz: u32, frame: u16, line: u16) -> Vec<u8> {
        let sps = dotclk_hz as f32;
        let at = |us: f32| (us * 1e-6 * sps) as usize;
        let (cpi, porch) = (0.78f32, 158.0f32);
        let flip = std::f32::consts::PI * (line as f32 + (frame / 2) as f32);
        let mut px = Vec::new();
        for n in 0..1820usize {
            let psi = 2.0 * std::f32::consts::PI * (n as f32 - at(5.4) as f32) / 8.0 - flip;
            let val = if n < at(4.7) {
                porch - 40.0 * cpi
            } else if (at(5.4)..at(7.7)).contains(&n) {
                porch + 20.0 * cpi * psi.cos()
            } else if n >= at(9.6) {
                let red = (n + frame as usize * 16) % 600 < 300;
                let (r, g, b) = if red { (0.8f32, 0.2, 0.2) } else { (0.2, 0.3, 0.8) };
                let yy = 0.299 * r + 0.587 * g + 0.114 * b;
                let c = (-0.493 * (b - yy) * psi.cos() + 0.877 * (r - yy) * psi.sin()) * 0.5;
                porch + (yy * 100.0 + c * 100.0) * cpi
            } else {
                porch
            };
            px.extend_from_slice(&[val.clamp(0.0, 255.0) as u8, 0]);
        }
        px
    }

    /// 常駐スレッドで復調しても、組立側で復調したときと同じ絵になる。
    /// 欠けた行(減衰・前の結果の保持)と3次元コムの履歴も含めて比べる
    #[test]
    fn decode_worker_matches_inline() {
        use crate::protocol::PIXFMT_YC8;
        let mut m = test_mode();
        m.pixfmt = PIXFMT_YC8;
        m.hactive = 1820;
        m.htotal = 1820;
        m.vactive = 24;
        m.dotclk_hz = 28_636_364; // 8fsc
        let line_px = |frame: u16, line: u16| composite_yc8(m.dotclk_hz, frame, line);
        let run = |worker: bool| {
            let mut asm = FrameAssembler::new();
            asm.set_decay(0.5);
            if worker {
                asm.enable_decode_worker();
            }
            assert!(asm.feed(&pack_mode(&m, 0, 0)).is_none());
            let mut out = Vec::new();
            let mut seq = 0;
            for frame in 0..8u16 {
                for line in 0..24u16 {
                    // 3フレーム目は5行目を落とす(太らせの経路)
                    if frame == 3 && line == 5 {
                        continue;
                    }
                    seq += 1;
                    let px = line_px(frame, line);
                    let f = asm.feed(&pack_line(frame, seq, line, 0, PIXFMT_YC8, 1, 0, &px));
                    if let Some(f) = f {
                        out.push(f.rgba);
                    } else if worker && frame > 0 && line == 0 {
                        let t = std::time::Instant::now();
                        loop {
                            if let Some(f) = asm.take_decoded() {
                                out.push(f.rgba);
                                break;
                            }
                            assert!(t.elapsed().as_secs() < 5, "復調が返ってこない");
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                    }
                }
            }
            (out, asm.ntsc_info.map(|i| i.lines_locked), asm.stats.decode_skipped)
        };
        let (a, la, _) = run(false);
        let (b, lb, skipped) = run(true);
        assert_eq!(a.len(), 7);
        assert_eq!(skipped, 0);
        assert_eq!(la, lb);
        assert!(la.unwrap_or(0) > 0, "色がロックしていない(試験信号の問題)");
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert!(x == y, "フレーム {i} が違う");
        }
    }

    /// ★**入力を切り替えたとき、MODE の伝送形式が遅れても復調する。** ボードの
    ///   mode_id は固定(1)で、MODE は1秒ごと。入力を切り替えると、解像度の
    ///   変わった MODE が伝送形式の変更より先に届くことがある。以前は解像度が
    ///   変わった瞬間の MODE の形式だけで生サンプルの置き場を決めていたので、
    ///   X68000(RGB)→ コンポジットで置き場が無いまま白黒になった
    #[test]
    fn composite_after_rgb_decodes_even_if_mode_pixfmt_lags() {
        use crate::protocol::{PIXFMT_CVBS8, PIXFMT_RGB555};
        let mut asm = FrameAssembler::new();
        let mut m = test_mode();
        m.pixfmt = PIXFMT_RGB555;
        m.hactive = 768;
        m.htotal = 768;
        m.vactive = 24;
        assert!(asm.feed(&pack_mode(&m, 0, 0)).is_none());
        let rgb = vec![0x55u8; 768 * 2];
        let mut seq = 0u16;
        for frame in 0..3u16 {
            for line in 0..24u16 {
                seq += 1;
                asm.feed(&pack_line(frame, seq, line, 0, PIXFMT_RGB555, 1, 0, &rgb));
            }
        }
        // 入力を切り替えた: 解像度は新しいが、伝送形式はまだ RGB555 の MODE
        let mut c = m.clone();
        c.hactive = 1820;
        c.htotal = 1820;
        c.dotclk_hz = 28_636_364;
        assert!(asm.feed(&pack_mode(&c, 0, 0)).is_none());
        // 伝送形式が CVBS8 に変わってラインが届く(MODE はまだ来ない)
        for frame in 3..9u16 {
            for line in 0..24u16 {
                seq += 1;
                let px: Vec<u8> = composite_yc8(c.dotclk_hz, frame, line)
                    .chunks_exact(2).map(|p| p[0]).collect();
                asm.feed(&pack_line(frame, seq, line, 0, PIXFMT_CVBS8, 1, 0, &px));
            }
        }
        let locked = asm.ntsc_info.as_ref().map_or(0, |i| i.lines_locked);
        assert!(locked > 0, "復調していない(白黒のまま)");
    }

    /// 逆向き(コンポジット → RGB)。解像度が同じまま形式だけ変わっても、
    /// RGB のフレームを古い生サンプルの復調で上書きしない
    #[test]
    fn rgb_after_composite_is_not_overwritten_by_decode() {
        use crate::protocol::{PIXFMT_CVBS8, PIXFMT_RGB555};
        let mut asm = FrameAssembler::new();
        let mut c = test_mode();
        c.pixfmt = PIXFMT_CVBS8;
        c.hactive = 1820;
        c.htotal = 1820;
        c.vactive = 24;
        c.dotclk_hz = 28_636_364;
        assert!(asm.feed(&pack_mode(&c, 0, 0)).is_none());
        let mut seq = 0u16;
        for frame in 0..4u16 {
            for line in 0..24u16 {
                seq += 1;
                let px: Vec<u8> = composite_yc8(c.dotclk_hz, frame, line)
                    .chunks_exact(2).map(|p| p[0]).collect();
                asm.feed(&pack_line(frame, seq, line, 0, PIXFMT_CVBS8, 1, 0, &px));
            }
        }
        assert!(asm.ntsc_info.as_ref().is_some_and(|i| i.lines_locked > 0));
        let red = rgb555(248, 0, 0);
        let rgb: Vec<u8> = (0..1820).flat_map(|_| red).collect();
        let mut last = None;
        for frame in 4..7u16 {
            for line in 0..24u16 {
                seq += 1;
                if let Some(f) = asm.feed(&pack_line(frame, seq, line, 0, PIXFMT_RGB555, 1, 0, &rgb)) {
                    last = Some(f);
                }
            }
        }
        let f = last.expect("フレームが完成しない");
        let o = (10 * 1820 + 900) * 4;
        // RGB555 の 31 は 8bit に広げると 255
        assert_eq!(&f.rgba[o..o + 3], &[255, 0, 0], "RGB の絵が復調で上書きされた");
    }
}


#[test]
fn dot4_uses_absolute_phase_and_stays_inside_rows() {
    let source: Vec<u8> = (0..24).flat_map(|x| [x, x+1, x+2, 255]).collect();
    for phase in 0..=4 {
        let mut pixels = source.clone();
        if let Some(grid) = crate::dots::Grid::manual(phase) { grid.restore(&mut pixels, 12, None); }
        for (i, px) in pixels.chunks_exact(4).enumerate() {
            let x = i % 12;
            let start = ((phase + 2) % 4) as usize;
            let sample = if phase == 0 || x < start || (x-start)/4*4+start+4 > 12 {
                i
            } else { i-x+start+(x-start)/4*4+1 };
            assert_eq!(px, &source[sample*4..sample*4+4]);
        }
    }
}

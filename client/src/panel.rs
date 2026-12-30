//! 操作パネル: ホーム + 詳細の2階層。
//!
//! ★**基準は「パネルを開いた理由の大半がホームだけで済むこと」。** 入力を
//!   切り替える、音量を変える、スキャンし直す、の3つがそれに当たる。管面や
//!   同期の調整は「映像を見ながら細かく合わせる」もので、ホームに並べると
//!   縦に長くなって常用の操作が埋もれる(以前のパネルがそうだった: 入力・
//!   LED・Mode・Stats・Audio・Tune・管面が1本の縦スクロールに並び、
//!   調査用の数値は「詳細」チェックで出し入れしていた)。
//!
//! ★**カテゴリの行には、いまの設定の要約を出す。** 開かなくても状態が分かる
//!   (「表示 · 4:3 · H幅 0.70 · ニアレスト」)。開くのは変えたいときだけ。
//!
//! ★**状態カードはどのページでも出す。** 詳細を開いていても、どのボードの
//!   何が映っているかが見えていないと、調整の結果が読めない。
//!
//! 中身(各ページの部品)は main.rs の `*_ui` と、ここへ移した旧パネルの
//! ブロックをそのまま使う。並べ方だけをここで決める。

use super::*;

/// パネルのページ
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Page {
    #[default]
    Home,
    Video,
    /// 機種の管理(自分用の機種の保存・一覧・書き出し)
    Machine,
    Audio,
    /// 通信: 伝送形式・間引き・ビットレート(ネットワークの負荷を見て下げる所)
    Net,
    Board,
    Output,
    Sync,
    Diag,
}

impl Page {
    /// 起動時に開くページ(環境変数 RCX_PAGE)。マニュアルのスクリーンショットを
    /// クリックなしで撮るためのもの(RCX_DEMO と同じ用途)。名前は英小文字:
    /// home / video / machine / audio / net / board / output / sync / diag
    pub fn from_env() -> Page {
        match std::env::var("RCX_PAGE").as_deref() {
            Ok("video") => Page::Video,
            Ok("machine") => Page::Machine,
            Ok("audio") => Page::Audio,
            Ok("net") => Page::Net,
            Ok("board") => Page::Board,
            Ok("output") => Page::Output,
            Ok("sync") => Page::Sync,
            Ok("diag") => Page::Diag,
            _ => Page::Home,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Page::Home => "ホーム",
            Page::Video => "映像",
            Page::Machine => "機種",
            Page::Audio => "音声",
            Page::Net => "通信",
            Page::Board => "ボード",
            Page::Output => "出力・連携",
            Page::Sync => "同期の調整",
            Page::Diag => "診断",
        }
    }

    /// 調子が悪いときにだけ触るページ(見出しに「上級」を付ける)
    fn advanced(self) -> bool {
        self == Page::Sync
    }
}

// 案(docs のモック)の配色。theme.rs の基調色から作ってある
const GROUP_BG: egui::Color32 = egui::Color32::from_rgb(0x12, 0x19, 0x1B);
const GROUP_EDGE: egui::Color32 = egui::Color32::from_rgb(0x1F, 0x29, 0x2B);
const TILE_BG: egui::Color32 = egui::Color32::from_rgb(0x18, 0x20, 0x23);
const TILE_EDGE: egui::Color32 = egui::Color32::from_rgb(0x2B, 0x37, 0x39);
const TILE_HOVER: egui::Color32 = egui::Color32::from_rgb(0x3E, 0x52, 0x54);
const INK: egui::Color32 = egui::Color32::from_rgb(0xE3, 0xEB, 0xEA);
pub(crate) const MUTED: egui::Color32 = egui::Color32::from_rgb(0x8A, 0x9A, 0x99);
const LABEL: egui::Color32 = egui::Color32::from_rgb(0x7F, 0x90, 0x8F);
const RULE: egui::Color32 = egui::Color32::from_rgb(0x1D, 0x26, 0x28);

/// 小見出し(「入力」「音量」)。区切りは字の大きさと色だけ。帯は使わない
fn label(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(text).size(11.0).color(LABEL));
}

/// まとまり1つを角丸の面で囲む
fn group<R>(ui: &mut egui::Ui, title: &str,
            add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    ui.scope(|ui| {
        egui::Frame::new()
            .fill(GROUP_BG)
            .stroke(egui::Stroke::new(1.0, GROUP_EDGE))
            .corner_radius(7.0)
            .inner_margin(egui::Margin { left: 10, right: 10, top: 8, bottom: 8 })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !title.is_empty() {
                    ui.label(egui::RichText::new(title).size(11.5).color(egui::Color32::from_rgb(0x9F, 0xB0, 0xAF)));
                    ui.add_space(2.0);
                }
                add(ui)
            })
            .inner
    })
}

/// 案の `.qbtn`。`on` は押し込まれている(ベゼル表示中など)
pub(crate) fn tile_button(ui: &mut egui::Ui, w: f32, text: &str, on: bool, enabled: bool) -> egui::Response {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, r) = ui.allocate_exact_size(egui::vec2(w, 30.0), sense);
    if ui.is_rect_visible(rect) {
        let edge = if on { theme::ACCENT } else if r.hovered() && enabled { TILE_HOVER } else { TILE_EDGE };
        let ink = if !enabled { MUTED.gamma_multiply(0.6) } else if on { theme::ACCENT } else { INK };
        ui.painter().rect(rect, 6.0, TILE_BG, egui::Stroke::new(1.0, edge), egui::StrokeKind::Inside);
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text,
                          egui::FontId::proportional(12.5), ink);
    }
    if enabled { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r }
}

/// 機種の選択肢1つ(案の `.seg`)。`note` は右肩に小さく琥珀で添える注記(未検証)。
///
/// ★**選んでいないものもボタンに見せる。** egui の `selectable` は未選択だと地も枠も
///   無い素の文字になり、押せるものに見えなかった。暗い地と枠を必ず描く
pub(crate) fn seg_button(ui: &mut egui::Ui, text: &str, note: &str, on: bool) -> egui::Response {
    let font = egui::FontId::proportional(12.5);
    let note_font = egui::FontId::proportional(9.5);
    let ink = if on { theme::ACCENT } else { egui::Color32::from_rgb(0xBF, 0xCA, 0xCA) };
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font.clone(), ink));
    let gn = (!note.is_empty())
        .then(|| ui.fonts_mut(|f| f.layout_no_wrap(note.to_string(), note_font.clone(), theme::AMBER)));
    let pad = egui::vec2(9.0, 5.0);
    let nw = gn.as_ref().map_or(0.0, |n| n.size().x + 3.0);
    let size = egui::vec2(g.size().x + nw + 2.0 * pad.x, g.size().y + 2.0 * pad.y);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let (fill, edge) = if on {
            (theme::ACCENT_BG, theme::ACCENT)
        } else if r.hovered() {
            (egui::Color32::from_rgb(0x15, 0x1C, 0x1E), TILE_HOVER)
        } else {
            (egui::Color32::from_rgb(0x15, 0x1C, 0x1E), TILE_EDGE)
        };
        let p = ui.painter();
        p.rect(rect, 5.0, fill, egui::Stroke::new(1.0, edge), egui::StrokeKind::Inside);
        let tl = rect.min + pad;
        p.galley(tl, g, ink);
        if let Some(n) = gn {
            p.galley(egui::pos2(rect.max.x - pad.x - n.size().x, rect.min.y + pad.y - 2.0), n, theme::AMBER);
        }
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 帯域の札1枚の大きさ
/// ★**幅は周波数の行(`31.47kHz / 59.94Hz`)が切れない所まで詰めてある。** 札4枚と
///   並べると、40pt では「Hz」が切れた
const BAND_LED: egui::Vec2 = egui::vec2(36.0, 20.0);
/// 帯域の札の並び。上段 15/24/31kHz、下段 35/50kHz(右寄せ)。
///
/// ★**2段にしてある。** SVGA の 35kHz を足したら1段5枚ではパネル幅(360pt)に
///   収まらず、左の解像度・周波数の行が切れる。2段なら3枚分の幅で済む
const BAND_ROWS: [&[u32]; 2] = [&[15, 24, 31], &[35, 50]];
/// 1段に並ぶ札の最大枚数(幅の計算用)
const BAND_COLS: usize = 3;

/// マルチスキャンモニタの周波数インジケータの札1枚。いま同期している帯域が点灯する。
///
/// ★**旧パネルの「Mode」欄と同じ見た目にする。** 状態カードへ移したとき、地の色を
///   薄く変えるだけの小さな札にしたら、どれが点いているか読み取れなくなった。
///   点灯はアクセントの塗りに黒文字、消灯は暗い地に枠(何段あるかは見える)
fn band_led(ui: &mut egui::Ui, khz: u32, on: bool) {
    let (rect, _) = ui.allocate_exact_size(BAND_LED, egui::Sense::hover());
    let p = ui.painter();
    let (fill, text) = if on {
        (theme::ACCENT, egui::Color32::BLACK)
    } else {
        (egui::Color32::from_rgb(38, 40, 44), egui::Color32::from_gray(110))
    };
    p.rect_filled(rect, 3.0, fill);
    p.rect_stroke(rect, 3.0, egui::Stroke::new(1.0, egui::Color32::from_gray(70)),
                  egui::StrokeKind::Inside);
    p.text(rect.center(), egui::Align2::CENTER_CENTER, format!("{khz}kHz"),
           egui::FontId::monospace(11.0), text);
}

/// ジャンボフレームが届かなかったときの、MTU の変え方の案内(Windows は「直す」がある)
#[cfg(target_os = "macos")]
const MTU_HINT: &str =
    "Mac は「システム設定 › ネットワーク › Ethernet › 詳細… › ハードウェア」で\n\
     「構成」を「手動」にし、MTU を「ジャンボ(9000)」にします";
#[cfg(target_os = "linux")]
const MTU_HINT: &str =
    "Linux は `sudo ip link set dev <NIC 名> mtu 9000` で MTU を 9000 にします\n\
     (再起動で元に戻ります。残すにはネットワークの設定で MTU を 9000 に)";
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const MTU_HINT: &str = "この PC の NIC の MTU を 9000 にしてください";

impl Session {
    /// パネルの中身すべて。スクロール領域の中から呼ばれる
    /// パネル全体。上(ナビゲーション・状態・警告)と下(キーの案内)は固定し、
    /// 間のページ本体だけをスクロールする。
    ///
    /// ★**ナビゲーションと状態は流さない。** 1本のスクロールに全部入れていた
    ///   ときは、下へ送ると「‹ ホーム」も状態カードも画面の外へ出て、戻る手段と
    ///   「いま何が映っているか」が同時に消えた
    pub(crate) fn panel_ui(&mut self, ui: &mut egui::Ui) {
        // Esc でホームへ戻る(入力欄に打っている最中は欄の方に渡す)
        if self.page != Page::Home
            && !self.tail_trial.open
            && self.gain_sweep.pending_exit.is_none()
            && ui.memory(|m| m.focused().is_none())
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.page = Page::Home;
        }
        self.panel_head(ui);
        self.status_card(ui);
        self.meter_row(ui);
        #[cfg(any(target_os = "macos", windows))]
        self.recording_row(ui);
        self.banners(ui);
        ui.add_space(6.0);
        let foot_h = if MOBILE { 0.0 } else { 22.0 };
        // ページごとにスクロール位置を持つ(開いたページは上から始まる)
        egui::ScrollArea::vertical()
            .id_salt(("panel_page", self.page))
            .auto_shrink([false, false])
            .max_height((ui.available_height() - foot_h).max(0.0))
            .show(ui, |ui| {
                match self.page {
                    Page::Home => self.home_page(ui),
                    Page::Video => self.video_page(ui),
                    Page::Machine => self.machine_page(ui),
                    Page::Audio => self.audio_page(ui),
                    Page::Net => self.net_page(ui),
                    Page::Board => self.board_page(ui),
                    Page::Output => self.output_page(ui),
                    Page::Sync => self.sync_page(ui),
                    Page::Diag => self.diag_page(ui),
                }
                ui.add_space(8.0);
            });
        if !MOBILE {
            self.panel_foot(ui);
        }
    }

    fn panel_foot(&mut self, ui: &mut egui::Ui) {
        let r = ui.available_rect_before_wrap();
        ui.painter().hline(r.x_range(), r.top(), egui::Stroke::new(1.0, RULE));
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            let keys = if self.page == Page::Home {
                "Tab: パネル  S: スキャン  B: ベゼル"
            } else {
                "Esc: ホームへ戻る"
            };
            ui.label(egui::RichText::new(keys).size(10.5).color(LABEL));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(env!("CARGO_PKG_VERSION")).size(10.5).color(LABEL));
            });
        });
    }

    fn panel_head(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.page == Page::Home {
                ui.label(egui::RichText::new("RetroCastX").size(17.0).color(theme::ACCENT));
            } else {
                let back = ui.add(egui::Button::new(
                    egui::RichText::new("‹ ホーム").size(14.0).color(theme::ACCENT)).frame(false));
                if back.clicked() {
                    self.page = Page::Home;
                }
                ui.label(egui::RichText::new(self.page.title()).size(15.0).color(INK));
                if self.page.advanced() {
                    ui.label(egui::RichText::new("上級").size(10.0).color(theme::AMBER));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Tab キーの無いモバイル向けの出口。パネルが全幅だと映像が
                // 見えずタップできないので、いちばん上に置く
                let (text, tip) = if MOBILE {
                    ("映像に戻る", "操作パネルを隠して映像だけにします。\n映像をタップすると戻ります")
                } else {
                    ("隠す Tab", "操作パネルを隠して映像だけにします。\nTab キーで戻せます")
                };
                if ui.button(text).on_hover_text(tip).clicked() {
                    self.show_panel = false;
                    self.mark_settings_dirty();
                }
                // モバイルの「切断」(ボード一覧へ戻る)はパネルではなく映像の左上に置く
                // (main.rs の mobile_video_buttons)。ここにあると「‹ ホーム」と並び、
                // 押し間違えやすかった
            });
        });
        ui.add_space(4.0);
    }

    /// いま掴んでいるボードの名前と IP
    fn board_name_addr(&self) -> Option<(String, String)> {
        let mac = self.claimed()?;
        let boards = self.shared.boards.lock().unwrap();
        let b = boards.values().find(|b| b.mac == mac)?;
        Some((b.name.clone(), b.addr.to_string()))
    }

    /// 状態カードの下: ステレオのレベルメーター(meter.rs)とミュート。
    /// どのページでも出す(音の様子と消音は、どの調整の最中でも見たい・触りたい)
    fn meter_row(&mut self, ui: &mut egui::Ui) {
        let astats = self.shared.audio.lock().unwrap().clone();
        let mute0 = self.audio_muted;
        ui.add_space(4.0);
        let row = egui::vec2(ui.available_width(), 30.0);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if tile_button(ui, 64.0, "ミュート", self.audio_muted, true)
                .on_hover_text("音量の値は保ったまま消音します")
                .clicked()
            {
                self.audio_muted = !self.audio_muted;
            }
            ui.add_space(6.0);
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), 24.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| self.level_meter.show(ui, astats.as_deref()));
        });
        if self.audio_muted != mute0 {
            self.mark_settings_dirty();
            self.apply_gain();
        }
    }

    /// 「どのボードの何が映っているか」。押すと診断へ
    fn status_card(&mut self, ui: &mut egui::Ui) {
        let mode = self.shared.mode.lock().unwrap().clone();
        let fps = self.shared.stats.lock().unwrap().fps;
        let board = self.board_name_addr();
        let (dot, who) = match (&board, &mode) {
            (Some((n, _)), Some(_)) => (theme::OK, n.clone()),
            (Some((n, _)), None) => (theme::AMBER, n.clone()),
            (None, _) => (egui::Color32::from_gray(90), "ボード未接続".to_string()),
        };
        // ★**解像度と周波数は2行に分ける。** 1行にすると、帯域の札と並べたときに
        //   パネル幅(360pt)に収まらず、末尾の fV が切れた(「60.0…」)
        let (line2, line3) = match &mode {
            Some(m) => {
                // 絵の有効画素。MODE の hactive×vactive は枠の大きさ(2048×…)なので
                // 出さない(`shown_size`)。まだ測れていなければ「測定中」
                let size = self.shown_size_label().unwrap_or_else(|| "測定中".to_string());
                (size,
                 Some(format!("{:.2}kHz / {:.2}Hz",
                              m.hfreq_mhz_x1000 as f64 / 1e6, m.vfreq_mhz_x1000 as f64 / 1e3)))
            }
            None if board.is_some() => ("信号を待っています".to_string(), None),
            None => ("LAN にボードが見つかるのを待っています".to_string(), None),
        };
        let r = egui::Frame::new()
            .fill(egui::Color32::from_rgb(0x0B, 0x0F, 0x10))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(0x22, 0x2C, 0x2E)))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 14.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.0, dot);
                    ui.label(egui::RichText::new(who).size(14.0).color(INK));
                    if mode.is_some() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(egui::RichText::new(format!("{fps:.1} fps")).monospace().color(MUTED));
                        });
                    }
                });
                // 解像度・周波数の2行と、その右に帯域の札(2行の高さの中央)
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    // ★**札の枚数から幅を出す。** 札を4枚にしたとき3枚分のままにしていたので、
                    //   1枚分(約40pt)がはみ出してパネルが左へ広がり、パネルを避けて寄せた
                    //   映像に重なった(寄せる量は 360pt の幅で計算している)
                    let n = BAND_COLS as f32;
                    let leds_w = n * BAND_LED.x + (n - 1.0) * 4.0;
                    let left_w = (ui.available_width() - leds_w - 8.0).max(60.0);
                    ui.allocate_ui_with_layout(egui::vec2(left_w, 0.0),
                                               egui::Layout::top_down(egui::Align::Min), |ui| {
                        let ink = egui::Color32::from_rgb(0xB8, 0xC4, 0xC3);
                        // 「1140×486i (512ドットモード)」は 12pt だと入り切らないことがある。
                        // 末尾が「…」になるより、入る大きさまで縮める
                        let full = ui.fonts_mut(|f| f.layout_no_wrap(line2.clone(),
                            egui::FontId::monospace(12.0), ink)).size().x;
                        let size = (12.0 * (left_w - 1.0) / full.max(1.0)).clamp(9.0, 12.0);
                        ui.add(egui::Label::new(egui::RichText::new(line2).monospace().size(size)
                            .color(ink)).truncate());
                        if let Some(l3) = line3 {
                            ui.add(egui::Label::new(egui::RichText::new(l3).monospace().size(12.0)
                                .color(ink)).truncate());
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // 切り替わりの最中はどれも点けない(途中の帯域を見せない)
                        let lit = (!self.mode_switch.blanking()).then_some(self.band_khz);
                        // ★**幅を札の分に固定した箱に入れる。** ui.vertical だと残りの幅
                        //   いっぱいに広がり、札がその左端に寄って右に隙間が空いた
                        ui.allocate_ui_with_layout(
                            egui::vec2(leds_w, BAND_LED.y * 2.0 + 4.0),
                            egui::Layout::top_down(egui::Align::Max), |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            for row in BAND_ROWS {
                                // 段ごとに右寄せ(下段の 50kHz が上段の 31kHz の下に来る)
                                ui.allocate_ui_with_layout(
                                    egui::vec2(leds_w, BAND_LED.y),
                                    egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        for &b in row.iter().rev() {
                                            band_led(ui, b, lit == Some(b));
                                        }
                                    });
                            }
                        });
                    });
                });
            })
            .response;
        // 診断を開いているときは押しても何も起きないので、押せる見た目にしない
        if self.page == Page::Diag {
            return;
        }
        let r = ui.interact(r.rect, ui.id().with("status_card"), egui::Sense::click())
            .on_hover_text("診断を開く");
        if r.clicked() {
            self.page = Page::Diag;
        }
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    /// 気づかないと困ること。どのページにも出す
    fn banners(&mut self, ui: &mut egui::Ui) {
        let banner = |ui: &mut egui::Ui, text: &str, action: Option<&str>| -> bool {
            let mut hit = false;
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(theme::AMBER.gamma_multiply(0.12))
                .stroke(egui::Stroke::new(1.0, theme::AMBER.gamma_multiply(0.45)))
                .corner_radius(6.0)
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let w = ui.available_width() - if action.is_some() { 52.0 } else { 0.0 };
                        // ★**折り返しを明示する。** 横並びの中のラベルは既定で折り返さず、
                        //   長い文(自動の間引きの警告)がパネルの幅を押し広げていた
                        ui.allocate_ui_with_layout(
                            egui::vec2(w, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_max_width(w);
                                ui.add(egui::Label::new(egui::RichText::new(text).size(12.5)
                                    .color(egui::Color32::from_rgb(0xF6, 0xB8, 0x8E))).wrap());
                            },
                        );
                        if let Some(a) = action {
                            hit = ui.button(a).clicked();
                        }
                    });
                });
            hit
        };
        if let Some(err) = self.rx_error.clone() {
            banner(ui, &err, None);
        }
        // ★**送れていないことを明示する。** 「何も映らない」だけだと
        //   受信側の問題と区別できず、原因の切り分けに時間がかかる。
        if let Some(err) = self.shared.net_error.lock().unwrap().clone() {
            banner(ui, &err, None);
        }
        // ★自動では戻さないので、落としていることは常に見えるようにする
        if let Some(why) = self.auto_skipped {
            let text = format!("自動で間引き中 {}。{}", self.frame_skip_label(), why.text());
            if banner(ui, &text, Some("戻す")) {
                self.auto_skipped = None;
                self.tune_frame_skip = 0;
                self.send_cfg(protocol::CFG_KEY_FRAME_SKIP, self.frame_skip_cfg());
            }
        }
    }

    // ---------------------------------------------------------------- ホーム

    fn home_page(&mut self, ui: &mut egui::Ui) {
        label(ui, "入力");
        self.source_ui(ui);

        label(ui, "音量");
        self.volume_home(ui);

        ui.add_space(8.0);
        self.quick_buttons(ui);

        ui.add_space(8.0);
        // ★**並びには理由がある。** 入れ替えるときはこの筋を崩さないこと。
        //   - 機種: すぐ上の「入力」で選んだ機種の続きなので、その直下
        //   - 通信: その機種の映像をどう送るか(伝送形式・間引き)。機種と組で決まる
        //   - 映像・音声: 隣り合わせ。合えば滅多に開かないので通信より下
        //   - ボード・出力・連携: 機材や外とのつなぎ
        //   - 同期の調整(上級)・診断: 調子が悪いときだけ。いちばん下
        let mut cats: Vec<(Page, String)> = vec![
            (Page::Machine, self.machine_summary()),
            (Page::Net, self.net_summary()),
            (Page::Video, self.video_summary()),
            (Page::Audio, self.audio_summary()),
            (Page::Board, self.board_summary()),
        ];
        // 配信用の別窓・低遅延全画面・MimicX はデスクトップにしか無い
        if !MOBILE {
            cats.push((Page::Output, self.output_summary()));
        }
        cats.push((Page::Sync, format!("PLL {} · 位相 {}", self.tune_pll_divide, self.tune_phase)));
        cats.push((Page::Diag, self.diag_summary()));
        let rule = |ui: &mut egui::Ui| {
            let r = ui.available_rect_before_wrap();
            ui.painter().hline(r.x_range(), r.top(), egui::Stroke::new(1.0, RULE));
        };
        rule(ui);
        for (page, sum) in cats {
            if self.category_row(ui, page, &sum) {
                self.page = page;
            }
            rule(ui);
        }
    }

    /// カテゴリの行。題・要約・› を1つの押せる行にする
    fn category_row(&mut self, ui: &mut egui::Ui, page: Page, sum: &str) -> bool {
        let w = ui.available_width();
        let (rect, r) = ui.allocate_exact_size(egui::vec2(w, 44.0), egui::Sense::click());
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            if r.hovered() {
                p.rect_filled(rect, 0.0, theme::ACCENT.gamma_multiply(0.05));
            }
            let x = rect.left() + 2.0;
            p.text(egui::pos2(x, rect.top() + 13.0), egui::Align2::LEFT_CENTER, page.title(),
                   egui::FontId::proportional(13.5), INK);
            if page.advanced() {
                let tw = ui.fonts_mut(|f| f.layout_no_wrap(page.title().into(),
                    egui::FontId::proportional(13.5), INK).size().x);
                p.text(egui::pos2(x + tw + 6.0, rect.top() + 13.0), egui::Align2::LEFT_CENTER,
                       "上級", egui::FontId::proportional(10.0), theme::AMBER);
            }
            // 要約は1行に収める(パネルの幅で切る)
            let galley = ui.fonts_mut(|f| {
                let mut job = egui::text::LayoutJob::simple_singleline(
                    sum.to_string(), egui::FontId::monospace(11.0), MUTED);
                job.wrap = egui::text::TextWrapping::truncate_at_width(w - 26.0);
                f.layout_job(job)
            });
            p.galley(egui::pos2(x, rect.top() + 24.0), galley, MUTED);
            p.text(egui::pos2(rect.right() - 6.0, rect.center().y), egui::Align2::RIGHT_CENTER, "›",
                   egui::FontId::proportional(17.0), egui::Color32::from_rgb(0x5F, 0x70, 0x72));
        }
        r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
    }

    /// 音量を幅いっぱいに
    ///
    /// ミュートはここではなく状態カードの下(`meter_row`、レベルメーターの隣)にある
    fn volume_home(&mut self, ui: &mut egui::Ui) {
        let vol0 = self.audio_volume;
        let row = egui::vec2(ui.available_width(), 30.0);
        ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let num_w = 40.0;
            ui.spacing_mut().slider_width =
                (ui.available_width() - num_w - ui.spacing().item_spacing.x).max(60.0);
            ui.add(egui::Slider::new(&mut self.audio_volume, 0.0..=1.5).show_value(false));
            ui.add_sized([num_w, 20.0], egui::Label::new(
                egui::RichText::new(format!("{:.0}", self.audio_volume * 100.0)).monospace()));
        });
        if self.audio_volume != vol0 {
            self.mark_settings_dirty();
        }
        self.apply_gain();
    }

    /// 簡易スキャン・ベゼル・低遅延全画面(モバイルは「画に合わせる」)
    fn quick_buttons(&mut self, ui: &mut egui::Ui) {
        let gap = ui.spacing().item_spacing.x;
        let w = ((ui.available_width() - 2.0 * gap) / 3.0).max(60.0);
        ui.horizontal(|ui| {
            // スキャン。モードが変わるたびに押すもの(S キーでも)。終わってから
            // 10 秒は「追加スキャン」(候補を全部測る)になる
            if self.auto.is_some() {
                if tile_button(ui, w, "スキャン中… 中止", true, true).clicked() {
                    self.cancel_scan();
                }
            } else {
                let n = self.scan_candidates().len();
                let more = self.thorough_armed();
                let label = if more { "追加スキャン" } else { "スキャン" };
                let r = tile_button(ui, w, label, false, n > 0).on_hover_text(if n > 0 && more {
                    format!("さっきの結果が気に入らなければ、候補 {n} 点を全部測り、\n\
                             位相も細かく詰め直します。S キーでも実行できます")
                } else if n > 0 {
                    format!("候補 {n} 点を大きい方から測り、1ドット=1サンプルになる点で\n\
                             止めて位相を合わせます。S キーでも実行できます。\n\
                             終わってから 10 秒以内に押すと追加スキャン(全部測る)")
                } else {
                    "この fH を説明できる候補がありません\n\
                     (MODE未受信か、機種に無いドットクロック)".to_string()
                });
                if r.clicked() {
                    self.auto_start_quick();
                }
            }
            // ベゼル。枠を選んでいなければ「映像」ページで選ぶよう促す
            let has_bezel = !self.bezel.is_empty();
            let r = tile_button(ui, w, "ベゼル", has_bezel && !self.bezel_off, true)
                .on_hover_text(if has_bezel {
                    "筐体の枠を出し入れします (B キー)"
                } else {
                    "枠をまだ選んでいません。押すと「映像」で選べます"
                });
            if r.clicked() {
                if has_bezel {
                    self.bezel_off = !self.bezel_off;
                    self.mark_settings_dirty();
                } else {
                    self.page = Page::Video;
                }
            }
            if MOBILE {
                self.fit_buttons(ui, Some((w - gap) / 2.0));
            } else {
                let r = tile_button(ui, w, "低遅延全画面", false, self.only_window);
                let r = if self.only_window {
                    r.on_hover_text("映像だけを全画面に出し、遅延を最小にする(画面中央で約1フレーム)。\n\
                                     ESC でこのウィンドウに戻る。vsync は「出力・連携」で")
                } else {
                    r.on_hover_text("Viewer のウィンドウが複数開いているので使えません。\n\
                                     1枚にすると押せます(低遅延全画面は全部の窓を閉じて\n\
                                     起動し直すため)")
                };
                if r.clicked() {
                    self.want_lowlat_fs = true;
                }
            }
        });
        // スキャンの進み具合と直前の結果。押した場所の近くに出ないと見落とす
        if let Some(a) = self.auto.as_ref() {
            ui.label(egui::RichText::new(a.note.clone()).monospace().size(11.0).color(MUTED));
        } else if let Some(d) = self.auto_done.clone() {
            ui.label(egui::RichText::new(d).size(11.0).color(MUTED));
        }
    }

    // ---------------------------------------------------------------- 要約

    /// ホームの「映像」の行の要約。管面・形・仕上げ(伝送形式は「通信」の要約に出す)
    fn video_summary(&self) -> String {
        let a = self.tube_aspect;
        let aspect = if a <= 0.0 { "そのまま" }
            else if (a - 4.0 / 3.0).abs() < 0.01 { "4:3" }
            else if (a - 1.0).abs() < 0.01 { "1:1" }
            else if (a - 16.0 / 9.0).abs() < 0.01 { "16:9" }
            else { "任意" };
        let filter = ["ニアレスト", "バイリニア", "sharp-bilinear"][self.filter.min(2) as usize];
        let mut s = format!("{aspect} · H幅 {:.2} · {filter}", self.mon[0]);
        if self.rotate != 0 {
            s.push_str(&format!(" · {}°", self.rotate * 90));
        }
        if !self.bezel.is_empty() && !self.bezel_off {
            s.push_str(" · 枠");
        }
        let dots = self.dot_settings(self.dot_pll());
        if dots.mode == crate::dots::Mode::Auto {
            s.push_str(" · ドット自動復元");
        } else if dots.mode != crate::dots::Mode::Off {
            s.push_str(&format!(" · {}倍復元 位置{}", dots.mode.stride(), dots.phase));
        } else if dots.native_enabled && (dots.inverse > 0 || dots.native_right > 0) {
            s.push_str(&format!(" · にじみ軽減 左{:.3} 右{:.3}", dots.inverse as f32 / 1000.0, dots.native_right as f32/1000.));
        }
        s
    }

    fn audio_summary(&self) -> String {
        let mut s = Self::audio_mask_names(self.audio_mask);
        s.push_str(&format!(" · {}ms", self.audio_buffer_ms));
        s
    }

    fn board_summary(&self) -> String {
        let led = if self.led_control { "LED Viewer" } else { "LED ボード既定" };
        match self.board_name_addr() {
            Some((n, a)) => format!("{n} · {a} · {led}"),
            None => format!("未接続 · {led}"),
        }
    }

    fn output_summary(&self) -> String {
        #[cfg(any(target_os = "macos", windows))]
        let rec = format!("録画 {:.0}x{:.0} · ", self.record_size[0], self.record_size[1]);
        #[cfg(not(any(target_os = "macos", windows)))]
        let rec = "";
        format!("{rec}配信窓 {} · {}",
                if self.clean_open { "オン" } else { "オフ" },
                if self.fs_vrr { "可変リフレッシュ同期" }
                else if self.fs_vsync { "vsync あり" } else { "vsync なし" })
    }

    fn diag_summary(&self) -> String {
        let s = self.shared.stats.lock().unwrap().clone();
        format!("受信 {:.1}fps · {:.0}Mbps · lost {}", s.fps, s.mbps, s.lost_packets)
    }

    // ---------------------------------------------------------------- 詳細


    // ---------------------------------------------------------------- 機種

    /// ホームの「機種」の行の要約
    fn machine_summary(&self) -> String {
        let name = self.profile_label(&self.source_profile);
        let kind = if self.current_user_machine().is_some() { "自分用" } else { "組み込み" };
        match self.mode_rows().into_iter().find(|r| r.current) {
            Some(r) => format!("{name} · {kind} · {} {}", Self::mode_key_label(r.mon_key), r.state.text()),
            None => format!("{name} · {kind}"),
        }
    }

    /// 機種のページ。上から「いまのモード」「画面モード一覧」「この機種」
    pub(crate) fn machine_page(&mut self, ui: &mut egui::Ui) {
        let user = self.current_user_machine();
        // どの機種のページかを一番上に出す
        ui.label(egui::RichText::new(self.profile_label(&self.source_profile)).size(16.0).color(INK));
        ui.label(egui::RichText::new(format!(
            "{} · 入力{} {}", if user.is_some() { "自分用" } else { "組み込み" },
            self.input_port.number(), self.input_port.jack())).size(11.0).color(MUTED));
        ui.add_space(6.0);
        let rows = self.mode_rows();
        group(ui, "いまのモード", |ui| self.machine_now_ui(ui, &rows, user.is_some()));
        ui.add_space(6.0);
        group(ui, "画面モード", |ui| self.machine_modes_ui(ui, &rows, user.is_some()));
        ui.add_space(6.0);
        group(ui, "この機種", |ui| self.machine_actions_ui(ui, user.as_ref()));
    }

    /// いま映っているモードと、その状態。操作はここに置く
    fn machine_now_ui(&mut self, ui: &mut egui::Ui, rows: &[ModeRow], is_user: bool) {
        let Some(r) = rows.iter().find(|r| r.current) else {
            ui.label(egui::RichText::new("信号を待っています").size(12.5).color(MUTED));
            return;
        };
        ui.label(egui::RichText::new(Self::mode_key_label(r.mon_key)).size(15.0).color(INK));
        if !r.names.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(r.names.join(" / ")).size(11.5).color(MUTED)).wrap());
        } else {
            ui.label(egui::RichText::new("一覧に無いモード").size(11.5).color(MUTED));
        }
        ui.add(egui::Label::new(egui::RichText::new(format!("● {}", r.state.text()))
            .size(11.5).color(r.state.color())).wrap());
        ui.add_space(4.0);
        if r.state == RowState::Default {
            ui.add(egui::Label::new(egui::RichText::new(
                "「映像」の管面のつまみや「同期の調整」で合わせると、このモードはカスタムになります")
                .size(11.0).color(MUTED)).wrap());
            return;
        }
        let w = ui.available_width();
        if is_user {
            let r2 = ui.add(egui::Button::new(
                    egui::RichText::new("この機種に保存").color(egui::Color32::BLACK))
                .fill(theme::ACCENT).min_size(egui::vec2(w, 30.0)));
            if r2.on_hover_text("合わせた値をこの機種のファイルに書き、このモードの既定にします")
                .clicked()
            {
                self.save_mode_to_user_machine(r.mon_key, r.pll_key);
            }
        }
        if ui.add(egui::Button::new("既定に戻す").min_size(egui::vec2(w, 26.0)))
            .on_hover_text(r.state.reset_hint()).clicked()
        {
            self.reset_mode(r.mon_key, r.pll_key);
        }
    }

    /// 画面モードの一覧。行ごとに「既定 / カスタム」と、カスタムなら「既定に戻す」
    fn machine_modes_ui(&mut self, ui: &mut egui::Ui, rows: &[ModeRow], is_user: bool) {
        if rows.is_empty() {
            ui.label(egui::RichText::new("この機種の画面モードはまだ分かっていません").size(11.5).color(MUTED));
            return;
        }
        let mut shown_unknown = false;
        for r in rows {
            if !r.known && !shown_unknown {
                shown_unknown = true;
                ui.add_space(4.0);
                ui.label(egui::RichText::new("一覧に無いモード").size(11.0).color(LABEL));
            }
            self.mode_row(ui, r, is_user);
        }
    }

    /// モード1行。いまのモードは左にアクセントの帯
    fn mode_row(&mut self, ui: &mut egui::Ui, r: &ModeRow, is_user: bool) {
        let resp = ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let ink = if r.current { theme::ACCENT } else { INK };
                    ui.label(egui::RichText::new(Self::mode_key_label(r.mon_key)).size(12.5).color(ink));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new(r.state.badge()).size(11.0).color(r.state.color()));
                    });
                });
                if !r.names.is_empty() {
                    let mut t = r.names.join(" / ");
                    if !r.verified {
                        t.push_str("(推定)");
                    }
                    ui.add(egui::Label::new(egui::RichText::new(t).size(11.0).color(MUTED)).wrap());
                }
                if r.state != RowState::Default {
                    ui.horizontal(|ui| {
                        if ui.small_button("既定に戻す").on_hover_text(r.state.reset_hint()).clicked() {
                            self.reset_mode(r.mon_key, r.pll_key);
                        }
                        if is_user && ui.small_button("この機種に保存").clicked() {
                            self.save_mode_to_user_machine(r.mon_key, r.pll_key);
                        }
                    });
                } else if is_user && r.in_file && !r.known {
                    if ui.small_button("この機種から消す").clicked() {
                        self.remove_mode_from_user_machine(r.mon_key, r.pll_key);
                    }
                }
            });
        });
        if r.current {
            let rect = resp.response.rect;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())), 1.5, theme::ACCENT);
        }
        ui.add_space(3.0);
    }

    /// 機種そのものの操作。削除だけ離して置き、確認はダイアログで
    fn machine_actions_ui(&mut self, ui: &mut egui::Ui, user: Option<&crate::userprof::UserProfile>) {
        if let Some(u) = user {
            match self.prof_ui.renaming.clone() {
                None => {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(&u.label).size(13.0).color(INK));
                        if ui.small_button("名前を変える").clicked() {
                            self.prof_ui.renaming = Some(u.label.clone());
                        }
                    });
                }
                Some(mut name) => {
                    let mut done = false;
                    let mut cancel = false;
                    ui.horizontal(|ui| {
                        crate::soft_keyboard::ascii(ui, |ui| {
                            ui.add(egui::TextEdit::singleline(&mut name).desired_width(150.0))
                        });
                        done = ui.add_enabled(!name.trim().is_empty(), egui::Button::new("決める")).clicked();
                        cancel = ui.button("やめる").clicked();
                    });
                    if done {
                        self.prof_ui.renaming = None;
                        self.rename_user_machine(u, name.trim().to_string());
                    } else if cancel {
                        self.prof_ui.renaming = None;
                    } else {
                        self.prof_ui.renaming = Some(name);
                    }
                }
            }
            ui.label(egui::RichText::new(format!("入力{} {}", u.port.number(), u.port.jack()))
                .size(11.0).color(MUTED));
            self.base_machine_ui(ui, u);
            ui.add_space(4.0);
            self.new_machine_inline(ui, "複製して新しい機種");
        } else {
            // ★**「いまのモード」の状態で出し分けない。** 以前は既定のモードのときだけ
            //   出していたので、合わせた機種ほど、名前の欄が出ず作れなかった
            self.new_machine_inline(ui, "この機種を元に自分用の機種を作る");
        }
        if !MOBILE {
            if ui.button("ファイルに書き出す…").on_hover_text(
                "人に渡すためのコピーを、好きな場所に作ります(合わせた管面と PLL を含む)。\n\
                 自分用の機種は自動で保存されているので、手元で使うだけなら不要です").clicked()
            {
                self.export_profile_file(ui.ctx());
            }
        }
        if !MOBILE {
            // 枠の無い小さい文字にすると、上の「書き出す」の注釈に見える
            if ui.button("自分用の機種のフォルダを開く")
                .on_hover_text(format!("自分用の機種が保存されている場所です\n{}",
                                       crate::userprof::dir().display())).clicked()
                && !crate::userprof::reveal(&crate::userprof::dir())
            {
                self.toasts.notice("フォルダを開けませんでした");
            }
        }
        if let Some(u) = user {
            ui.add_space(10.0);
            let del = ui.add(egui::Button::new(
                egui::RichText::new("この機種を削除").color(egui::Color32::from_rgb(0xE8, 0x6A, 0x5C)))
                .frame(false));
            if del.clicked() {
                self.prof_ui.confirm_delete = true;
            }
            if self.prof_ui.confirm_delete {
                let mut close = false;
                let resp = egui::Modal::new(egui::Id::new("delete_machine")).show(ui.ctx(), |ui| {
                    ui.set_width(260.0);
                    ui.label(egui::RichText::new(format!("「{}」を削除しますか?", u.label)).size(13.5));
                    ui.label(egui::RichText::new(
                        "この機種のファイルと、この機種で合わせた値を消します。元に戻せません")
                        .size(11.0).color(MUTED));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(egui::RichText::new("削除する")
                            .color(egui::Color32::from_rgb(0xE8, 0x6A, 0x5C))).clicked()
                        {
                            self.delete_user_machine(u);
                            close = true;
                        }
                        if ui.button("やめる").clicked() {
                            close = true;
                        }
                    });
                });
                if close || resp.should_close() {
                    self.prof_ui.confirm_delete = false;
                }
            }
        }
    }

    /// 元にした機種の選択。替えると、水晶の候補と同期の受け方が替わる
    fn base_machine_ui(&mut self, ui: &mut egui::Ui, u: &crate::userprof::UserProfile) {
        let mut pick = None;
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("元にした機種").size(11.0).color(MUTED));
            egui::ComboBox::from_id_salt("base_machine")
                .selected_text(self.profile_label(&u.base))
                .width(ui.available_width().min(180.0))
                .show_ui(ui, |ui| {
                    let keys = u.port.has_generic().then_some("").into_iter()
                        .chain(u.port.profiles().map(|p| p.key));
                    for key in keys {
                        // いまの端子で選べなくなるものは出さない
                        if key != u.base && self.with_base(u, key).is_none() {
                            continue;
                        }
                        if ui.selectable_label(key == u.base, self.profile_label(key)).clicked()
                            && key != u.base
                        {
                            pick = Some(key);
                        }
                    }
                })
                .response
                .on_hover_text(
                    "水晶の候補と、同期の受け方などの入力設定を、この機種から借ります。\n\
                     入力3 の HSYNC に複合同期を入れているときは「アーケード (複合同期)」にします。\n\
                     替えても、合わせた管面と PLL はそのまま残ります");
        });
        if let Some(key) = pick {
            self.change_user_base(u, key);
        }
    }

    /// 新しい機種の名前の欄を開く
    pub(crate) fn open_new_machine(&mut self) {
        self.prof_ui.new_name =
            Some(format!("{} (自分用)", self.profile_label(&self.source_profile)));
        self.prof_ui.new_name_show = true;
    }

    /// 新しい機種の名前を入れる欄(ボタンを押すと開く)
    fn new_machine_inline(&mut self, ui: &mut egui::Ui, button: &str) {
        let Some(mut name) = self.prof_ui.new_name.clone() else {
            if ui.button(button).on_hover_text(
                "いまの機種(と、合わせた管面・PLL)を元に、自分用の機種を作って切り替えます。\n\
                 水晶の候補と入力設定は元の機種のものを使います").clicked()
            {
                self.open_new_machine();
            }
            return;
        };
        let mut create = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            let edit = crate::soft_keyboard::ascii(ui, |ui| {
                ui.add(egui::TextEdit::singleline(&mut name).desired_width(150.0).hint_text("名前"))
            });
            // ホームの「＋ 追加」から来たときは、欄がページの下の方で見えないことがある
            if std::mem::take(&mut self.prof_ui.new_name_show) {
                edit.request_focus();
                edit.scroll_to_me(Some(egui::Align::Center));
            }
            create = ui.add_enabled(!name.trim().is_empty(), egui::Button::new("作る")).clicked();
            cancel = ui.button("やめる").clicked();
        });
        if create {
            self.prof_ui.new_name = None;
            self.create_user_machine(name.trim().to_string());
        } else if cancel {
            self.prof_ui.new_name = None;
        } else {
            self.prof_ui.new_name = Some(name);
        }
    }

    /// 映像: 管面・形と見せ方・ドット復元・インターレース・入力の書き込み。
    ///
    /// ★**以前は「映像」と「表示」の2ページに分かれていた。** どちらも「絵の見え方」を
    ///   変える所で、どちらに何があるかが分かりにくかった。よく触る順(管面 → 形 →
    ///   仕上げ)に1ページへ並べ、めったに押さない入力設定の書き込みは最後に置く。
    ///   伝送形式は帯域に効くので「通信」ページにある。
    fn video_page(&mut self, ui: &mut egui::Ui) {
        if matches!(self.input_port, profiles::Port::Rgb15 | profiles::Port::Rgb21) {
            let format = self.shared.mode.lock().unwrap().as_ref()
                .map_or(self.tune_pixfmt as u8, |mode| mode.pixfmt);
            group(ui, "画素の確認", |ui| {
                ui.add_enabled_ui(self.gain_run.is_none(), |ui| self.loupe.controls(ui, format));
            });
            ui.add_space(6.0);
        }
        group(ui, "ゲイン調整", |ui| {
            self.gain_summary_ui(ui);
        });
        ui.add_space(6.0);
        // ★**つまみを動かしている間にパネルを薄くするのはやめた。** 案では裏の
        //   管面を見せるためにそうしていたが、地を薄くすると前のフレームの描画が
        //   うっすら残って見え、かえって見づらかった(2026-11-10)
        group(ui, "管面(CRT のつまみ)", |ui| {
            self.geometry_ui(ui);
            ui.add_space(2.0);
            self.fit_button_ui(ui);
        });
        ui.add_space(6.0);
        group(ui, "形と見せ方", |ui| {
            self.shape_ui(ui);
        });
        ui.add_space(6.0);
        self.dot_restore_ui(ui);
        ui.add_space(8.0);
        group(ui, "インターレース", |ui| self.interlace_ui(ui));
        ui.add_space(6.0);
        group(ui, "入力", |ui| {
            theme::kv(ui, "端子", format!("入力{} {}", self.input_port.number(), self.input_port.jack()));
            theme::kv(ui, "機種", self.profile_label(&self.source_profile));
            ui.label(egui::RichText::new(
                "管面の位置・幅と PLL は「機種 × 周波数帯」ごとに覚えます。").size(11.0).color(MUTED));
            self.input_write_ui(ui);
        });
    }

    fn audio_page(&mut self, ui: &mut egui::Ui) {
        group(ui, "映像の入力ごとの音声", |ui| {
            self.audio_routes_ui(ui);
        });
        ui.add_space(6.0);
        group(ui, "音量", |ui| {
            self.volume_ui(ui);
            ui.add_space(2.0);
            self.audio_gains_ui(ui);
        });
        ui.add_space(6.0);
        group(ui, "出力", |ui| {
            self.audio_ui(ui);
        });
    }

    /// 通信: 帯域を決める設定と、いまの通信量。
    ///
    /// ★**ネットワークの負荷を下げたいときに見る所を1か所に集める。** 伝送形式は
    ///   映像の「画の仕上げ」に、間引きと1行おきに送るは同期の調整(上級)の詳細
    ///   トグルの奥に、ビットレートとロストは診断に散っていて、下げた効果を
    ///   確かめるのにページを行き来する必要があった。
    fn net_page(&mut self, ui: &mut egui::Ui) {
        group(ui, "伝送", |ui| {
            self.pixfmt_ui(ui);
            self.thinning_ui(ui);
            ui.label(egui::RichText::new(
                "通信量は 伝送形式 × 間引き × 1行おき で決まります。\n\
                 間引き・1行おきはボードではなくこの Viewer の設定です。")
                .size(11.0).color(MUTED));
            ui.add_space(4.0);
            self.jumbo_ui(ui);
            self.bundle_ui(ui);
        });
        ui.add_space(6.0);
        group(ui, "いまの通信", |ui| {
            if self.shared.mode.lock().unwrap().is_none() {
                ui.label(egui::RichText::new("映像が来ていません").size(11.5).color(MUTED));
                return;
            }
            let s = self.shared.stats.lock().unwrap().clone();
            theme::kv(ui, "ビットレート", format!("{:.0} Mbps", s.mbps));
            theme::kv(ui, "パケット", format!("{:.0} /秒", s.dps));
            let lost = format!("ロスト {}  (直近 {:.0}/秒)", s.lost_packets, s.lost_per_s);
            if s.lost_per_s > 0.0 {
                ui.colored_label(theme::AMBER, egui::RichText::new(lost).monospace())
                    .on_hover_text("届かなかったパケットが増えています。\n\
                                    間引きや1行おきに送るで通信量を下げてください");
            } else {
                ui.monospace(lost);
            }
            if s.queue_drops > 0 {
                ui.monospace(format!("queue drops {}", s.queue_drops))
                    .on_hover_text("組立が追いつかず、受信スレッドのキューが\n\
                                    満杯で捨てた数");
            }
        });
    }

    /// 映しているボードがまとめ送りに対応しているか
    pub(crate) fn board_bundles(&self) -> bool {
        let claimed = *self.shared.claimed.lock().unwrap();
        claimed
            .and_then(|m| self.shared.boards.lock().unwrap().get(&m).map(|b| b.caps))
            .is_some_and(|c| c & protocol::CAP_BUNDLE != 0)
    }

    /// 複数のラインを1つの UDP にまとめて受ける。対応するボードのときだけ出す
    fn bundle_ui(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.board_bundles() {
            return;
        }
        if ui.checkbox(&mut self.bundle, "複数のラインをまとめて受ける")
            .on_hover_text(
                "1つの UDP に入るだけのラインを詰めて、毎秒のパケット数を減らします。\n\
                 ジャンボフレームと一緒に使うと多く入ります。")
            .changed()
        {
            self.shared.bundle_want.store(self.bundle, Relaxed);
            self.shared.jumbo_renew_now.store(true, Relaxed);
            self.mark_settings_dirty();
        }
    }

    /// ジャンボフレームの入切と、いまの状態。
    ///
    /// ★**帯域は同じでもパケット数が半分以下になる。** 受け手の OS は1パケットごとに
    ///   処理するので、毎秒のパケット数が多いと NIC が落とし始める PC がある
    ///   (Windows 機で毎秒5〜6万から)。1ラインを1パケットに収めて数を減らす。
    ///   受け手の NIC と経路(ハブ)が対応していないと届かないので既定はオフ。
    ///   届いていなければ警告を出すだけで、設定は勝手に変えない(`receiver::jumbo_watch`)
    fn jumbo_ui(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering::Relaxed;
        // ★**モバイルには出さない。** スマホ・タブレットの Wi-Fi はジャンボフレームを
        //   通さないので、入れても必ず届かずにオフになる(頼むのも受信スレッドで止める)
        if MOBILE {
            return;
        }
        let mut on = self.jumbo;
        if ui.checkbox(&mut on, "ジャンボフレームで受ける")
            .on_hover_text(
                "1ラインを1パケット(最大 9000 バイト)で受けて、毎秒のパケット数を\n\
                 減らします。受けきれずに落とす PC で効きます。\n\
                 この PC の NIC の MTU(ジャンボパケット)を 9000 にし、間のハブも\n\
                 ジャンボフレームに対応している必要があります。届いていなければ\n\
                 警告を出します。")
            .changed()
        {
            self.jumbo = on;
            // 入れたら NIC を調べ直す
            self.jumbo_nic = None;
            self.jumbo_nic_msg = None;
            self.shared.jumbo_want.store(on, Relaxed);
            self.shared.jumbo_undelivered.store(false, Relaxed);
            self.shared.jumbo_max_seen.store(0, Relaxed);
            // 延長を待たずにボードへ伝える
            self.shared.jumbo_renew_now.store(true, Relaxed);
            self.mark_settings_dirty();
        }
        let small = |t: String| egui::RichText::new(t).size(11.0);
        let undelivered = self.jumbo && self.shared.jumbo_undelivered.load(Relaxed);
        if undelivered {
            ui.colored_label(theme::AMBER, small(
                "ジャンボフレームが届いていません。この PC の NIC の MTU と、\n\
                 ハブがジャンボフレームに対応しているかを確かめてください。\n\
                 直せないときは、このチェックを外してください".into()));
        }
        // Windows では、オフでも NIC を見る(有効なら「元に戻す」を出すため)
        if cfg!(windows) || self.jumbo {
            self.jumbo_nic_ui(ui);
        }
        if !self.jumbo {
            return;
        }
        let caps = self.shared.claimed.lock().unwrap()
            .and_then(|m| self.shared.boards.lock().unwrap().get(&m).map(|b| b.caps));
        if caps.is_some_and(|c| c & protocol::CAP_JUMBO == 0) {
            ui.label(small("このボードのゲートウェアは対応していません\n\
                            (gw-v1.13.0 以降が必要です)".into()).color(MUTED));
        } else if self.shared.jumbo_active.load(Relaxed) {
            let mx = self.shared.jumbo_max_seen.load(Relaxed);
            ui.label(small(if mx > 0 {
                format!("使用中(受けた最大 {mx} バイト)")
            } else {
                "頼んでいます(まだ大きなパケットは来ていません)".into()
            }).color(MUTED));
        }
    }

    /// この PC の NIC のジャンボパケットを調べ、足りなければ「直す(管理者)」を出す。
    ///
    /// ★**受信バッファーと同じく、押したら直る**ようにする(`netcheck::run_elevated`。
    ///   UAC が出て、その1コマンドだけ管理者で走る)。NIC が一瞬切れるので、少し
    ///   待ってから調べ直し、足りていればジャンボを試し直す。
    /// ★調べるのは、チェックを入れたときだけ(レジストリを
    ///   毎フレーム読まない)。Windows 以外は調べられないので案内だけ出す
    fn jumbo_nic_ui(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering::Relaxed;
        let small = |t: String| egui::RichText::new(t).size(11.0);
        let now = std::time::Instant::now();
        // 「直す」のスレッドが終わったか(終わったら映像は再開済み)
        if let Some(done) = &self.jumbo_fix_done {
            let r = done.lock().unwrap().take();
            if let Some(r) = r {
                self.jumbo_fix_done = None;
                match r {
                    // すぐ調べ直す。つなぎ直した直後の取りこぼしで警告しない
                    Ok(()) => {
                        self.jumbo_nic_recheck_at = Some(now);
                        *self.shared.jumbo_hold_until.lock().unwrap() =
                            Some(now + std::time::Duration::from_secs(10));
                    }
                    Err(e) => self.jumbo_nic_msg = Some(e),
                }
            }
        }
        if self.jumbo_fix_done.is_some() {
            ui.label(small("NIC を設定しています(映像を止めています)…".into()).color(MUTED));
            return;
        }
        let recheck = self.jumbo_nic_recheck_at.is_some_and(|t| now >= t);
        let due = self.jumbo_nic_tried_at
            .map_or(true, |t| now.duration_since(t) >= std::time::Duration::from_secs(2));
        if (self.jumbo_nic.is_none() && due) || recheck {
            // ★**掴んでいるボードのアドレスで調べる。** 起動直後はボードの一覧が空で、
            //   `board_addr_for_netcheck` は購読のブロードキャスト宛先を返す。その経路の
            //   NIC はボードの NIC とは限らず(Wi-Fi など)、調べられないこともある
            //   (実機で「直す」が出なかった、2026-12-12)
            let claimed = *self.shared.claimed.lock().unwrap();
            let Some(addr) = claimed
                .and_then(|m| self.shared.boards.lock().unwrap().get(&m).map(|b| b.addr.clone()))
            else {
                return;
            };
            self.jumbo_nic_tried_at = Some(now);
            // 設定を変えたあとの調べ直しは、前に特定した同じ NIC を読み直す
            // (`netcheck::probe_jumbo_nic`)。リセット中に NIC を探し直さない
            let j = match (&self.jumbo_nic, recheck) {
                (Some(netcheck::Jumbo::Known { guid, adapter, .. }), true) if !guid.is_empty() =>
                    netcheck::probe_jumbo_nic(guid, adapter),
                _ => netcheck::probe_jumbo(&addr),
            };
            if recheck && j == netcheck::Jumbo::Unknown {
                // NIC がまだリセット中で特定できない。少し待ってもう一度調べる
                self.jumbo_nic_recheck_at = Some(now + std::time::Duration::from_secs(2));
                return;
            }
            if recheck && !self.jumbo_fix_enable {
                self.jumbo_nic_recheck_at = None;
                self.jumbo_nic_msg = Some(if j.ok() {
                    "まだ元に戻っていません(管理者で拒否した可能性)".into()
                } else {
                    "ジャンボパケットを元に戻しました".into()
                });
            } else if recheck {
                self.jumbo_nic_recheck_at = None;
                if j.ok() {
                    self.jumbo_nic_msg = Some("ジャンボパケットを有効にしました".into());
                    // ★**直せたらジャンボで受け始める**(チェックも入れる)。直したのは
                    //   ジャンボで受けるためなので、もう一度チェックを入れさせない
                    self.jumbo = true;
                    self.shared.jumbo_want.store(true, Relaxed);
                    self.shared.jumbo_undelivered.store(false, Relaxed);
                    self.shared.jumbo_max_seen.store(0, Relaxed);
                    self.shared.jumbo_renew_now.store(true, Relaxed);
                    self.mark_settings_dirty();
                } else {
                    self.jumbo_nic_msg =
                        Some("まだ有効になっていません(管理者で拒否した可能性)".into());
                }
            }
            // 調べられなかった結果は覚えない(2秒後に調べ直す)
            self.jumbo_nic = (j != netcheck::Jumbo::Unknown).then_some(j);
        }
        if let Some(m) = &self.jumbo_nic_msg {
            ui.label(small(m.clone()).color(MUTED));
        }
        let j = self.jumbo_nic.clone().unwrap_or(netcheck::Jumbo::Unknown);
        // ★**オフのときは「元に戻す」だけを出す。** 有効にしたまま使わなくなった人が、
        //   OS に残る設定を Viewer から戻せるように(入れたのが Viewer なので)
        if !self.jumbo {
            if let netcheck::Jumbo::Known { adapter, value, .. } = &j {
                if j.ok() {
                    ui.label(small(format!(
                        "この PC の NIC({adapter})のジャンボパケットは有効です({value})"))
                        .color(MUTED));
                    let cmd = j.restore_command();
                    ui.horizontal(|ui| {
                        if ui.small_button("元に戻す(管理者)")
                            .on_hover_text("ジャンボパケットを無効(1514)に戻します\n\
                                            (UAC が出ます)。NIC が数秒切れます")
                            .clicked()
                        {
                            self.jumbo_nic_msg = None;
                            self.start_jumbo_fix(cmd.clone(), false);
                        }
                        if ui.small_button("コマンドをコピー").clicked() {
                            ui.ctx().copy_text(cmd.clone());
                        }
                    });
                }
            }
            return;
        }
        match &j {
            netcheck::Jumbo::Known { adapter, value, max, .. } if !j.ok() => {
                if j.nic_limited() {
                    ui.colored_label(theme::AMBER, small(format!(
                        "この PC の NIC({adapter})はジャンボパケットを {} までしか\n\
                         選べないので、受けられません", max.unwrap_or(*value))));
                    return;
                }
                ui.colored_label(theme::AMBER, small(format!(
                    "この PC の NIC({adapter})のジャンボパケットが無効です({value})")));
                if self.jumbo_nic_recheck_at.is_some() {
                    ui.label(small("NIC を設定しています…".into()).color(MUTED));
                    return;
                }
                if !j.can_fix() {
                    return;
                }
                let cmd = j.fix_command();
                ui.horizontal(|ui| {
                    if ui.small_button("直す(管理者)")
                        .on_hover_text("ジャンボパケットを有効にします(UAC が出ます)。\n\
                                        NIC が数秒切れます")
                        .clicked()
                    {
                        self.jumbo_nic_msg = None;
                        self.start_jumbo_fix(cmd.clone(), true);
                    }
                    if ui.small_button("コマンドをコピー").clicked() {
                        ui.ctx().copy_text(cmd.clone());
                    }
                });
            }
            netcheck::Jumbo::Unsupported => {
                ui.colored_label(theme::AMBER, small(
                    "この PC の NIC はジャンボパケットに対応していません".into()));
            }
            // Windows 以外は NIC を調べられないので、MTU の変え方だけ案内する
            _ if !cfg!(windows) && self.shared.jumbo_undelivered.load(Relaxed) => {
                ui.label(small(MTU_HINT.into()).color(MUTED));
            }
            _ => {}
        }
    }

    /// 映像を止めて NIC のジャンボパケットを直し、落ち着いてから接続し直す。
    ///
    /// ★**設定の最中に受け続けない。** 変えるとアダプタがリセットされて数秒切れ、その
    ///   前後の取りこぼしで絵が盛大に崩れた(2026-12-12)。止めて黒にし、管理者の
    ///   コマンドが終わるのを待ってから、さらに 5 秒(リンクが上がり直すまで)待って
    ///   接続し直す。UAC は待っている間に出るので、UI は止めない(別スレッド)
    ///
    /// `enable` は有効にする方か(false = 元に戻す方)。終わったあとの調べ直しで、
    /// どちらの結果を確かめるかに使う
    fn start_jumbo_fix(&mut self, cmd: String, enable: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let done = std::sync::Arc::new(std::sync::Mutex::new(None));
        self.jumbo_fix_done = Some(done.clone());
        self.jumbo_fix_enable = enable;
        let shared = self.shared.clone();
        shared.paused.store(true, Relaxed);
        std::thread::spawn(move || {
            let r = match netcheck::run_elevated_wait(&cmd) {
                Ok(_) => {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    Ok(())
                }
                Err(e) => Err(e),
            };
            shared.paused.store(false, Relaxed);
            shared.reconnect.store(true, Relaxed);
            *done.lock().unwrap() = Some(r);
        });
    }

    /// ジャンボが届いていないと分かったら、一度だけ通知を出す(毎フレーム呼ぶ)。
    ///
    /// ★**設定は変えない。** 通信ページを開いていないと、映像が乱れた理由が分からない
    ///   ので知らせるだけ。届いていない間は通信ページにも出し続ける
    pub(crate) fn jumbo_notice(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let bad = self.jumbo && self.shared.jumbo_undelivered.load(Relaxed);
        if bad && !self.jumbo_warned {
            self.toasts.notice("ジャンボフレームが届いていません。PC の NIC の MTU とハブの対応を\n\
                                確かめるか、「ジャンボフレームで受ける」をオフにしてください");
        }
        self.jumbo_warned = bad;
    }

    /// ホームの「通信」の行の要約
    fn net_summary(&self) -> String {
        let fmt = self.shared.mode.lock().unwrap().as_ref()
            .map_or_else(|| pixfmt_name(self.tune_pixfmt as u8), |m| pixfmt_name(m.pixfmt));
        let mut v = vec![fmt.to_string()];
        if self.frame_skip() > 0 {
            v.push(format!("間引き 1/{}", self.frame_skip() as u32 + 1));
        }
        if self.tune_line_alt {
            v.push("1行おき".to_string());
        }
        let mbps = self.shared.stats.lock().unwrap().mbps;
        if self.shared.mode.lock().unwrap().is_some() {
            v.push(format!("{mbps:.0}Mbps"));
        }
        v.join(" · ")
    }

    fn board_page(&mut self, ui: &mut egui::Ui) {
        group(ui, "接続", |ui| {
            self.boards_ui(ui);
        });
        ui.add_space(6.0);
        group(ui, "LED", |ui| {
            self.led_ui(ui);
        });
    }

    fn output_page(&mut self, ui: &mut egui::Ui) {
        group(ui, "ウィンドウ", |ui| {
            self.window_bar(ui);
            self.lowlat_fs_ui(ui);
        });
        ui.add_space(6.0);
        // 録画は macOS と Windows だけ(record.rs)
        #[cfg(any(target_os = "macos", windows))]
        {
            group(ui, "録画", |ui| {
                self.record_ui(ui);
            });
            ui.add_space(6.0);
        }
        group(ui, "配信(OBS 用)", |ui| {
            self.clean_out_ui(ui);
        });
        ui.add_space(6.0);
        // MimicX へのキー転送は macOS だけ(CoreMIDI)
        group(ui, "リモート入力", |ui| {
            self.remote_ui(ui);
        });
    }

    fn sync_page(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new(
            "映らない・ずれるときの調整です。通常はホームの「スキャン」で合います。")
            .size(11.5).color(MUTED));
        ui.add_space(4.0);
        group(ui, "ドットクロック", |ui| {
            self.dot_clock_ui(ui);
        });
        ui.add_space(6.0);
        group(ui, "", |ui| {
            self.tune_ui(ui);
        });
    }

    fn diag_page(&mut self, ui: &mut egui::Ui) {
        self.advanced_toggle(ui);
        ui.add_space(4.0);
        group(ui, "映像", |ui| {
            self.diag_mode_ui(ui);
            // ★**モバイルには出さない。** 別ウインドウを作れないので egui が画面の中の
            //   小窓にするが、1240×700(最小 640×420)で開くので iPhone の画面
            //   (縦で幅約 390pt)からはみ出し、チャートの場所も残らない。閉じるボタンも
            //   無い。モバイル用の表示を作るまではデスクトップだけにする
            if !MOBILE {
                ui.add_space(4.0);
                let has_mode = self.shared.mode.lock().unwrap().is_some();
                let text = if self.timing_open { "タイミングチャートを閉じる" } else { "タイミングチャートを開く…" };
                let r = ui.add_enabled(has_mode, egui::Button::new(text))
                    .on_hover_text("いまの映像の同期と有効映像の範囲、仮想CRTの管面を\n\
                                    図と表で出します(別ウインドウ。SVG / PNG で保存できます)");
                if r.clicked() {
                    self.timing_open = !self.timing_open;
                }
            }
        });
        ui.add_space(6.0);
        group(ui, "受信と表示", |ui| {
            self.diag_stats_ui(ui);
        });
        ui.add_space(6.0);
        // 画面に貼ったフォトトランジスタで、液晶が光るまでを測る(photo_lat.rs)
        group(ui, "表示遅延(センサー)", |ui| {
            self.photo_lat_ui(ui);
        });
    }

    /// ★**調査用の数値の出し入れ。** 以前はパネル最上部にあり、常用時には意味の無い
    ///   チェックがいちばん目立つ場所を取っていた。いまは診断ページだけに置く。
    ///   同期の調整は「上級」のページなので、細かい設定を常に出す(トグルしない)
    fn advanced_toggle(&mut self, ui: &mut egui::Ui) {
        let mut adv = self.show_advanced;
        if ui.checkbox(&mut adv, "調査用の数値を出す")
            .on_hover_text(
                "調査用の数値(present方式・CPU時間・パケット統計など)を\n\
                 出し入れします。問題を追うときだけ開けば十分です")
            .changed()
        {
            self.show_advanced = adv;
            self.mark_settings_dirty();
        }
    }

    // ------------------------------------------- 旧パネルから移したブロック

    /// 受けているモード(旧パネルの Mode 節)
    fn diag_mode_ui(&mut self, ui: &mut egui::Ui) {
        // 帯域(15/24/31kHz)は上の状態カードに出ている。ここに重ねて出さない
        //
        // ★**MODE のロックは先に手放す。** `if let Some(m) = …lock().unwrap().clone()` と
        //   書くと、ロックの一時値が if let の本体の終わりまで生きる(edition 2024 でも
        //   本体の中では解放されない)。本体で有効画素(`shown_size_label`)が同じロックを取りに行き、
        //   自分を待って Viewer が固まった(診断を開いた瞬間、2026-12-05)
        let mode = self.shared.mode.lock().unwrap().clone();
        if let Some(m) = mode {
            // ★vactive は**スロット数**であって映像源の行数ではない。
            //
            //   行位置は常に半ライン単位のスロットに置かれる(捕捉側が
            //   インタレースかどうかで分岐しないための設計)。だから
            //   プログレッシブでは1つ飛びに並び、スロットの範囲は
            //   実際の行数の2倍になる。768x512 の X68000 が 768x1024 と
            //   表示されていたのはこれで、誤判定ではない。
            //
            //   インタレースのときは vactive がそのままフレーム行数に
            //   なる(フィールド行数×2 = フレーム行数)ので割らない。
            //   判定は assembler と同じ「mflags か、測定した交互性」。
            //   mflags bit0 だけでは決まらない (フィールドごとに VSYNC が
            //   来る本物のインタレースでは 0 になる) ことに注意。
            let il = m.mflags & 0x0001 != 0
                || self.shared.stats.lock().unwrap().interlace_measured;
            let vsrc = if il { m.vactive } else { m.vactive / 2 };
            // 1行目は絵の有効画素(`shown_size`)。枠の大きさは調査用に残す
            match self.shown_size_label() {
                Some(s) => ui.monospace(format!("{s} (id {})", m.mode_id)),
                None => ui.monospace(format!("測定中 (id {})", m.mode_id)),
            };
            if self.show_advanced {
                ui.weak(format!("枠 {}x{}  スロット {}", m.hactive, vsrc, m.vactive));
            }
            // 実際に届いている LINE の形式。UIの設定値ではなく**電線上の値**
            ui.monospace(pixfmt_name(m.pixfmt));
            // htotal×vtotal もボードの実測値。モード表を作る調査で必要なので出す
            if self.show_advanced {
                theme::kv(ui, "total", format!("{}x{}", m.htotal, m.vtotal));
                theme::kv(ui, "dotclk", format!("{:.4} MHz", m.dotclk_hz as f64 / 1e6));
            }
            theme::kv(ui, "h", format!("{:.3} kHz", m.hfreq_mhz_x1000 as f64 / 1e6));
            theme::kv(ui, "v", format!("{:.3} Hz", m.vfreq_mhz_x1000 as f64 / 1e3));
        } else {
            ui.weak("no mode yet");
        }
    }

    /// 診断の累計を 0 からやり直す。カウンタは受信スレッドが持っているので、
    /// 要求を置いて受信スレッドに戻させる(`Shared::stats_reset`)
    fn reset_stats(&mut self) {
        self.shared.stats_reset.store(true, std::sync::atomic::Ordering::Relaxed);
        self.shared.rtt.lock().unwrap().reset();
        self.pace.clear();
        self.stats_reset_at = Some(std::time::Instant::now());
    }

    /// 受信・表示・復調の統計(旧パネルの Stats 節)
    fn diag_stats_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.small_button("リセット")
                .on_hover_text(
                    "パケット数・ロスト・往復時間などの集計を 0 からやり直します。\n\
                     NIC の設定を変えたあとや、ケーブルを替えたあとに、\n\
                     その後も落ちているかを見るのに使います")
                .clicked()
            {
                self.reset_stats();
            }
            if let Some(t) = self.stats_reset_at {
                let sec = t.elapsed().as_secs();
                ui.weak(format!("リセットから {}:{:02}", sec / 60, sec % 60));
            }
        });
        if self.show_advanced {
            ui.label(if self.no_vsync { "present: no-vsync" } else { "present: vsync (FIFO)" });
        }
        let s = self.shared.stats.lock().unwrap().clone();
        // 描画遅延。基準は各ラインの受信時刻(≒直結の液晶が受け取る時刻)
        let lat = *self.shared.latency.lock().unwrap();
        if lat.frames > 0 {
            ui.monospace(lat.describe(self.frame_ms())).on_hover_text(
                "信号が届いてからの遅れ。上/中/下は画面のその位置のライン。\n\
                 液晶は届いたラインをすぐ出すが、こちらはフレームが揃ってから\n\
                 出すので、上ほど遅れる。\n\
                 走査: 最初〜最後のライン / 待ち: 次フレームの先頭が来て確定するまで /\n\
                 組立: 復調など / UI: 描画側が拾うまで(ウィンドウは60Hzで回る)\n\
                 ウィンドウ表示はここまで。この先に macOS のコンポジタ(通常1フレーム\n\
                 前後)と液晶自身の遅延が乗る。--fullscreen なら画面に出た時刻まで測る");
        }
        if let Some(line) = self.shared.rtt.lock().unwrap().describe() {
            ui.monospace(line).on_hover_text(
                "ボードとの往復時間。CONFIG の問い合わせ(build_id)を100msおきに送り、\n\
                 応答が届くまでを数える。ボードはハードウェアで即答するので、\n\
                 ネットワークと OS の送受信の往復になる。映像の片道はこの半分が目安。\n\
                 時間切れは応答が返らなかった回数(他の問い合わせと重なると返らない\n\
                 ことがある)");
        }
        if !self.pace.summary.is_empty() {
            // ★**「53Hz」だけ出すと「12%描画できていない」と読める。**
            //   実際には publish を取りこぼしても**絵の情報は失われない**
            //   (フレームバッファは累積で、各publishはその全体のコピー。
            //    次のpublishが上位互換)。効くのは動きの滑らかさだけ。
            //   受信レートと並べ、意味はホバーで説明する。
            let disp = self.pace.new_frame_hz;
            let pct = if s.fps > 1.0 { 100.0 * disp / s.fps } else { 0.0 };
            ui.monospace(format!("表示 {disp:.1}Hz / 受信 {:.1}Hz ({pct:.0}%)",
                                 s.fps))
                .on_hover_text(
                    "画面に出せた新フレームの割合。\n\
                     ★**取りこぼしても絵の情報は失われない。** フレーム\n\
                     バッファは累積で、各フレームはその全体のコピーなので、\n\
                     次のフレームが前のものを含んでいる。効くのは動きの\n\
                     滑らかさだけ。\n\
                     \n\
                     そもそもソース59.75Hzに対しディスプレイは60Hzなので、\n\
                     完璧に拾っても4秒に1回は重複か欠落が出る(原理的)。");
            if !self.pace.cpu_summary.is_empty() {
                ui.monospace(&self.pace.cpu_summary)
                    .on_hover_text(
                        "描画=ui()の呼び出し回数(=新フレームを見に行った\n\
                         回数)。**画面の更新回数ではない。** 画面は\n\
                         ディスプレイのrefresh(60Hz)で更新される。\n\
                         到着の揺らぎより細かく見に行くために多めに回す。");
            }
        }
        theme::kv(ui, "rate", format!("{:.1} fps  {:.1} Mbps", s.fps, s.mbps));
        // ★**帯域より毎秒のパケット数が効く。** 受け手の OS は1パケットごとに処理するので、
        //   同じ Mbps でもラインが2パケットに割れると倍になる(オーバーサンプリングや
        //   RGB888 で横幅が 1 パケットに収まらないとき)。Windows 機で毎秒6万パケットを
        //   超えると NIC が落とし始めた(2026-12-12)ので、目安として並べる
        theme::kv(ui, "pkt/s", format!("{:.0}", s.dps));
        theme::kv(ui, "lines/s", format!("{:.0}", s.pps));
        // 自動の間引きはどのページでも上の帯に出す(`banners`)
        if self.show_advanced {
            theme::kv(ui, "frames", format!("{}", s.frames));
        }
        // 復調(コンポジット・S端子)が追いつかず、飛ばしたフィールドの数。自動の間引きの
        // 理由になるので、調査用の数値を出していなくても見せる
        if s.decode_skipped > 0 {
            ui.monospace(format!("{:<8}{}", "skipped", s.decode_skipped))
                .on_hover_text("この機器の処理が追いつかず、復調せずに飛ばした\nフィールドの数です");
        }
        // lost はOSのUDPバッファ溢れ、qdrop は組立が追いつかず受信スレッドの
        // キューが満杯で捨てた分。分けて出さないとどちらが詰まっているのか
        // 判断できない
        theme::kv(ui, "pkts", format!("{}  lost {}", s.packets, s.lost_packets));
        self.netcheck_ui(ui, &s);
        if s.queue_drops > 0 {
            ui.monospace(format!("queue drops {}", s.queue_drops))
                .on_hover_text("組立が追いつかず、受信スレッドのキューが\n\
                                満杯で捨てた数。ここが増えるなら組立側が、\n\
                                lost だけ増えるなら受信側が詰まっています");
        }
        if self.show_advanced {
            theme::kv(ui, "orphan", format!("{}", s.orphan_lines));
        }
        // 太らせても埋まらなかった行数。0でないと前フレームの残りが減衰して
        // 薄い影として見える。プログレッシブでは0になるべき
        // インタレースかどうかは mflags では決まらないので測定で判定している。
        // ここが「プログレッシブ扱い」のまま実際はインタレースだと、
        // 太らせが別フィールドの行を複製して縞が交互にちらつく
        if s.interlace_measured {
            // **インタレースでは半分が未充填なのが正常**(残りは前フィールドの
            // 内容 = 織り込み)。ここで警告色にすると毎回不具合に見える
            ui.colored_label(
                theme::OK,
                format!("インタレース(測定): 1フィールドずつ / 太らせ停止・減衰なし\n\
                         前フィールド保持 {}行(半分が正常)", s.unfilled_rows),
            );
        } else if s.unfilled_rows > 0 {
            ui.colored_label(
                theme::AMBER,
                format!("未充填の行 {}", s.unfilled_rows),
            );
        }
        // NTSC復調(YC8のときだけ)。位相差が180°から離れたらコムが
        // 効いていない=色が出ない。コム間隔は測って決めているので、
        // 織り込み設定が変わっても追従する
        if s.ntsc_comb_step > 0 {
            if s.publish_wait_max_ms > 1.0 {
                ui.colored_label(
                    theme::AMBER,
                    format!("フレーム差し替えのUI待ち 合計{:.0}ms 最大{:.0}ms",
                            s.publish_wait_ms, s.publish_wait_max_ms));
            }
            ui.colored_label(
                theme::OK,
                if s.ntsc_svideo {
                    format!("NTSC復調 {}行 コム間隔{} 位相差{:.0}°\n\
                             S端子(赤chのバースト検出) コム未使用",
                            s.ntsc_locked, s.ntsc_comb_step, s.ntsc_phase_deg)
                } else {
                    format!("NTSC復調 {}行 コム間隔{} 位相差{:.0}°\n\
                             3次元コム {}行 動き {:.1}% 位相ズレ{:.1}°\n\
                             TBC {:.3}サンプル",
                            s.ntsc_locked, s.ntsc_comb_step, s.ntsc_phase_deg,
                            s.ntsc_lines_3d, 100.0 * s.ntsc_motion_frac,
                            s.ntsc_phase_drift_deg, s.ntsc_tbc_rms)
                },
            );
        } else if s.ntsc_mono {
            ui.colored_label(
                theme::OK,
                "NTSC 白黒(バーストなし) 黒レベルのみ校正",
            );
        } else if matches!(self.shared.mode.lock().unwrap().as_ref(),
                           Some(m) if protocol::is_raw8(m.pixfmt)) {
            ui.colored_label(
                theme::AMBER,
                "NTSC復調 未ロック(Yのグレースケール表示)",
            );
        }
        // 暗部のフレーム間差分=点状ノイズの量。配線やパスコンの効果を数値で見る
        ui.monospace(format!(
            "noise {:.1}%  lvl {:.1}",
            s.noise_flicker, s.noise_level
        ));
    }

    /// 管面の幾何(H幅/H位置/V幅/V位置)
    fn geometry_ui(&mut self, ui: &mut egui::Ui) {

        // 管面(ブラウン管の物理的な表示領域)。
        //
        // 管面(ブラウン管の物理的な表示領域)。
        //
        // 3モードディスプレイの偏向は「1HSYNC周期でブラウン管の左右をちょうど
        // 掃引する」ように周波数ごとに速度が切り替わる。だから管面の横幅は
        // 1/fH そのもので、掃引時間は設定項目ではない。縦も 1VSYNC周期が
        // 管面の高さになる。
        //
        // ここで決めるのは「1周期のうち実際に管面へ出る割合」と「位置」だけ。
        // 1.0 なら周期全体が見えるので何も切れない。実際のCRTは帰線の間ビームが
        // 戻っているので 0.85〜0.95 あたりが現実に近い。
        //
        // 掃引時間を絶対時間で持つ方式も試したが実機と違った。横のサイズは
        // 1/fH に比例するのに、X68000はどのモードも fV が53〜61Hzで1フレームの
        // 時間がほぼ一定なので縦は変わらない。実測で24kHzが横51%・縦95%になり
        // 縦長に潰れた。
        ui.horizontal(|ui| {
            if ui.checkbox(&mut self.tube_time_based, "時間ベース")
                .on_hover_text("1HSYNC周期を管面の横幅、1VSYNC周期を高さとする\n\
                                (3モードディスプレイの偏向と同じ)。\n\
                                切ると旧方式(割合を直接指定)になる")
                .changed()
            {
                self.mark_settings_dirty();
            }
            if let Some(m) = self.shared.mode.lock().unwrap().as_ref() {
                let fh_khz = m.hfreq_mhz_x1000 as f32 / 1_000_000.0;
                if fh_khz > 1.0 {
                    ui.weak(format!("1ライン {:.1}µs = 管面の横幅", 1000.0 / fh_khz));
                }
            }
        });
        if !MOBILE {
            // ★**合わせるのは別ウインドウで。** スライダーは幅と位置が絡み合い、
            //   少し動かしただけで大きく動くので合わせにくかった(tube_adjust.rs)
            ui.horizontal(|ui| {
                let text = if self.tube_adjust.open { "管面の調整を閉じる" } else { "管面の調整を開く…" };
                if ui.button(text)
                    .on_hover_text("上下左右の端を1つずつ動かして、映す範囲を合わせます")
                    .clicked()
                {
                    self.tube_adjust.open = !self.tube_adjust.open;
                }
            });
            if self.tube_time_based {
                let m = self.mon;
                ui.weak(format!("H幅 {:.3}  H位置 {:.3}  V幅 {:.3}  V位置 {:.3}", m[0], m[1], m[2], m[3]));
            }
        }
        if self.tube_time_based {
            // 実CRTのH幅/H位置/V幅/V位置つまみに相当する。スライダーにして
            // 「回して合わせる」操作にしている。
            //
            // 絵の内容から自動で中央へ寄せる方法は採らない。幾何が内容に依存して
            // しまい、「幾何は同期信号だけで決まる」という原則が崩れる。実CRTの
            // H位置もモードごとに一度合わせる固定値であって、絵に追従はしない。
            // 帯域ごとに保存されるので一度合わせれば以後は再現される。
            if MOBILE {
                let mut ch = false;
                theme::align_sliders(ui);
                ui.horizontal(|ui| {
                    theme::label_col(ui, "H幅");
                    ch |= ui.add(mon_slider(&mut self.mon[0], 0.2..=2.0))
                        .on_hover_text("1HSYNC周期のうち管面に出る割合。\n\
                                        1.0で帰線期間まで全部見える")
                        .changed();
                });
                ui.horizontal(|ui| {
                    theme::label_col(ui, "H位置");
                    ch |= crate::soft_keyboard::ascii(ui, |ui| ui.add(mon_slider(&mut self.mon[1], -0.5..=0.5)))
                        .on_hover_text("右へ動かすと絵が右へ動く。\n\
                                        信号は左右非対称(バックポーチが長い)なので、\n\
                                        0だと絵が右に寄る(負の値で左へ戻す)")
                        .changed();
                });
                ui.horizontal(|ui| {
                    theme::label_col(ui, "V幅");
                    ch |= ui.add(mon_slider(&mut self.mon[2], 0.2..=2.0))
                        .on_hover_text("1VSYNC周期のうち管面に出る割合")
                        .changed();
                });
                ui.horizontal(|ui| {
                    theme::label_col(ui, "V位置");
                    ch |= crate::soft_keyboard::ascii(ui, |ui| ui.add(mon_slider(&mut self.mon[3], -0.5..=0.5)))
                        .on_hover_text("右へ動かすと絵が下へ動く")
                        .changed();
                });
                if ch {
                    self.fit_full_next = false;
                    self.mark_settings_dirty();
                }
            }
            // 有効映像が管面のどれだけを占めるか。モードごとに違って当然で、
            // 15kHzはラインの0.842を占めるので大きく、31kHzは0.696なので小さい
            // 絵の範囲は管面の幾何と同じ「span_* と active_* を合わせた範囲」。
            // span_* だけだと暗い部分を落とし、XGA が 90% x 75% と出ていた
            let (aw, ah) = {
                let st = self.shared.stats.lock().unwrap();
                let r = geometry::union_rect(
                    (st.span_x as u32, st.span_y as u32, st.span_w as u32, st.span_h as u32),
                    (st.active_x as u32, st.active_y as u32,
                     st.active_w as u32, st.active_h as u32));
                (r.2 as f32, r.3 as f32)
            };
            if let Some(m) = self.shared.mode.lock().unwrap().as_ref() {
                if m.htotal > 0 && m.vtotal > 0 && aw > 0.0 {
                    let fw = aw / m.htotal as f32 / self.mon[0].max(0.01) * 100.0;
                    // 縦はスロット目盛り。1ラインが何スロットを占めるかは
                    // 織り込みの有無で変わる(mflags bit0)
                    let k = if m.mflags & 0x0001 != 0 { 1.0 } else { 2.0 };
                    let vt = m.vtotal as f32 * k;
                    let fh = ah / vt / self.mon[2].max(0.01) * 100.0;
                    ui.weak(format!("有効映像は管面の {fw:.0}% x {fh:.0}%"));
                }
            }
        } else if MOBILE {
            ui.horizontal(|ui| {
                ui.monospace("H位置");
                let mut c = (self.window[0] + self.window[1]) * 0.5;
                let mut w = self.window[1] - self.window[0];
                let a = ui.add(egui::DragValue::new(&mut c).speed(0.002).range(0.0..=1.0)
                               .fixed_decimals(3));
                ui.monospace("H幅");
                let b = ui.add(egui::DragValue::new(&mut w).speed(0.002).range(0.05..=1.0)
                               .fixed_decimals(3));
                if a.changed() || b.changed() {
                    self.window[0] = (c - w * 0.5).clamp(-0.5, 1.5);
                    self.window[1] = self.window[0] + w;
                    self.mark_settings_dirty();
                }
            });
            ui.horizontal(|ui| {
                ui.monospace("V位置");
                let mut c = (self.window[2] + self.window[3]) * 0.5;
                let mut h = self.window[3] - self.window[2];
                let a = ui.add(egui::DragValue::new(&mut c).speed(0.002).range(0.0..=1.0)
                               .fixed_decimals(3));
                ui.monospace("V幅");
                let b = ui.add(egui::DragValue::new(&mut h).speed(0.002).range(0.05..=1.0)
                               .fixed_decimals(3));
                if a.changed() || b.changed() {
                    self.window[2] = (c - h * 0.5).clamp(-0.5, 1.5);
                    self.window[3] = self.window[2] + h;
                    self.mark_settings_dirty();
                }
            });
        }
    }

    /// 回転・管面比・枠・余白・補間
    fn shape_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            // 縦画面のゲーム(ドラゴンスピリット等)向け
            ui.monospace("回転");
            let mut rot = self.rotate;
            egui::ComboBox::from_id_salt("rotate")
                .width(72.0)
                .selected_text(["0°", "90°", "180°", "270°"][rot as usize])
                .show_ui(ui, |ui| {
                    for (i, t) in ["0°", "90°", "180°", "270°"].iter().enumerate() {
                        ui.selectable_value(&mut rot, i as u32, *t);
                    }
                });
            if rot != self.rotate {
                self.set_rotation(rot);
            }
        });
        ui.horizontal(|ui| {
            // 管面(表示領域)の縦横比。実際のCRTと同じで、ドット数ではなく
            // 管面の形が表示を決める。4:3 にすれば 512x256 でも 768x512 でも
            // 同じ形に映る。
            ui.monospace("管面");
            let cur = self.tube_aspect;
            let mut sel = cur;
            let name = |a: f32| -> &'static str {
                if a <= 0.0 { "そのまま" }
                else if (a - 4.0 / 3.0).abs() < 0.01 { "4:3" }
                else if (a - 1.0).abs() < 0.01 { "1:1" }
                else if (a - 16.0 / 9.0).abs() < 0.01 { "16:9" }
                else { "任意" }
            };
            egui::ComboBox::from_id_salt("tube")
                .width(96.0)
                .selected_text(name(cur))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut sel, 0.0, "そのまま");
                    ui.selectable_value(&mut sel, 4.0 / 3.0, "4:3");
                    ui.selectable_value(&mut sel, 1.0, "1:1");
                    ui.selectable_value(&mut sel, 16.0 / 9.0, "16:9");
                });
            if sel != cur {
                self.tube_aspect = sel;
                self.mark_settings_dirty();
            }
            if self.mon_key == MON_KEY_NTSC && self.tube_time_based {
                ui.weak(format!("NTSCは規格の画素比 {:.3}", self.tube_aspect_eff()))
                    .on_hover_text("コンポジット/S端子は画素の形が規格で決まるので、\n\
                                    ここの設定ではなく、初期の窓(ビデオデッキと\n\
                                    同じ範囲)を 720サンプル×480ライン = 4:3 で\n\
                                    映した形に固定する。H幅/V幅は実機の振幅\n\
                                    つまみと同じく、絵を伸び縮みさせる");
            }
        });
        ui.horizontal(|ui| {
            // モニタの枠。実在モニタのイラストの開口部に管面をはめる。
            // 実機のCRTと同じで「管面の形が表示を決める」ので、管面モデルの
            // 映像はそのまま開口部に入る。
            ui.monospace("枠");
            let cur = self.bezel.clone();
            let mut sel = cur.clone();
            let name = |k: &str| -> String {
                if k.is_empty() { "なし".into() }
                else { bezel::by_key(k).map_or_else(|| k.to_string(),
                                                   |b| b.label.to_string()) }
            };
            egui::ComboBox::from_id_salt("bezel")
                .width(150.0)
                .selected_text(name(&cur))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut sel, String::new(), "なし");
                    for b in bezel::BEZELS {
                        ui.selectable_value(&mut sel, b.key.to_string(), b.label);
                    }
                });
            if sel != cur {
                self.bezel = sel;
                self.bezel_tex = None;   // 幅が同じでも作り直す
                self.mark_settings_dirty();
            }
            // 選択は保ったまま出し入れする。機種を選び直さずに見比べられる
            let mut on = !self.bezel_off;
            if ui.checkbox(&mut on, "表示")
                .on_hover_text("筐体の枠を出し入れします (B キー)")
                .changed()
            {
                self.bezel_off = !on;
                self.mark_settings_dirty();
            }
        });
        ui.horizontal(|ui| {
            // 管面の外(窓と管面の縦横比が違うと余る領域)の描き方
            ui.monospace("余白");
            let mut sel = self.letterbox;
            egui::ComboBox::from_id_salt("letterbox")
                .width(96.0)
                .selected_text(sel.label())
                .show_ui(ui, |ui| {
                    for s in letterbox::Style::ALL {
                        ui.selectable_value(&mut sel, s, s.label());
                    }
                })
                .response
                .on_hover_text("管面の外に描くもの。\n\
                                斜線: 映像ではない場所であることだけを示す\n\
                                計測帯: 管面の辺にドット座標の目盛りを打ち、\n\
                                空いた帯にモードと表示倍率を出す");
            if sel != self.letterbox {
                self.letterbox = sel;
                self.mark_settings_dirty();
            }
        });
        ui.horizontal(|ui| {
            // 拡大時の補間。sharp-bilinear は非整数倍でもドット幅が不揃いに
            // ならず、かつ全体がぼやけない。高解像度モニタ向けの既定。
            ui.monospace("補間");
            let mut f = self.filter;
            egui::ComboBox::from_id_salt("filter")
                .width(120.0)
                .selected_text(["ニアレスト", "バイリニア", "sharp-bilinear"][f as usize])
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut f, 0, "ニアレスト");
                    ui.selectable_value(&mut f, 1, "バイリニア");
                    ui.selectable_value(&mut f, 2, "sharp-bilinear");
                });
            if f != self.filter {
                self.filter = f;
                self.mark_settings_dirty();
            }
        });
    }

    /// 伝送形式(RGB888 / RGB555 …)。帯域に直に効くので「通信」ページに置く
    fn pixfmt_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            // 伝送形式。RGB888 は 3B/px で帯域は 1.5 倍だが、
            // X68000 の 65536色モードのように元が5bitを超える階調を
            // 持つ場合に丸めが乗らない。RGB555 は 2B/px で帯域が軽い。
            // ゲートウェアは実行時に切り替えるので再ビルドは要らない。
            ui.monospace("伝送形式");
            let mut f = self.tune_pixfmt;
            // 帯域を減らす形式(YCC422 / CVBS8)は対応しているボードにだけ出す
            let compact = self.board_compact();
            egui::ComboBox::from_id_salt("pixfmt")
                .selected_text(pixfmt_name(f as u8))
                .show_ui(ui, |ui| {
                    for v in [protocol::PIXFMT_RGB888, protocol::PIXFMT_RGB555,
                              protocol::PIXFMT_YC8] {
                        ui.selectable_value(&mut f, v as i32, pixfmt_name(v));
                    }
                    if compact {
                        for v in [protocol::PIXFMT_YCC422, protocol::PIXFMT_CVBS8] {
                            ui.selectable_value(&mut f, v as i32, pixfmt_name(v));
                        }
                    }
                });
            if f != self.tune_pixfmt {
                self.tune_pixfmt = f;
                // 選んだ形式は Viewer が覚え、ボードを掴むたびに送り直す
                self.remember_user_regs(&[(protocol::CFG_KEY_PIXFMT, f as u32)]);
                self.send_cfg(protocol::CFG_KEY_PIXFMT, f as u32);
            }
        });
    }

    /// ドット復元とにじみ軽減。伝送形式は「通信」ページ(`pixfmt_ui`)
    fn dot_restore_ui(&mut self, ui: &mut egui::Ui) {
        let pll = self.dot_pll();
        let original = self.dot_settings(pll);
        let mut dots = original;
        use crate::dots::Mode;
        let rgb_input = matches!(
            self.input_port,
            profiles::Port::Rgb21 | profiles::Port::Rgb15
        );
        if rgb_input && self.maybe_x68000() {
            group(ui, "768 / 512 ドットの自動判別", |ui| {
                if ui.checkbox(&mut self.dots512, "有効")
                    .on_hover_text("31.5kHz の 768×512 と 512×512 は同期が同じなので、画素から\n\
                                    見分けます。分周は 1104 に固定し、512 ドットの画面は\n\
                                    Viewer で復元します。分周を手で変えるときは切ります。")
                    .changed()
                {
                    self.mark_settings_dirty();
                }
                let frame = self.shared.latest_frame();
                let v = frame.as_ref().and_then(|f| f.dots512_verdict);
                match (self.dots512, v) {
                    (false, _) => {}
                    (true, None) => { ui.small("31.5kHz の X68000 の画面で働きます。"); }
                    (true, Some(v)) => {
                        let now = if frame.is_some_and(|f| f.dots512.is_some()) {
                            "512ドット(復元中)"
                        } else {
                            "768ドット(そのまま)"
                        };
                        ui.label(format!("判定　{now}"));
                        ui.small(format!("判定値 {:.3}(512 は 0.10 未満、768 は 0.20 超)　輪郭 {} 列",
                                         v.score(), v.cols));
                    }
                }
            });
            ui.add_space(6.0);
        }
        if rgb_input {
            group(ui, "ドット復元", |ui| {
                let available = self.shared.mode.lock().unwrap().as_ref().is_some_and(|m| {
                    m.htotal > 0
                        && m.htotal % 2 == 0
                        && matches!(m.pixfmt, protocol::PIXFMT_RGB888 | protocol::PIXFMT_RGB555)
                });
                ui.add_space(3.0);
                ui.add_enabled_ui(self.auto.is_none(), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("倍率")
                            .on_hover_text("元の1ドットあたりのサンプル数を選びます。");
                        ui.selectable_value(&mut dots.mode, Mode::Off, "オフ");
                        for (mode, label) in [
                            (Mode::Auto, "自動"),
                            (Mode::Two, "2倍"),
                            (Mode::Four, "4倍"),
                        ] {
                            ui.add_enabled_ui(available && pll % mode.stride() as u32 == 0, |ui| {
                                ui.selectable_value(&mut dots.mode, mode, label);
                            });
                        }
                    });
                    if pll == 1368 {
                        ui.small("MSX（PLL 1368）は256ドットで4倍、512ドットで2倍。");
                    } else {
                        ui.small("1ドットにつき1サンプルのときはオフにします。");
                    }
                    if matches!(dots.mode, Mode::Two | Mode::Four) {
                        ui.add_space(5.0);
                        let n = dots.mode.stride() as u32;
                        dots.phase = dots.phase.clamp(1, n);
                        ui.horizontal(|ui| {
                            ui.label("採用位置");
                            for i in 1..=n {
                                ui.selectable_value(&mut dots.phase, i, i.to_string());
                            }
                        });
                    }
                });
                if dots.mode == Mode::Auto {
                    ui.add_space(8.0);
                    let grid = self.shared.latest_frame().and_then(|f| f.grid);
                    if let Some(g) = grid {
                        let phase = match self.auto.as_ref().map(|a| &a.phase) {
                            Some(crate::AutoPhase::Dots(s)) => s.phase,
                            _ => self.tune_phase,
                        };
                        ui.label(format!(
                            "判定　{}倍　採用位置 {}　TVP位相 {}",
                            g.step, g.pos, phase
                        ));
                    } else {
                        ui.small("判定待ち。判定できない間は受信映像を表示します。");
                    }
                    ui.add_space(3.0);
                    if self.dot_scanning() {
                        if let Some(a) = &self.auto {
                            ui.label(&a.note);
                        }
                        if ui.button("中止して位相を戻す").clicked() {
                            self.cancel_scan();
                        }
                    } else {
                        if ui
                            .add_enabled(
                                grid.is_some()
                                    && self.auto.is_none()
                                    && self.gain_run.is_none()
                                    && available
                                    && self.claimed().is_some(),
                                egui::Button::new("位相と採用位置をスキャン"),
                            )
                            .on_hover_text("PLLを固定して32位相を比較します。")
                            .clicked()
                            && let Some(g) = grid
                        {
                            self.start_dot_scan(g.step);
                        }
                        if let Some(msg) = &self.auto_done
                            && msg.starts_with("復元スキャン")
                        {
                            ui.label(msg);
                        }
                        ui.small("細かい文字や縦線のある静止画で実行してください。");
                    }
                }
            });
            ui.add_space(6.0);
        }
        group(ui, "にじみ軽減", |ui| {
            let native = dots.mode == Mode::Off;
            let enabled = if native {
                &mut dots.native_enabled
            } else {
                &mut dots.tail_enabled
            };
            ui.horizontal_wrapped(|ui| {
                if ui.checkbox(enabled, "有効").changed() && native && *enabled && dots.inverse == 0 && dots.native_right==0
                {
                    dots.inverse = settings::default_dot_a();
                }
                if ui
                    .add_enabled(*enabled, egui::Button::new("軽減量の調整を開く…"))
                    .clicked()
                {
                    self.tail_trial.open = true;
                }
            });
            // ボタンの右に置くと、パネルの幅では数値の途中で折り返す
            if native && *enabled {
                ui.monospace(format!("左 {:.3}  右 {:.3}", dots.inverse as f32 / 1000., dots.native_right as f32/1000.));
            }
            ui.small(if native {
                "等倍用・ドット復元がオフでも使えます。"
            } else {
                "復元倍率に合わせて2倍用・4倍用の設定を使います。"
            });
        });
        self.save_dot_changes(pll, original, dots);
        if matches!(
            self.input_port,
            profiles::Port::Rgb21 | profiles::Port::Rgb15
        ) {
            ui.add_space(6.0);
            ui.small(format!(
                "入力{}・機種・PLL値（{}）ごとに自動保存します。",
                self.input_port.number(),
                pll
            ));
        }
    }

    fn interlace_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            // インターレースの残光。
            //
            // インターレースでは毎フレーム半分の行しか来ないのが正常なので、
            // パケットロス用の減衰をそのまま掛けると全行が 100%⇄80% を
            // フィールドレートで往復して面全体がちらつく。既定は 1.00 =
            // 減衰なし(前フィールドの行をそのまま残す = 素直な weave)。
            // 下げるとCRTの残光に近い見え方になる。好みで選べるようにしてある。
            ui.monospace("残光");
            let mut d = self.interlace_decay;
            if ui.add(egui::Slider::new(&mut d, 0.5..=1.0).fixed_decimals(2))
                .on_hover_text("インターレース時に、前のフィールドの行を\n\
                                次のフィールドでどれだけ残すか。\n\
                                1.00 = そのまま残す(チラつき無し)\n\
                                下げるとCRTの残光に近づくがチラつく")
                .changed()
            {
                self.interlace_decay = d;
                *self.shared.interlace_decay.lock().unwrap() = Some(d);
                self.mark_settings_dirty();
            }
        });
        ui.add_space(5.0);
        ui.horizontal(|ui| {
            // インターレースの出し方(assembler::deinterlace)
            ui.monospace("補間方式");
            let mut d = self.deint_mode;
            egui::ComboBox::from_id_salt("deint")
                .selected_text(d.label())
                .show_ui(ui, |ui| {
                    for v in crate::assembler::Deint::ALL {
                        ui.selectable_value(&mut d, v, v.label());
                    }
                })
                .response
                .on_hover_text("織り込み: 2フィールドをそのまま重ねる。動く物は1行おきの縞になる\n\
                                動き適応(簡易): 上下の今の行が変わった所だけ補間する\n\
                                動き適応: 前のフィールドの行自身の動きも見て、縞になっている\n\
                                ぶんだけ直す。静止部分は織り込みのまま\n\
                                Bob(CRT寄り): 常に今のフィールドだけで全高を作る。\n\
                                縦の解像度は半分で、細い横線はちらつく(ブラウン管と同じ)");
            if d != self.deint_mode {
                self.deint_mode = d;
                self.mark_settings_dirty();
            }
        });
        // 補間の状況を見る(調査用。保存しない)
        ui.add_space(4.0);
        ui.indent("deint_debug", |ui| {
            ui.checkbox(&mut self.deint_show_rows, "補間状況をラインごとに表示")
                .on_hover_text("管面の左の計測帯に、ラインごとに 青=織り込みのまま /\n\
                                橙=補間した を出します。補間で目に見えて(16階調以上)\n\
                                変わった画素の数で塗ります。余白が「計測帯」のときだけ。\n\
                                保存しません");
            ui.checkbox(&mut self.deint_tint, "補間状況を画素ごとに表示")
                .on_hover_text("補間で目に見えて(16階調以上)変わった画素に橙を重ねます。\n\
                                保存しません");
        });
    }

    fn fit_buttons(&mut self, ui: &mut egui::Ui, tile_width: Option<f32>) {
        for (label, full) in [("90%", false), ("100%", true)] {
            let button = match tile_width {
                Some(w) => tile_button(ui, w, label, false, true),
                None => ui.button(format!("{label}で合わせる")),
            };
            if button.on_hover_text(format!(
                "映像を管面の {label} に合わせ、中央に配置します。\nF キーで 90% と 100% を切り替えられます。"
            )).clicked() {
                self.fit_geometry(full);
            }
        }
    }

    /// 「画に合わせる」
    pub(crate) fn fit_button_ui(&mut self, ui: &mut egui::Ui) {
        // 縦倍率(と 4:3 / 1.0 / integer scaling)は撤去した。表示の形は
        // 管面が決めるので、ドット数に対する倍率という概念が要らない。
        // 512x256 も 768x512 も、管面を 4:3 にすれば同じ形で映る。
        // ★**ウィンドウの大きさは変えない。** 以前はウィンドウを画の等倍に
        //   合わせるボタンだったが、窓は利用者が決めるもの(#45)。いまは
        //   実CRTの技術者が一度だけつまみを回すのと同じく、管面の幾何を合わせる
        ui.horizontal(|ui| {
            self.fit_buttons(ui, None);
            // ★**既定があるモードでは、その場で戻せるようにする。** 実機の MSX で
            //   周辺色まで含めて合わせてある既定は、黒い画面で「画に合わせる」を押すと
            //   小さくなる。戻すのに「機種」ページまで行くのは不便だった(2026-12-05)
            if let Some(def) = self.mon_default() {
                let differs = self.mon.iter().zip(def.iter()).any(|(a, b)| (a - b).abs() > 1e-4);
                if ui.add_enabled(differs, egui::Button::new("既定に戻す"))
                    .on_hover_text("管面(H幅/H位置/V幅/V位置)を、この機種のこのモードの\n\
                                    既定に戻します。PLL と位相はそのままです")
                    .clicked()
                {
                    self.reset_mon_to_default();
                }
            }
        });
    }
}

/// 管面のつまみ(H幅・H位置・V幅・V位置)のスライダー。
///
/// ★**表示しただけで値を書き換えないこと。** egui のスライダーは既定
///   (`SliderClamping::Always`)だと、描くたびに範囲へ収めるついでに表示の桁
///   (`fixed_decimals(3)`)へ丸めて書き戻す。機種の初期値 0.8418 が映像ページを
///   開いただけで 0.842 になり、読み込んだ値と違うので「合わせた値」として
///   保存され、そのモードが「カスタム」になっていた(2026-12-06)。
///   範囲に収めるのは操作したときだけにする(`Edits`)
fn mon_slider(v: &mut f32, range: std::ops::RangeInclusive<f32>) -> egui::Slider<'_> {
    egui::Slider::new(v, range)
        .fixed_decimals(3)
        .show_value(true)
        .clamping(egui::SliderClamping::Edits)
}

#[cfg(test)]
mod mon_slider_tests {
    use super::*;

    #[test]
    fn drawing_does_not_round_the_value() {
        let mut v: f32 = 0.8418;
        egui::__run_test_ui(|ui| {
            ui.add(mon_slider(&mut v, 0.2..=2.0));
        });
        assert_eq!(v, 0.8418);
    }
}

#[derive(Default)]
pub(super) struct Trial {
    open: bool,
    source: Option<([u8; 6], String, profiles::Port, u32, u8, dots::Grid)>,
    pub(super) capture: bool,
    channel: usize,
    samples: Option<tail::Samples>,
    batch: Vec<tail::Samples>,
    last_frame: Option<u16>,
    started: Option<std::time::Instant>,
    updated: Option<std::time::Instant>,
    undo: Option<settings::DotSettings>,
    message: String,
}

fn tail_slider(ui: &mut egui::Ui, label: &str, value: &mut u8, max: u8) -> bool {
    let mut v = f32::from(*value) / 100.;
    let old = *value;
    ui.horizontal(|ui| {
        ui.label(label);
        ui.spacing_mut().slider_width = (ui.available_width() - 64.).clamp(64., 360.);
        if ui
            .add(
                egui::Slider::new(&mut v, 0.0..=f32::from(max) / 100.)
                    .step_by(0.01)
                    .fixed_decimals(2),
            )
            .changed()
        {
            *value = (v * 100.).round() as u8;
        }
    });
    old != *value
}

// Same tolerance as the original fine-tuning hints, relative to each edge's swing.
const EDGE_TOLERANCE: f32 = 0.04;
const EDGE_TARGET: [f32; 4] = [1., 1., 0., 0.];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EdgeState { Good, Under, Over }

fn edge_state(dot: usize, value: f32) -> EdgeState {
    let target = EDGE_TARGET[dot];
    if value >= target - EDGE_TOLERANCE && value <= target + EDGE_TOLERANCE {
        EdgeState::Good
    } else if (dot < 2 && value > target) || (dot >= 2 && value < target) {
        EdgeState::Over
    } else {
        EdgeState::Under
    }
}

#[test]
fn edge_chart_uses_the_same_tolerance_on_both_sides() {
    for (i, target) in EDGE_TARGET.into_iter().enumerate() {
        for difference in [-0.04, -0.01, 0., 0.01, 0.04] {
            assert_eq!(edge_state(i, target + difference), EdgeState::Good);
        }
        let outward = if i < 2 { 0.05 } else { -0.05 };
        assert_eq!(edge_state(i, target + outward), EdgeState::Over);
        assert_eq!(edge_state(i, target - outward), EdgeState::Under);
    }
}

fn edge_chart(ui: &mut egui::Ui, w: tail::Wave, step: usize) {
    use egui::{Color32, Stroke, pos2};
    let raw = Color32::from_rgb(183, 191, 212);
    let corrected = Color32::from_rgb(68, 220, 205);
    let ideal = Color32::from_rgb(255, 214, 96);
    let over = Color32::from_rgb(255, 104, 104);
    let good = Color32::from_rgb(102, 222, 144);
    let states = std::array::from_fn::<_, 4, _>(|i| edge_state(i, w.corrected[i]));
    let has_over = states.contains(&EdgeState::Over);
    let has_under = states.contains(&EdgeState::Under);
    let (status, color) = match (has_over, has_under) {
        (false, false) => ("許容範囲内", good),
        (true, false) => ("過補正", over),
        (false, true) => ("補正不足", corrected),
        (true, true) => ("過補正と補正不足が混在", over),
    };
    let peak = w.corrected.iter().zip(EDGE_TARGET)
        .map(|(v,t)| (v-t).abs()).fold(0_f32, f32::max);
    ui.strong("輪郭の平均波形");
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(status).strong().color(color));
        ui.small(format!("理想からの最大ずれ {:.1}%", peak * 100.));
    });
    ui.horizontal_wrapped(|ui| {
        for (ink, label) in [(raw, "補正前"), (corrected, "補正後"), (ideal, "理想")] {
            ui.label(egui::RichText::new(label).color(ink).small());
        }
        ui.label(egui::RichText::new(format!("緑帯 ±{:.0}%", EDGE_TOLERANCE*100.)).color(good).small());
    });
    let (r, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 150.), egui::Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, 4., Color32::from_rgb(12, 16, 18));
    let amp = w.raw.iter().chain(&w.corrected)
        .fold(0.65f32, |m, x| m.max((x - 0.5).abs() + 0.06));
    // Coordinates are dot boundaries. Hold each value for one full dot.
    let point = |i: usize, v: f32| {
        pos2(
            r.left() + 5. + (r.width() - 10.) * i as f32 / 4.,
            r.center().y - (v - 0.5) * r.height() / (2. * amp),
        )
    };
    for i in 1..4 {
        let x = point(i, 0.).x;
        p.vline(x, r.y_range(), Stroke::new(1., Color32::from_gray(48)));
    }
    for (i, t) in [(0, 1.), (2, 0.)] {
        p.rect_filled(
            egui::Rect::from_two_pos(point(i, t + EDGE_TOLERANCE), point(i + 2, t - EDGE_TOLERANCE)),
            0., good.gamma_multiply(0.25),
        );
    }
    for (i, &v) in w.corrected.iter().enumerate() {
        let color = if states[i] == EdgeState::Over { over } else { corrected };
        p.rect_filled(
            egui::Rect::from_two_pos(point(i, EDGE_TARGET[i]), point(i + 1, v)),
            0., color.gamma_multiply(0.32),
        );
    }
    for (values, color, width) in [(w.raw, raw, 1.5), (w.corrected, corrected, 2.)] {
        for (i, &v) in values.iter().enumerate() {
            let ink = if color == corrected && states[i] == EdgeState::Over { over } else { color };
            p.line_segment([point(i, v), point(i + 1, v)], Stroke::new(width, ink));
            if i > 0 {
                let lo = v.min(values[i - 1]);
                let hi = v.max(values[i - 1]);
                p.line_segment([point(i, lo), point(i, hi)], Stroke::new(width, color));
                // Only color the part of the vertical step outside the ideal levels.
                if color == corrected {
                    for (a, b) in [(lo, hi.min(-EDGE_TOLERANCE)), (lo.max(1. + EDGE_TOLERANCE), hi)] {
                        if a < b {
                            p.line_segment([point(i, a), point(i, b)], Stroke::new(width, over));
                        }
                    }
                }
            }
        }
    }
    // Draw the reference last so it stays visible even at a perfect match.
    let reference = [point(0, 1.), point(2, 1.), point(2, 0.), point(4, 0.)];
    for pair in reference.windows(2) {
        let n = (pair[0].distance(pair[1]) / 7.).ceil().max(1.) as usize;
        for j in 0..n {
            let pos = |t: f32| pair[0].lerp(pair[1], (j as f32 + t) / n as f32);
            p.line_segment([pos(0.), pos(0.55)], Stroke::new(1.4, ideal));
        }
    }
    ui.small(format!(
        "境界 {}点　平均誤差 {:.2} → {:.2}",
        w.count, w.before, w.after
    ));
    ui.small("明暗差を100%として4ドットの平均波形を判定します。");
    let mut tips = Vec::new();
    match states[2] {
        EdgeState::Under => tips.push("左補正を上げる"),
        EdgeState::Over => tips.push("左補正を下げる"),
        EdgeState::Good => {}
    }
    if step <= 2 {
        match states[1] {
            EdgeState::Under => tips.push("右補正を上げる"),
            EdgeState::Over => tips.push("右補正を下げる"),
            EdgeState::Good => {}
        }
    }
    if !tips.is_empty() { ui.small(format!("微調整の目安　{}",tips.join("・"))); }
}

impl Session {
    fn save_dot_changes(&mut self, pll: u32, original: settings::DotSettings, dots: settings::DotSettings) {
        if original != dots {
            self.dots.insert((self.source_profile.clone(), self.input_port, pll), dots);
            self.mark_settings_dirty();
        }
    }

    pub(super) fn tail_window(&mut self, ctx: &egui::Context) {
        if !self.tail_trial.open {
            return;
        }
        let pll = self.dot_pll();
        let original = self.dot_settings(pll);
        let escape = self.gain_sweep.pending_exit.is_none()
            && ctx.memory(|m| m.focused().is_none())
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let enabled = if original.mode == dots::Mode::Off {
            original.native_enabled
        } else {
            original.tail_enabled
        };
        if escape || !self.show_panel || self.page != Page::Video || !enabled {
            self.tail_trial = Trial::default();
            return;
        }

        let mut dots = original;
        let mut open = true;
        let mut done = false;
        egui::Window::new("にじみ軽減と輪郭の波形")
            .open(&mut open)
            .default_width(480.)
            .default_height(530.)
            .vscroll(true)
            .show(ctx, |ui| {
                self.tail_trial_ui(ui, &mut dots, pll);
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    done = ui.button("閉じる").clicked();
                    ui.small("変更は自動保存されます。閉じると波形解析を停止します。");
                });
            });
        self.save_dot_changes(pll, original, dots);
        if !open || done {
            self.tail_trial = Trial::default();
        }
    }

    fn tail_trial_ui(&mut self, ui: &mut egui::Ui, dots: &mut settings::DotSettings, pll: u32) {
        use std::time::{Duration, Instant};
        let board = self.claimed();
        let frame = self.shared.latest_frame();
        let raw = frame.as_ref().and_then(|f| f.raw_rgb.as_ref());
        let detected = frame.as_ref().and_then(|f| f.grid);
        let rgb_input = matches!(
            self.input_port,
            profiles::Port::Rgb21 | profiles::Port::Rgb15
        );
        let idle = self.auto.is_none() && self.gain_run.is_none() && board.is_some() && rgb_input;
        let trial = &mut self.tail_trial;
        trial.capture = idle;
        let native = dots.mode == dots::Mode::Off;
        let grid = if native {
            Some(tail::NATIVE)
        } else if dots.mode == dots::Mode::Auto {
            detected
        } else {
            dots::Grid::manual(dots.mode.code(dots.phase))
        };
        let Some(grid) = grid else {
            trial.batch.clear();
            trial.started = None;
            ui.small("復元倍率の判定を待っています。");
            return;
        };
        let key = board.map(|m| {
            (
                m,
                self.source_profile.clone(),
                self.input_port,
                pll,
                self.tune_phase,
                grid,
            )
        });
        if trial.source != key {
            *trial = Trial {
                source: key,
                open: true,
                capture: idle,
                ..Default::default()
            };
        }
        let bank = usize::from(grid.step == 4);
        if native {
            ui.label("等倍入力・RGB共通");
            ui.small("1ドットにつき1サンプルの映像用です。先にPLLと位相を合わせてください。");
        } else {
            ui.label(format!("{}倍復元・採用位置 {}", grid.step, grid.pos));
        }
        if !native
            && ui
                .checkbox(
                    &mut dots.tail.individual[bank],
                    "RGBを個別に調整（上級者向け）",
                )
                .changed()
        {
            trial.message.clear();
            trial.undo = None;
        }
        let individual = !native && dots.tail.individual[bank];
        let raw = raw.filter(|r| {
            idle && r.grid == (!native).then_some(grid) && r.format == protocol::PIXFMT_RGB888
        });
        let mut auto = false;
        const FRAMES: usize = 5;
        let busy = trial.started.is_some();
        ui.horizontal_wrapped(|ui| {
            if busy {
                ui.label(format!(
                    "測定中　{} / {} フレーム",
                    trial.batch.len(),
                    FRAMES
                ));
                if ui.button("中止").clicked() {
                    trial.started = None;
                    trial.batch.clear();
                }
                return;
            }
            auto = ui
                .add_enabled(raw.is_some(), egui::Button::new("RGBを自動調整"))
                .clicked();
            if ui.button("既定に戻す").clicked() {
                trial.undo = Some(*dots);
                if native {
                    dots.inverse = settings::default_dot_a();
                    dots.native_right = 0;
                } else {
                    dots.tail.set_rgb(grid, [tail::Coeff::standard(grid); 3]);
                }
                trial.message.clear();
            }
            if ui
                .add_enabled(trial.undo.is_some(), egui::Button::new("元に戻す"))
                .clicked()
            {
                if let Some(old) = trial.undo.take() {
                    if native {
                        dots.inverse = old.inverse;
                        dots.native_right = old.native_right;
                    } else {
                        dots.tail.set_rgb(grid, old.tail.rgb(grid));
                    }
                }
                trial.message.clear();
            }
        });
        if native && auto {
            trial.started = Some(Instant::now());
            trial.last_frame = None;
            trial.message.clear();
        }
        if let Some(start) = trial.started {
            auto = false;
            ui.ctx().request_repaint_after(Duration::from_millis(70));
            if start.elapsed() > Duration::from_secs(3) || !idle {
                trial.started = None;
                trial.batch.clear();
                trial.message = "測定を中止しました。RGB888の映像を確認してください。".into();
            } else if let (Some(r), Some(f)) = (raw, frame.as_ref())
                && trial.last_frame != Some(f.frame_idx)
                && (trial.batch.is_empty()
                    || trial
                        .updated
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(70)))
                && let Ok(samples) = r.tail_samples()
            {
                trial.last_frame = Some(f.frame_idx);
                trial.updated = Some(Instant::now());
                trial.batch.push(samples);
                if trial.batch.len() == FRAMES {
                    trial.started = None;
                    trial.samples = trial.batch.last().cloned();
                    auto = true;
                }
            }
        } else if let Some(r) = raw {
            let interval = Duration::from_millis(180);
            ui.ctx().request_repaint_after(interval);
            if auto || trial.updated.is_none_or(|t| t.elapsed() >= interval) {
                trial.samples = r.tail_samples().ok();
                trial.updated = Some(Instant::now());
            }
        } else {
            trial.samples = None;
            trial.updated = None;
            ui.small("波形表示と自動調整にはRGB888の静止画が必要です。");
        }
        if auto && let Some(samples) = &trial.samples {
            let mut next = *dots;
            let result = if native {
                tail::Samples::estimate_native(
                    &std::mem::take(&mut trial.batch),
                    tail::Native(dots.inverse, dots.native_right),
                )
                .map(|fit| {
                    next.inverse = fit.rgb[0].0;
                    next.native_right = fit.rgb[0].1;
                    (fit.counts, fit.before, fit.after)
                })
            } else {
                let values = dots.tail.rgb(grid);
                let fit = if individual {
                    samples.estimate(values)
                } else {
                    samples.estimate_common(values[0])
                };
                fit.map(|fit| {
                    next.tail.set_rgb(grid, fit.rgb);
                    (fit.counts, fit.before, fit.after)
                })
            };
            match result {
                Ok((counts, before, after)) => {
                    let colors = |measured: bool| {
                        ["R", "G", "B"]
                            .into_iter()
                            .enumerate()
                            .filter(|(i, _)| (counts[*i] > 0) == measured)
                            .map(|(_, n)| n)
                            .collect::<String>()
                    };
                    if *dots != next {
                        trial.undo = Some(*dots);
                        *dots = next;
                        trial.message = format!(
                            "自動調整完了　測定できた色の平均誤差 {:.2} → {:.2}",
                            before, after
                        );
                    } else {
                        trial.message = "自動調整完了　安定した改善が見られないため変更なし".into();
                    }
                    if !individual {
                        trial.message += &format!(
                            "\n{}の境界で評価し、RGB全色に共通の値を適用しています。",
                            colors(true)
                        );
                    } else if !colors(false).is_empty() {
                        trial.message +=
                            &format!("\n{}は測定できず、元の値を維持しました。", colors(false));
                    }
                    if counts[trial.channel] == 0 {
                        trial.channel = counts.iter().position(|&n| n > 0).unwrap_or(0);
                    }
                }
                Err(e) => trial.message = e,
            }
        }
        let changed = if native {
            ui.add_enabled_ui(trial.started.is_none(), |ui| {
                let mut slider = |label: &str, value: &mut u32, max: f32| {
                    let mut a = *value as f32 / 1000.;
                    let changed = ui
                        .add(
                            egui::Slider::new(&mut a, 0.0..=max)
                                .fixed_decimals(3)
                                .text(label),
                        )
                        .changed();
                    if changed {
                        *value = (a * 1000.).round() as u32;
                    }
                    changed
                };
                let left = slider("左補正", &mut dots.inverse, 0.9);
                let right = rgb_input && slider("右補正", &mut dots.native_right, 0.45);
                left || right
            })
            .inner
        } else {
            let mut values = dots.tail.rgb(grid);
            if individual {
                ui.horizontal_wrapped(|ui| {
                    ui.label("微調整");
                    for (i, n) in ["R", "G", "B"].into_iter().enumerate() {
                        ui.selectable_value(&mut trial.channel, i, n);
                    }
                });
            } else {
                ui.label("RGB共通");
            }
            let k = &mut values[if individual { trial.channel } else { 0 }];
            let mut changed = tail_slider(ui, "左補正", &mut k.0, 80);
            if grid.step == 2 {
                changed |= tail_slider(ui, "右補正", &mut k.1, 45);
            }
            dots.tail.set_rgb(grid, values);
            changed
        };
        if changed {
            trial.message.clear();
        }
        if !trial.message.is_empty() {
            ui.label(&trial.message);
        }
        ui.small(if native && !rgb_input {
            "左右の調整と波形測定はRGB入力で利用できます。"
        } else if native {
            "左補正で輪郭の右に残る色を、右補正で左のにじみを抑えます。自動調整では静止画を5フレーム測定します。"
        } else if grid.step == 2 {
            "左補正で輪郭の右に残る色を、右補正で左のにじみを抑えます。"
        } else {
            "4倍復元では左隣のサンプルだけを使い、右へのにじみを抑えます。"
        });
        if native {
            ui.small("波形は最新の測定分です。自動調整は色ごとの誤差も検証します。");
        }
        if let Some(samples) = trial.batch.last().or(trial.samples.as_ref()) {
            let wave = if native {
                samples.common_wave(tail::Native(dots.inverse, dots.native_right))
            } else if individual {
                samples.wave(trial.channel, dots.tail.rgb(grid)[trial.channel])
            } else {
                samples.common_wave(dots.tail.rgb(grid)[0])
            };
            if let Some(w) = wave {
                edge_chart(ui, w, grid.step);
            } else {
                ui.small("測定に使える境界が不足しています。白黒の文字や縦線を表示してください。");
            }
        }
        if native {
            return;
        }
        ui.small(format!(
            "{}倍用の共通値と個別値は別々に自動保存されます。",
            grid.step
        ));
    }
}

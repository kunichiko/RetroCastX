//! 録画の操作(パネルの「出力・連携」)と、画面側から見た録画の始めと終わり。
//!
//! 録画そのものは record.rs。ここは保存先とファイル名を決め、始めて、止めて、
//! 終わったことを知らせる。

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;
use record_os::EXT;

/// 保存先。`set` は設定の値で、空なら「ムービー」(Windows は「ビデオ」)の中の RetroCastX
fn dir_of(set: &str) -> PathBuf {
    if !set.is_empty() {
        return set.into();
    }
    videos().join("RetroCastX")
}

/// OS の「ムービー」/「ビデオ」のフォルダ
#[cfg(target_os = "macos")]
fn videos() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Movies")
}

/// 場所は変えられるので、OS に聞く(OneDrive や別のドライブのことがある)
#[cfg(windows)]
fn videos() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: 返った文字列は写してから、決まりどおり CoTaskMemFree で返す
    let known = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok().and_then(|p| {
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        })
    };
    known.map_or_else(
        || PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Videos"),
        PathBuf::from)
}

/// ファイル名に使う、いまの日時(この PC の時刻)
fn stamp() -> String {
    #[cfg(unix)]
    let [y, mo, d, h, mi, s] = {
        // SAFETY: time は現在時刻を返すだけ。localtime_r は渡した t を読み tm に書く
        let tm = unsafe {
            let t = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            tm
        };
        [tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec]
    };
    #[cfg(windows)]
    let [y, mo, d, h, mi, s] = {
        // SAFETY: 渡した SYSTEMTIME に書くだけ
        let t = unsafe {
            let mut t = std::mem::zeroed();
            windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
            t
        };
        [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond]
    };
    format!("{y:04}-{mo:02}-{d:02} {h:02}.{mi:02}.{s:02}")
}

/// `dir` の中の、まだ無いファイル名(2つの窓で同時に録り始めても重ならないように)
fn free_path(dir: &Path, base: &str) -> PathBuf {
    (1..).map(|n| match n {
        1 => dir.join(format!("{base}.{EXT}")),
        n => dir.join(format!("{base}-{n}.{EXT}")),
    }).find(|p| !p.exists()).unwrap()
}

/// 1:05 / 1:02:03
fn clock_text(ms: u64) -> String {
    let s = ms / 1000;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// 表示用の場所。macOS はホームのフォルダを `~` に縮める(Windows には無い書き方)
fn short(p: &Path) -> String {
    #[cfg(target_os = "macos")]
    if let Some(r) = std::env::var_os("HOME").and_then(|h| p.strip_prefix(h).ok()) {
        return format!("~/{}", r.display());
    }
    p.display().to_string()
}

impl Session {
    fn start_recording(&mut self) {
        let dir = dir_of(&self.record_dir);
        let started = std::fs::create_dir_all(&dir)
            .map_err(|e| format!("{}: {e}", short(&dir)))
            .and_then(|()| record::Recorder::start(self.shared.clone(), record::Opts {
                path: free_path(&dir, &format!("RetroCastX {}", stamp())),
                size: (self.record_size[0] as u32, self.record_size[1] as u32),
                codec: record_os::Codec::DEFAULT,
            }));
        match started {
            Ok(r) => self.recording = Some(r),
            Err(e) => self.toasts.notice(format!("録画できませんでした: {e}")),
        }
    }

    /// 描き方を録画へ渡し、終わっていれば片付ける。`tick` から毎周呼ぶ
    pub(crate) fn tick_recording(&mut self) {
        let (params, blank) = (self.render_params(), self.mode_switch.blanking() || self.no_signal());
        let Some(r) = &self.recording else { return };
        r.note_view(params, blank);
        // 録画のスレッドが終わるのは、止めたときか失敗したとき
        if r.done() {
            self.finish_recording();
        }
    }

    /// 止めて、ファイルを閉じ終わるまで待つ
    pub(crate) fn finish_recording(&mut self) {
        let Some(r) = self.recording.take() else { return };
        let (path, c) = (r.path.clone(), r.counters.clone());
        match r.finish() {
            Ok(len) => {
                let lost = c.dropped.load(Ordering::Relaxed);
                let text = format!("録画しました: {}({})", short(&path), clock_text((len * 1000.0) as u64));
                eprintln!("{text}  {} 枚(黒 {})  捨てた {lost}  届かなかった {}",
                          c.written.load(Ordering::Relaxed), c.black.load(Ordering::Relaxed),
                          c.missing.load(Ordering::Relaxed));
                self.toasts.info(text);
                if lost > 0 {
                    self.toasts.notice(format!("この PC の処理が追いつかず、{lost} コマ抜けました"));
                }
                self.recorded = Some(path);
            }
            Err(e) => {
                eprintln!("録画に失敗しました: {e}");
                self.toasts.notice(format!("録画に失敗しました: {e}"));
            }
        }
    }

    /// 録画の時間と大きさ、抜けたコマの数。録画していなければ何も出さない
    fn recording_status(&self, ui: &mut egui::Ui) {
        let Some(r) = &self.recording else { return };
        let c = &r.counters;
        let ms = c.len_ms.load(Ordering::Relaxed);
        let text = if r.stopping() {
            "● 保存しています…".to_string()
        } else if ms == 0 {
            "● 録画の準備中…".to_string()
        } else {
            // 5秒ごとに書き足されるので、大きさは少し遅れて増える
            match std::fs::metadata(&r.path).map_or(0, |m| m.len()) / 1_000_000 {
                0 => format!("● 録画中 {}", clock_text(ms)),
                mb => format!("● 録画中 {}  {mb} MB", clock_text(ms)),
            }
        };
        ui.label(egui::RichText::new(text).size(13.0).color(theme::AMBER));
        let lost = c.dropped.load(Ordering::Relaxed);
        if lost > 0 {
            ui.label(egui::RichText::new(format!("抜け {lost}")).size(11.0).color(theme::AMBER))
                .on_hover_text("この PC の処理が追いつかず、録れなかったコマの数。\n\
                                大きさを小さくすると減ります");
        }
    }

    /// 録画中に、「出力・連携」以外のページの上に出す行。「出力・連携」では録画ボタンが
    /// そのまま停止になり、状態もその下に出るので、ここには出さない
    pub(crate) fn recording_row(&mut self, ui: &mut egui::Ui) {
        if self.page == panel::Page::Output { return }
        let Some(r) = &self.recording else { return };
        ui.add_space(4.0);
        let row = egui::vec2(ui.available_width(), 30.0);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if panel::tile_button(ui, 88.0, "録画を停止", true, !r.stopping()).clicked() {
                r.stop();
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                self.recording_status(ui);
            });
        });
    }

    /// 「出力・連携」の「録画」
    pub(crate) fn record_ui(&mut self, ui: &mut egui::Ui) {
        let busy = self.recording.is_some();
        let before = self.record_size;
        ui.horizontal(|ui| {
            if let Some(rec) = &self.recording {
                let r = panel::tile_button(ui, 110.0, "■ 録画を停止", true, !rec.stopping());
                // 開始をダブルクリックしたときの2回目で止めない
                if r.clicked() && !r.double_clicked() {
                    rec.stop();
                }
            } else if panel::tile_button(ui, 110.0, "● 録画を開始", false, self.receiving_video())
                .on_hover_text("仮想CRTの管面と音声を動画に録ります。\n\
                                コマの間隔は元の信号のまま(55Hz なら 55Hz)です。\n\
                                パネルや枠は写りません。音量とミュートも関係しません")
                .clicked()
            {
                self.start_recording();
            }
            ui.add_enabled_ui(!busy, |ui| {
                size_combo(ui, "record_size", &mut self.record_size)
                    .on_hover_text("動画の画素数。映像の解像度が途中で変わっても、この大きさのまま\n\
                                    管面を収めます(余りは黒)。\n\
                                    縦画面のゲームは「4:3 縦長」から選んでください");
            });
        });
        // 録画中は大きさを変えられないので出さない
        if !busy && self.receiving_video() {
            let aspect = cleanout::display_aspect(self.shown_tube_aspect(), self.rotate);
            direction_hint(ui, aspect, "動画", &mut self.record_size);
        }
        if self.record_size != before {
            self.mark_settings_dirty();
        }
        // ボタンのすぐ下。録画中は状態、録り終えたらそのファイル名
        if self.recording.is_some() {
            ui.horizontal(|ui| self.recording_status(ui));
        } else if let Some(p) = &self.recorded {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            ui.add(egui::Label::new(egui::RichText::new(format!("直前: {name}")).size(11.0).weak())
                .truncate());
        }
        let dir = dir_of(&self.record_dir);
        ui.horizontal(|ui| {
            theme::label_col(ui, "保存先");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("開く").on_hover_text("保存先のフォルダを開きます").clicked()
                    && !userprof::reveal(&dir)
                {
                    self.toasts.notice("フォルダを開けませんでした");
                }
                if ui.add_enabled(self.file_dialog.is_none(), egui::Button::new("変更…")).clicked() {
                    let pick = userprof::pick_folder(ui.ctx(), "録画の保存先", &dir);
                    self.file_dialog = Some((pick, FileJob::RecordDir));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(short(&dir)).size(11.5)).truncate())
                        .on_hover_text(dir.display().to_string());
                });
            });
        });
    }
}

impl App {
    /// 窓が全部隠れている周にも、録画中の窓だけは `tick` を回す。モードの追従
    /// (PLL・管面・黒画面)が止まると、隠している間に切り替わった絵が崩れて残る。
    ///
    /// ★**次の周は 50ms 後に頼む。** egui は頼んだ時間から1フレーム分を引くので、
    ///   8ms だと 0 になって待たずに回り続ける(`logic` の毎秒 1900 周)
    pub(crate) fn keep_recording(&mut self, ctx: &egui::Context) {
        let mut any = false;
        for s in self.sessions.iter_mut().filter(|s| s.recording.is_some()) {
            s.tick(ctx);
            any = true;
        }
        if any {
            // 描かない周でもテクスチャの転送は溜まるので、流しておく
            if let Some(rs) = &self.render_state {
                rs.queue.submit([]);
            }
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_do_not_collide() {
        let d = std::env::temp_dir().join(format!("rcx-rec-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(free_path(&d, "a"), d.join(format!("a.{EXT}")));
        std::fs::write(d.join(format!("a.{EXT}")), b"").unwrap();
        assert_eq!(free_path(&d, "a"), d.join(format!("a-2.{EXT}")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn clock_text_carries() {
        assert_eq!(clock_text(65_400), "1:05");
        assert_eq!(clock_text(3_723_000), "1:02:03");
    }

    /// 配信窓と同じ一覧を使うので、どれもエンコーダが受けられる大きさであること
    #[test]
    fn every_preset_can_be_recorded() {
        for (_, s) in cleanout::presets() {
            assert!(record::parse_size(&format!("{}x{}", s[0], s[1])).is_some(), "{s:?}");
        }
    }

    /// 文字 `text` を含む部品の真ん中
    fn find(shapes: &[egui::epaint::ClippedShape], text: &str) -> Option<egui::Pos2> {
        fn walk(s: &egui::Shape, text: &str) -> Option<egui::Pos2> {
            match s {
                egui::Shape::Vec(v) => v.iter().find_map(|s| walk(s, text)),
                egui::Shape::Text(t) if t.galley.text().contains(text) =>
                    Some(t.visual_bounding_rect().center()),
                _ => None,
            }
        }
        shapes.iter().find_map(|s| walk(&s.shape, text))
    }

    /// パネルのボタンを押して録り、止めて、ファイルになるところまで。アプリ内デモの
    /// ボードを使う。GPU と OS のエンコーダが要るので、手元で実行する:
    /// `cargo test --release record_from_panel -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn record_from_panel() {
        let tmp = std::env::temp_dir().join(format!("rcx-panel-{}", std::process::id()));
        // SAFETY: この試験だけを名指しで動かす。設定を実際の置き場所に書かないため
        unsafe { std::env::set_var("XDG_CONFIG_HOME", tmp.join("cfg")) };
        let demo = retrocastx_devsim::embed::Embedded::start(launcher::DEMO_NAME, launcher::DEMO_MAC)
            .unwrap();
        let mut cfg = settings::Settings::default();
        cfg.record_dir = tmp.join("動画").display().to_string();
        cfg.record_size = [640.0, 480.0];
        let mut audio = audio_opts(&cfg, &CliOverrides::default());
        audio.enabled = false;
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        install_cjk_font(&ctx);
        let mut s = Session::new(0, &ctx, None, 0, Some(demo.addr.to_string()),
            Some(launcher::DEMO_MAC), "127.0.0.1".into(), false, 1.0, 1.0, audio, cfg, None);
        assert!(s.rx_error.is_none(), "{:?}", s.rx_error);
        s.page = panel::Page::Output;
        let t0 = std::time::Instant::now();
        let mut frame = |s: &mut Session, events: Vec<egui::Event>| {
            std::thread::sleep(Duration::from_millis(16));
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 900.0))),
                time: Some(t0.elapsed().as_secs_f64()),
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                s.tick(ui.ctx());
                s.panel_ui(ui);
            });
            out.shapes
        };
        let click = |s: &mut Session, frame: &mut dyn FnMut(&mut Session, Vec<egui::Event>)
                         -> Vec<egui::epaint::ClippedShape>, text: &str| {
            let shapes = frame(s, vec![]);
            let pos = find(&shapes, text).unwrap_or_else(|| panic!("「{text}」が無い"));
            for pressed in [true, false] {
                frame(s, vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
        };
        while !(s.receiving_video() && !s.mode_switch.blanking()) {
            assert!(t0.elapsed().as_secs() < 10, "映像が来ない");
            frame(&mut s, vec![]);
        }
        for round in 0..2 {
            click(&mut s, &mut frame, "● 録画を開始");
            assert!(s.recording.is_some());
            // 1回目は同じボタンで、2回目は別のページの上の行で止める
            if round == 1 {
                s.page = panel::Page::Audio;
            }
            let t = std::time::Instant::now();
            while t.elapsed().as_secs() < 3 {
                frame(&mut s, vec![]);
            }
            let shapes = frame(&mut s, vec![]);
            assert!(find(&shapes, "● 録画中 0:0").is_some());
            click(&mut s, &mut frame, "録画を停止");
            let t = std::time::Instant::now();
            while s.recording.is_some() {
                assert!(t.elapsed().as_secs() < 5, "閉じ終わらない");
                frame(&mut s, vec![]);
            }
            let p = s.recorded.take().expect("ファイルになっていない");
            println!("{round}: {} {} バイト", p.display(), std::fs::metadata(&p).unwrap().len());
            assert!(s.shared.frame_tap.lock().unwrap().is_none());
            s.page = panel::Page::Output;
        }
        // 用意の間に止めても終わり、空のファイルを残さない
        let count = || std::fs::read_dir(tmp.join("動画")).unwrap().count();
        assert_eq!(count(), 2);
        s.start_recording();
        s.recording.as_ref().unwrap().stop();
        s.finish_recording();
        assert_eq!(count(), 2);
        // 録画中に窓を閉じても、ファイルを閉じてから終わる
        s.start_recording();
        let t = std::time::Instant::now();
        while t.elapsed().as_secs() < 2 {
            frame(&mut s, vec![]);
        }
        s.on_close();
        assert!(s.recorded.is_some());
        // 書けない場所なら始めない・失敗として片付ける
        s.record_dir = "/System/だめ".into();
        s.start_recording();
        assert!(s.recording.is_none());
    }
}

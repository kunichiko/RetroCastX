//! iOS のソフトウェアキーボードの種類を、入力欄に合わせて選ぶ。
//!
//! ★**winit の iOS の入力欄は、日本語入力の「変換中の文字」を受け取れない。**
//!   winit 0.30 のビューは `UIKeyInput`(確定した文字だけを受ける)しか実装して
//!   おらず、キーボードの種類の指定(`set_ime_purpose`)も無視する。そのため
//!   日本語キーボードが出ると、数字も英字も入れられなかった。
//! ★**Return も届いていなかった。** iOS は改行を文字 "\n" として渡してくるが、
//!   egui-winit は制御文字として捨てるので、欄を確定して閉じられなかった。
//!
//! winit には手を入れず、ビューのクラスへ外からメソッドを足す(ios_scene.rs と
//! 同じ考え方)。UIKit は欄に入ったときに `keyboardType` を聞きに来る。
//!
//! **0以上の数値欄(DragValue・Slider)とIPアドレスは何も書かなくてよい。** 数が
//! 多いので、印の無い欄は数字パッドにする。英字や負の値を打つ欄だけ `ascii` で囲む。

use eframe::egui;

/// 欄に打つ文字の種類
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// 0以上の数。数字と小数点だけのパッド(**マイナスと Return は無い。**
    /// 欄の外を触れば閉じて確定する)
    Number,
    /// 英数字と記号
    Ascii,
}

fn mark_id() -> egui::Id {
    egui::Id::new("soft-keyboard-kind")
}

/// `f` の中の欄に入力するときは英語キーボードを出す。
///
/// 入力中かどうかは Response ではなく IME の出力で見る。Slider の数値欄は中に
/// 隠れていて、返ってくる Response の has_focus では分からない
pub fn ascii<R>(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let editing = |ui: &egui::Ui| ui.ctx().output(|o| o.ime.is_some());
    let before = editing(ui);
    let r = f(ui);
    if !before && editing(ui) {
        ui.ctx().data_mut(|d| d.insert_temp(mark_id(), Kind::Ascii));
    }
    r
}

/// このフレームの印を取り出す。文字の入力中でなければ None
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
fn take_kind(ctx: &egui::Context) -> Option<Kind> {
    let marked = ctx.data_mut(|d| {
        let kind = d.get_temp::<Kind>(mark_id());
        d.remove::<Kind>(mark_id());
        kind
    });
    ctx.output(|o| o.ime.is_some()).then(|| marked.unwrap_or(Kind::Number))
}

#[cfg(target_os = "ios")]
pub use ios::{fix_events, install};

#[cfg(target_os = "ios")]
mod ios {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use eframe::egui;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{ffi, msg_send, sel};
    use objc2_foundation::NSString;

    use super::Kind;

    // UIKeyboardType の値
    const ASCII_CAPABLE: isize = 1;
    /// ★NumbersAndPunctuation(2) は使えない。日本語キーボードの数字面が出てしまい、
    ///   押した数字が届かない(iOS 27.2 のシミュレータで確認)
    const DECIMAL_PAD: isize = 8;

    /// いま UIKit に答える UIKeyboardType
    static KEYBOARD_TYPE: AtomicIsize = AtomicIsize::new(DECIMAL_PAD);
    /// Return が押された(fix_events で egui に渡す)
    static RETURN: AtomicBool = AtomicBool::new(false);
    /// winit の `insertText:`
    static INSERT_TEXT: OnceLock<Imp> = OnceLock::new();

    thread_local! {
        static VIEW: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    }

    type InsertText = unsafe extern "C-unwind" fn(&AnyObject, Sel, &NSString);

    extern "C-unwind" fn keyboard_type(_this: &AnyObject, _cmd: Sel) -> isize {
        KEYBOARD_TYPE.load(Ordering::Relaxed)
    }

    /// 自動修正・スペルチェックをしない(UITextAutocorrectionTypeNo など。どれも 1)
    extern "C-unwind" fn trait_no(_this: &AnyObject, _cmd: Sel) -> isize {
        1
    }

    /// 先頭を大文字にしない(UITextAutocapitalizationTypeNone)
    extern "C-unwind" fn no_capitals(_this: &AnyObject, _cmd: Sel) -> isize {
        0
    }

    extern "C-unwind" fn insert_text(this: &AnyObject, cmd: Sel, text: &NSString) {
        if text.to_string() == "\n" {
            RETURN.store(true, Ordering::Relaxed);
        }
        // Return のときも呼ぶ。文字は egui-winit が捨てるが、これで次のフレームが描かれる
        if let Some(imp) = INSERT_TEXT.get() {
            // SAFETY: winit が `insertText:` として登録した実装。引数も同じ
            unsafe { std::mem::transmute::<Imp, InsertText>(*imp)(this, cmd, text) };
        }
    }

    /// winit のビューに足す。ウィンドウが出来たところで1度だけ呼ぶ
    pub fn install(ctx: &egui::Context, view: Retained<AnyObject>) {
        let cls = view.class() as *const AnyClass as *mut AnyClass;
        type Getter = extern "C-unwind" fn(&AnyObject, Sel) -> isize;
        let getters: [(Sel, Getter); 4] = [
            (sel!(keyboardType), keyboard_type),
            (sel!(autocorrectionType), trait_no),
            (sel!(spellCheckingType), trait_no),
            (sel!(autocapitalizationType), no_capitals),
        ];
        // SAFETY: 型の文字列は実装の引数と戻り値に合わせてある
        // (q = NSInteger、v = void、@ = オブジェクト、: = セレクタ)
        unsafe {
            for (sel, f) in getters {
                let imp = std::mem::transmute::<Getter, Imp>(f);
                ffi::class_addMethod(cls, sel, imp, c"q@:".as_ptr());
            }
            // 差し替えた後に元の実装を取ると自分を呼び続けるので、先に覚える
            if let Some(m) = view.class().instance_method(sel!(insertText:)) {
                if INSERT_TEXT.set(m.implementation()).is_ok() {
                    let imp = std::mem::transmute::<
                        extern "C-unwind" fn(&AnyObject, Sel, &NSString), Imp>(insert_text);
                    ffi::class_replaceMethod(cls, sel!(insertText:), imp, c"v@:@".as_ptr());
                }
            }
        }
        VIEW.with(|v| *v.borrow_mut() = Some(view));
        // eframe はこの後(フレームの終わり)に becomeFirstResponder を呼ぶので、
        // 欄に入った最初のフレームから正しい種類で出る
        ctx.on_end_pass("soft-keyboard", Arc::new(|ui| {
            if let Some(kind) = super::take_kind(ui.ctx()) {
                apply(kind);
            }
        }));
    }

    fn apply(kind: Kind) {
        let t = match kind {
            Kind::Number => DECIMAL_PAD,
            Kind::Ascii => ASCII_CAPABLE,
        };
        if KEYBOARD_TYPE.swap(t, Ordering::Relaxed) == t {
            return;
        }
        // 出たまま別の欄へ移ったときは、聞き直させないと種類が変わらない
        // (出ていなければ何も起きない)
        if let Some(view) = VIEW.with(|v| v.borrow().clone()) {
            let _: () = unsafe { msg_send![&*view, reloadInputViews] };
        }
    }

    /// egui に渡す前の直し(raw_input_hook から呼ぶ)。押された Return を Enter キーに
    /// する。数字パッドの小数点は地域の設定によって「,」なので「.」にする
    pub fn fix_events(events: &mut Vec<egui::Event>) {
        if KEYBOARD_TYPE.load(Ordering::Relaxed) == DECIMAL_PAD {
            for e in events.iter_mut() {
                if let egui::Event::Text(t) = e {
                    if t == "," {
                        *t = ".".into();
                    }
                }
            }
        }
        if RETURN.swap(false, Ordering::Relaxed) {
            events.extend([true, false].map(|pressed| egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1フレーム描いて、そのフレームのキーボードの種類を返す
    fn frame(ctx: &egui::Context, mut f: impl FnMut(&mut egui::Ui)) -> Option<Kind> {
        let mut kind = None;
        let _ = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            f(ui);
            kind = take_kind(ui.ctx());
        });
        kind
    }

    #[test]
    fn unmarked_field_is_number_and_ascii_does_not_linger() {
        let ctx = egui::Context::default();
        let (mut n, mut s) = (1, String::from("a"));
        let mut run = |focus: u8| {
            let mut kind = None;
            // フォーカスを移してから欄が編集の状態になるまで数フレームかかる
            for i in 0..4 {
                kind = frame(&ctx, |ui| {
                    let b = ascii(ui, |ui| ui.add(egui::TextEdit::singleline(&mut s)));
                    let a = ui.add(egui::DragValue::new(&mut n));
                    if i == 0 {
                        match focus {
                            0 => { a.surrender_focus(); b.surrender_focus(); }
                            1 => a.request_focus(),
                            _ => b.request_focus(),
                        }
                    }
                });
            }
            kind
        };
        assert_eq!(run(0), None);
        assert_eq!(run(1), Some(Kind::Number));
        assert_eq!(run(2), Some(Kind::Ascii));
        assert_eq!(run(1), Some(Kind::Number));
        assert_eq!(run(0), None);
    }
}

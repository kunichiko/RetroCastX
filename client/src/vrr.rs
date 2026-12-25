//! 可変リフレッシュ(Adaptive-Sync / ProMotion)の表示モードへの一時的な切り替え(macOS)。
//!
//! 全画面の「整数倍同期」(`--sync-multiple`、fullscreen.rs)のためのもの。
//! macOS は同じ解像度・同じ上限レートのモードを「固定」と「可変」の2つ持つことが
//! あり(システム設定の「可変(48–240Hz)」に当たる)、CGDisplayMode の公開の項目
//! だけでは見分けが付かない。そこで**実際に切り替えてから NSScreen の更新間隔の
//! 幅を見て**、可変でなければ次の候補を試す。
//!
//! ★**切り替えはこのプロセスが動いている間だけ**(kCGConfigureForAppOnly)。
//!   終了すれば、落ちた場合も含めて OS が元のモードに戻す。システム設定は書き換えない。

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSString;

type CfRef = *const c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayIsBuiltin(id: u32) -> u32;
    fn CGGetDisplaysWithPoint(p: CgPoint, max: u32, out: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayCopyDisplayMode(id: u32) -> CfRef;
    fn CGDisplayCopyAllDisplayModes(id: u32, options: CfRef) -> CfRef;
    fn CGDisplayModeGetWidth(m: CfRef) -> usize;
    fn CGDisplayModeGetHeight(m: CfRef) -> usize;
    fn CGDisplayModeGetPixelWidth(m: CfRef) -> usize;
    fn CGDisplayModeGetPixelHeight(m: CfRef) -> usize;
    fn CGDisplayModeGetRefreshRate(m: CfRef) -> f64;
    fn CGDisplayModeGetIODisplayModeID(m: CfRef) -> i32;
    fn CGBeginDisplayConfiguration(cfg: *mut *mut c_void) -> i32;
    fn CGConfigureDisplayWithDisplayMode(cfg: *mut c_void, id: u32, m: CfRef, opt: CfRef) -> i32;
    fn CGCompleteDisplayConfiguration(cfg: *mut c_void, option: u32) -> i32;
    fn CGCancelDisplayConfiguration(cfg: *mut c_void) -> i32;
    static kCGDisplayShowDuplicateLowResolutionModes: CfRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFArrayGetCount(a: CfRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CfRef, i: isize) -> CfRef;
    fn CFRelease(o: CfRef);
    fn CFRunLoopRunInMode(mode: CfRef, seconds: f64, return_after: u8) -> i32;
    fn CFDictionaryCreate(alloc: CfRef, keys: *const CfRef, values: *const CfRef, n: isize,
                          kcb: *const c_void, vcb: *const c_void) -> CfRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFBooleanTrue: CfRef;
    static kCFRunLoopDefaultMode: CfRef;
}

#[repr(C)]
struct CgPoint {
    x: f64,
    y: f64,
}

const FOR_APP_ONLY: u32 = 0;

/// 更新間隔の最短と最長(秒)
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

impl Range {
    pub fn is_variable(&self) -> bool {
        self.min > 0.0 && self.max > self.min * 1.01
    }
}

/// `pt`(ポイント、`--monitor-at`)を含むディスプレイ。無ければメイン
fn display_at(pt: Option<(i32, i32)>) -> u32 {
    if let Some((x, y)) = pt {
        let (mut id, mut n) = (0u32, 0u32);
        let p = CgPoint { x: x as f64, y: y as f64 };
        if unsafe { CGGetDisplaysWithPoint(p, 1, &mut id, &mut n) } == 0 && n > 0 {
            return id;
        }
    }
    unsafe { CGMainDisplayID() }
}

/// NSScreen の言う更新間隔の幅
fn range_of(id: u32) -> Option<Range> {
    objc2::rc::autoreleasepool(|_| unsafe {
        let screens: Retained<AnyObject> = msg_send![class!(NSScreen), screens];
        let n: usize = msg_send![&*screens, count];
        let key = NSString::from_str("NSScreenNumber");
        for i in 0..n {
            let s: Retained<AnyObject> = msg_send![&*screens, objectAtIndex: i];
            let desc: Retained<AnyObject> = msg_send![&*s, deviceDescription];
            let num: Option<Retained<AnyObject>> = msg_send![&*desc, objectForKey: &*key];
            let Some(num) = num else { continue };
            let sid: u32 = msg_send![&*num, unsignedIntValue];
            if sid == id {
                return Some(Range {
                    min: msg_send![&*s, minimumRefreshInterval],
                    max: msg_send![&*s, maximumRefreshInterval],
                });
            }
        }
        None
    })
}

unsafe fn switch_to(id: u32, mode: CfRef) -> bool {
    unsafe {
        let mut cfg = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut cfg) != 0 {
            return false;
        }
        if CGConfigureDisplayWithDisplayMode(cfg, id, mode, std::ptr::null()) != 0 {
            CGCancelDisplayConfiguration(cfg);
            return false;
        }
        CGCompleteDisplayConfiguration(cfg, FOR_APP_ONLY) == 0
    }
}

/// 重複する解像度のものも含めた、すべてのモード(CFArray。呼び出し側が CFRelease する)
unsafe fn all_modes(id: u32) -> CfRef {
    unsafe {
        let (keys, vals) = ([kCGDisplayShowDuplicateLowResolutionModes], [kCFBooleanTrue]);
        let opt = CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), vals.as_ptr(), 1,
                                     &raw const kCFTypeDictionaryKeyCallBacks,
                                     &raw const kCFTypeDictionaryValueCallBacks);
        let all = CGDisplayCopyAllDisplayModes(id, opt);
        CFRelease(opt);
        all
    }
}

/// `m` が `cur` と同じ大きさ・同じ上限レートの、別のモードか
unsafe fn is_twin(m: CfRef, cur: CfRef) -> bool {
    unsafe {
        let shape = |m: CfRef| (CGDisplayModeGetWidth(m), CGDisplayModeGetHeight(m),
                                CGDisplayModeGetPixelWidth(m), CGDisplayModeGetPixelHeight(m),
                                CGDisplayModeGetRefreshRate(m).round() as i64);
        shape(m) == shape(cur)
            && CGDisplayModeGetIODisplayModeID(m) != CGDisplayModeGetIODisplayModeID(cur)
    }
}

/// 内蔵ディスプレイか。
///
/// ★**内蔵の ProMotion は「可変 24〜120Hz」と名乗るが、任意の周波数には合わない。**
///   55.45Hz × 2 で present しても 120Hz の刻みのままで、間隔は 8.3ms が 92%、
///   16.7ms が 8% になる(実測)。平均の回数だけ見ると合っているように見える
pub fn is_builtin(monitor_at: Option<(i32, i32)>) -> bool {
    unsafe { CGDisplayIsBuiltin(display_at(monitor_at)) != 0 }
}

/// 信号に同期できないと分かっているなら、その理由(切り替えはしない。パネルの表示用)。
/// 切り替えずに言えるのは「候補のモードがある」までなので、None でも [`enter`] が
/// 失敗することはありうる
pub fn unavailable(monitor_at: Option<(i32, i32)>) -> Option<&'static str> {
    if is_builtin(monitor_at) {
        return Some("内蔵ディスプレイは映像に同期できません。\n\
                     対応する外部モニタに移すと使えます");
    }
    (!has_variable_mode(display_at(monitor_at))).then_some(
        "このモニタは可変リフレッシュにできません。対応しているモニタなら、\n\
         モニタ側の設定で Adaptive-Sync / FreeSync をオンにしてください")
}

/// 可変リフレッシュのモードになっているか、その候補があるか
fn has_variable_mode(id: u32) -> bool {
    if range_of(id).is_some_and(|r| r.is_variable()) {
        return true;
    }
    unsafe {
        let cur = CGDisplayCopyDisplayMode(id);
        if cur.is_null() {
            return false;
        }
        let all = all_modes(id);
        let mut found = false;
        if !all.is_null() {
            found = (0..CFArrayGetCount(all))
                .any(|i| is_twin(CFArrayGetValueAtIndex(all, i), cur));
            CFRelease(all);
        }
        CFRelease(cur);
        found
    }
}

/// 可変リフレッシュのモードにする。既に可変ならそのまま。戻り値は切り替え後の幅
/// (可変にできなければ None で、元のモードのまま)。
///
/// ★**メインスレッドで、winit の EventLoop を作る前に呼ぶ。** NSScreen の値は
///   run loop が回って初めて新しくなるので、ここで少し回す
pub fn enter(monitor_at: Option<(i32, i32)>) -> Option<Range> {
    let id = display_at(monitor_at);
    if let Some(r) = range_of(id).filter(Range::is_variable) {
        eprintln!("vrr: もう可変リフレッシュ({:.1}〜{:.1}Hz)", 1.0 / r.max, 1.0 / r.min);
        return Some(r);
    }
    unsafe {
        let cur = CGDisplayCopyDisplayMode(id);
        if cur.is_null() {
            return None;
        }
        let all = all_modes(id);
        let mut found = None;
        let mut switched = false;
        if !all.is_null() {
            for i in 0..CFArrayGetCount(all) {
                let m = CFArrayGetValueAtIndex(all, i);
                if !is_twin(m, cur) || !switch_to(id, m) {
                    continue;
                }
                switched = true;
                // 切り替えが NSScreen に届くまで待つ(実測で1秒かからない)
                for _ in 0..30 {
                    CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, 0);
                    found = range_of(id).filter(Range::is_variable);
                    if found.is_some() {
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            CFRelease(all);
        }
        match found {
            Some(r) => eprintln!("vrr: 可変リフレッシュに切り替えた({:.1}〜{:.1}Hz、終了で元に戻る)",
                                 1.0 / r.max, 1.0 / r.min),
            None => {
                if switched {
                    switch_to(id, cur);
                }
                eprintln!("vrr: 可変リフレッシュのモードが無い(モニタの Adaptive-Sync / FreeSync が\
                           オフになっていないか確認)");
            }
        }
        CFRelease(cur);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_tells_variable_from_fixed() {
        // GDQ271UA の実測値(固定 240Hz / 可変 48〜240Hz / 可変 48〜60Hz)
        let fixed = Range { min: 0.004166625, max: 0.004166625 };
        let v240 = Range { min: 0.004166625, max: 0.020833 };
        let v60 = Range { min: 0.016666666, max: 0.020833 };
        assert!(!fixed.is_variable());
        assert!(v240.is_variable() && v60.is_variable());
    }
}

//! 遊んでいる間に OS がスリープしないようにする。
//!
//! 動画プレイヤーと同じ流儀で、**Viewer が前面にあり、映像を受けている間だけ**
//! 画面のアイドルスリープ(とそれに続くシステムスリープ)を止める。
//! ゲームはパッドで操作するので Mac/PC 側には入力が無く、放っておくと
//! アイドル扱いで画面が消える。
//!
//! 「前面にある」だけを条件にしないのは、ボードが繋がっていないまま
//! 窓を置きっぱなしにしたときに PC が永久に眠らなくなるため。
//!
//! - macOS: IOKit の電源アサーション(PreventUserIdleDisplaySleep)。
//!   `pmset -g assertions` に "RetroCast X" の名前で出る
//! - Windows: `SetThreadExecutionState`。**呼んだスレッドに紐づく**ので、
//!   UIスレッド(update の中)からだけ呼ぶこと
//! - iOS: `UIApplication.idleTimerDisabled`(自動ロックを止める)。UIKit なので
//!   これもメインスレッド(update の中)から呼ぶ
//! - Android: ウィンドウの `FLAG_KEEP_SCREEN_ON` を**起動時に1回だけ**立てる
//!   (下の android モジュール)。映像の有無では切り替えない
//! - その他: 何もしない

pub struct KeepAwake {
    on: bool,
    #[cfg(target_os = "macos")]
    id: u32,
}

impl KeepAwake {
    pub fn new() -> Self {
        Self {
            on: false,
            #[cfg(target_os = "macos")]
            id: 0,
        }
    }

    /// 毎フレーム呼んでよい。状態が変わったときだけ OS へ伝える
    pub fn set(&mut self, want: bool) {
        if want == self.on {
            return;
        }
        if want {
            if self.acquire() {
                self.on = true;
            }
        } else {
            self.release();
            self.on = false;
        }
    }

    #[cfg(target_os = "macos")]
    fn acquire(&mut self) -> bool {
        // 名前は ASCII にする。日本語だと `pmset -g assertions` に空で出て、
        // 誰が止めているのか分からなくなる(実機で確認)
        match mac::create("RetroCast X (showing video)") {
            Some(id) => {
                self.id = id;
                true
            }
            None => false,
        }
    }

    #[cfg(target_os = "macos")]
    fn release(&mut self) {
        mac::release(self.id);
        self.id = 0;
    }

    #[cfg(windows)]
    fn acquire(&mut self) -> bool {
        use windows_sys::Win32::System::Power::{
            SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        };
        // SAFETY: 引数はフラグだけ。戻り値0が失敗
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) != 0 }
    }

    #[cfg(windows)]
    fn release(&mut self) {
        use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};
        // ES_CONTINUOUS だけを渡すと、以前に立てた要求が解除される
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }

    #[cfg(target_os = "ios")]
    fn acquire(&mut self) -> bool {
        ios::set_idle_timer_disabled(true);
        true
    }

    #[cfg(target_os = "ios")]
    fn release(&mut self) {
        ios::set_idle_timer_disabled(false);
    }

    #[cfg(not(any(target_os = "macos", windows, target_os = "ios")))]
    fn acquire(&mut self) -> bool {
        true
    }

    #[cfg(not(any(target_os = "macos", windows, target_os = "ios")))]
    fn release(&mut self) {}
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// 映像を受けている間、macOS に Viewer を休ませない(App Nap を止める)。
///
/// ★**窓が隠れると、macOS はアプリ全体の優先度を最低近く(PRI 4)まで下げる。**
///   受信と組立のスレッドも一緒に遅くなり、毎秒数万パケットを落とした。5秒の判定が
///   2回続くので間引きも自動で 1/2 になり、窓を戻しても 1/2 のまま残った
///   (実機、2026-12-23)。画面のスリープは止めない(それは `KeepAwake`)。
///
/// 受信スレッドが持つ。窓・低遅延全画面のどちらでも同じように効く
#[derive(Default)]
pub struct NoNap {
    #[cfg(target_os = "macos")]
    token: Option<objc2::rc::Retained<objc2::runtime::AnyObject>>,
}

impl NoNap {
    /// 毎周呼んでよい。状態が変わったときだけ OS へ伝える
    #[cfg(target_os = "macos")]
    pub fn set(&mut self, want: bool) {
        use objc2::rc::Retained;
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        /// NSActivityUserInitiatedAllowingIdleSystemSleep
        const USER_INITIATED: u64 = 0x00FF_FFFF & !(1 << 20);
        /// NSActivityLatencyCritical
        const LATENCY_CRITICAL: u64 = 0xFF_0000_0000;
        if want == self.token.is_some() {
            return;
        }
        // 受信スレッドには autorelease pool が無いので、ここで作る
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: NSProcessInfo はどのスレッドから呼んでもよい。begin が返した印を
            // 持っておき、end に1回だけ渡す
            unsafe {
                let info: Retained<AnyObject> = msg_send![class!(NSProcessInfo), processInfo];
                match self.token.take() {
                    Some(t) => {
                        let _: () = msg_send![&*info, endActivity: &*t];
                    }
                    None => {
                        let why = objc2_foundation::NSString::from_str("RetroCast X (receiving video)");
                        self.token = msg_send![&*info,
                            beginActivityWithOptions: USER_INITIATED | LATENCY_CRITICAL,
                            reason: &*why];
                    }
                }
            }
        });
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set(&mut self, _want: bool) {}
}

impl Drop for NoNap {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CString};

    type CFStringRef = *const c_void;
    type IOReturn = i32;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
    const K_IO_RETURN_SUCCESS: IOReturn = 0;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(alloc: *const c_void, s: *const c_char, enc: u32) -> CFStringRef;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            assertion_type: CFStringRef,
            level: u32,
            name: CFStringRef,
            id: *mut u32,
        ) -> IOReturn;
        fn IOPMAssertionRelease(id: u32) -> IOReturn;
    }

    fn cfstr(s: &str) -> Option<CFStringRef> {
        let c = CString::new(s).ok()?;
        // SAFETY: c は NUL 終端で、呼び出し中は生存している
        let r = unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
        (!r.is_null()).then_some(r)
    }

    pub fn create(reason: &str) -> Option<u32> {
        // kIOPMAssertionTypePreventUserIdleDisplaySleep の実体。画面が消えなければ
        // システムのアイドルスリープも起きない(QuickTime などと同じ種類)
        let ty = cfstr("PreventUserIdleDisplaySleep")?;
        let Some(name) = cfstr(reason) else {
            unsafe { CFRelease(ty) };
            return None;
        };
        let mut id = 0u32;
        // SAFETY: 2つの CFString は有効で、id は書き込み先として有効
        let rc = unsafe { IOPMAssertionCreateWithName(ty, K_IOPM_ASSERTION_LEVEL_ON, name, &mut id) };
        unsafe {
            CFRelease(ty);
            CFRelease(name);
        }
        (rc == K_IO_RETURN_SUCCESS).then_some(id)
    }

    pub fn release(id: u32) {
        if id != 0 {
            unsafe { IOPMAssertionRelease(id) };
        }
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    pub fn set_idle_timer_disabled(on: bool) {
        unsafe {
            let app: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
            if !app.is_null() {
                let _: () = msg_send![app, setIdleTimerDisabled: on];
            }
        }
    }
}

#[cfg(target_os = "android")]
pub use android::keep_screen_on;

#[cfg(target_os = "android")]
mod android {
    use winit::platform::android::activity::{AndroidApp, WindowManagerFlags};

    /// 画面を消さないフラグを立てる。**イベントループに入る前に1回だけ呼ぶ。**
    ///
    /// ★**実行中に切り替えてはいけない。** 映像を受け始めたところで立てたら、
    ///   イベントループが起床しても反復せず寝たままになり、描画も入力も止まって
    ///   5秒で ANR になった(エミュレータで再現)。フラグの変更は Java 側の
    ///   メインスレッドでウィンドウを組み直させるので、その最中の通知待ちと
    ///   噛み合うらしい。止めておく意味は前面にいる間しか無く、裏へ回れば OS が
    ///   外すので、起動時に立てっぱなしで困らない。
    pub fn keep_screen_on(app: &AndroidApp) {
        app.set_window_flags(WindowManagerFlags::KEEP_SCREEN_ON, WindowManagerFlags::empty());
    }
}

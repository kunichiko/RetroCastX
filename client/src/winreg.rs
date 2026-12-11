//! レジストリを読むだけの小さな道具(Windows 専用)。
//!
//! NIC の受信バッファー(src/netcheck.rs)とファイアウォールの許可
//! (src/firewall.rs)が同じ読み方をするので、ここに置く。どちらも**読むだけ**で、
//! 管理者権限の要らないキーしか開かない。

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ,
};

pub use windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE;

const REG_SZ: u32 = 1;
const REG_DWORD: u32 = 4;

/// 開いたキー。落とすと閉じる
pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    /// `root` からの相対パスで開く。無い・読めないなら None
    pub fn open(root: HKEY, path: &str) -> Option<Key> {
        let wide = to_wide(path);
        let mut key: HKEY = std::ptr::null_mut();
        let rc = unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut key) };
        (rc == ERROR_SUCCESS).then_some(Key(key))
    }

    /// このキーからの相対パスで開く
    pub fn sub(&self, path: &str) -> Option<Key> {
        Key::open(self.0, path)
    }

    /// サブキーの名前
    pub fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let rc = unsafe {
                RegEnumKeyExW(
                    self.0, i, buf.as_mut_ptr(), &mut len,
                    std::ptr::null_mut(), std::ptr::null_mut(),
                    std::ptr::null_mut(), std::ptr::null_mut(),
                )
            };
            if rc != ERROR_SUCCESS {
                break;
            }
            out.push(from_wide(&buf[..len as usize]));
        }
        out
    }

    /// 文字列(REG_SZ)の値を全部。名前は要らないので値だけ返す。
    ///
    /// ★**大きさは毎回聞き直さない。** 値の名前とデータの最大長はキーごとに
    ///   決まるが、ファイアウォールのルールは数百あるので、足りなければ広げて
    ///   その値だけ読み直す(ERROR_MORE_DATA)
    pub fn string_values(&self) -> Vec<String> {
        const ERROR_MORE_DATA: u32 = 234;
        let mut out = Vec::new();
        let mut data = vec![0u8; 4096];
        let mut i = 0;
        loop {
            let mut name = [0u16; 512];
            let mut name_len = name.len() as u32;
            let mut ty = 0u32;
            let mut data_len = data.len() as u32;
            let rc = unsafe {
                RegEnumValueW(
                    self.0, i, name.as_mut_ptr(), &mut name_len, std::ptr::null(),
                    &mut ty, data.as_mut_ptr(), &mut data_len,
                )
            };
            if rc == ERROR_MORE_DATA {
                data.resize(data_len as usize + 2, 0);
                continue; // 同じ i を読み直す
            }
            if rc != ERROR_SUCCESS {
                break;
            }
            if ty == REG_SZ {
                out.push(utf16_bytes(&data[..data_len as usize]));
            }
            i += 1;
        }
        out
    }

    /// 値の名前を全部(列挙型の advanced property は、選べる値が名前になっている)
    pub fn value_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = [0u16; 512];
            let mut name_len = name.len() as u32;
            let rc = unsafe {
                RegEnumValueW(
                    self.0, i, name.as_mut_ptr(), &mut name_len, std::ptr::null(),
                    std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(),
                )
            };
            if rc != ERROR_SUCCESS {
                break;
            }
            out.push(from_wide(&name[..name_len as usize]));
        }
        out
    }

    fn query(&self, name: &str) -> Option<(u32, Vec<u8>)> {
        let wide = to_wide(name);
        let mut ty: u32 = 0;
        let mut len: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(self.0, wide.as_ptr(), std::ptr::null(), &mut ty,
                             std::ptr::null_mut(), &mut len)
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let rc = unsafe {
            RegQueryValueExW(self.0, wide.as_ptr(), std::ptr::null(), &mut ty,
                             buf.as_mut_ptr(), &mut len)
        };
        (rc == ERROR_SUCCESS).then(|| {
            buf.truncate(len as usize);
            (ty, buf)
        })
    }

    pub fn string(&self, name: &str) -> Option<String> {
        let (_, buf) = self.query(name)?;
        Some(utf16_bytes(&buf))
    }

    /// REG_SZ でも REG_DWORD でも数値として読む
    pub fn u32_or_string(&self, name: &str) -> Option<u32> {
        let (ty, buf) = self.query(name)?;
        if ty == REG_DWORD && buf.len() >= 4 {
            return Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]));
        }
        utf16_bytes(&buf).trim().parse().ok()
    }
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// NUL 止め(または末尾まで)の UTF-16 を String にする
pub fn from_wide(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

fn utf16_bytes(b: &[u8]) -> String {
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    from_wide(&w)
}

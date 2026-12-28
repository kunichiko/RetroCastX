//! Windows の NIC 受信バッファー(`*ReceiveBuffers`)が小さすぎないか調べる。
//!
//! **これが既定の 256 のままだとパケットを1〜6%落とし、映像に穴が開いて音が
//! 途切れる。** 実測(client/README.md): 256 → lost 1.7% / 2048 → lost 0.0013%。
//! 捨てているのはソケットバッファではなく**その手前のNICドライバのリング**なので、
//! `SO_RCVBUF` をいくら増やしても効かない。
//!
//! README-first.html に書いてはあるが読まれないので、アプリから気付かせる。
//! **読むだけなので管理者権限は要らない**(直すには要るので、コマンドを見せて
//! コピーさせる)。
//!
//! ## 仕組み
//!
//! `Set-NetAdapterAdvancedProperty -RegistryKeyword '*ReceiveBuffers'` は名前どおり
//! レジストリに書くだけなので、同じ場所を読む:
//!
//! 1. ボードの IP から `GetBestInterfaceEx` で経路上のインターフェース番号を得る
//!    (「実際に受信に使われる NIC」を知りたいので、全アダプタを見てはいけない。
//!     Wi-Fi と有線が両方生きている機械で誤判定する)
//! 2. index → LUID → GUID(= `NetCfgInstanceId`)に変換する
//! 3. ネットワークアダプタのクラスキー配下を列挙し、`NetCfgInstanceId` が一致する
//!    ものの `*ReceiveBuffers` を読む
//!
//! 実機(Windows 11 26200 / Intel I219-LM)で確かめたこと:
//!   - 値は **REG_SZ の文字列**("2048")で入る。REG_DWORD 決め打ちでは読めない
//!   - クラスキーの配下には `0000` のような番号のほかに **`Properties` が混ざり、
//!     これは管理者でも開けない**。開けないサブキーは飛ばす必要がある
//!   - `0000` の ACL は `BUILTIN\Users: ReadKey` なので**読むだけなら管理者不要**
//!
//! ## 無いことを「小さい」と扱わない
//!
//! `*ReceiveBuffers` は NDIS の advanced property で、**ドライバが公開していなければ
//! 存在しない**(Realtek や Wi-Fi では無いことがある)。無い場合は `Unsupported` を
//! 返して黙る。ここを間違えると、問題の無い機械で嘘の警告を出すことになる。
//!
//! ## 上限が足りない NIC がある
//!
//! ★**2048 にできるとは限らない。** Realtek PCIe GbE Family Controller は上限が
//!   512 で、上限まで広げても取りこぼしが多く、別の NIC に替えてもらうしかなかった
//!   (2026-12-11、利用者の報告)。上限は `Ndi\Params\*ReceiveBuffers` にドライバが
//!   書いている(int なら `max`、列挙なら `enum` の値の名前)ので、それを読んで、
//!   「直せる」のか「NIC を替えるしかない」のかを出し分ける。直せないのに
//!   「2048 にします」と言うと、押しても何も変わらず、何が悪いのかも伝わらない。

/// 推奨値。実測で lost が 1.7% → 0.0013% になった値
pub const RECOMMENDED: u32 = 2048;

/// これ未満なら警告する。
///
/// 負荷をかけた測定(2026-12-28、I219、約540Mbps)では 256 と 512 は 3/3 回、2048 でも
/// 2/3 回落ちた。広げるほど減るが境目は無い。上限が 1024 の NIC に直せない警告を
/// 出し続けないよう、2048 ではなく 1024 にしてある。
/// ジャンボフレームとまとめ送りが効いていれば、小さくても警告しない
/// (`receiver::Shared::bulk_ok`)。
pub const WARN_BELOW: u32 = 1024;

/// 受信バッファーの設定を調べた結果
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Buffers {
    /// 読めた。`adapter` は表示用の名前(「イーサネット」など)
    Known {
        adapter: String,
        value: u32,
        /// ドライバが受け付ける上限。読めなければ None(そのときは推奨値まで
        /// 上げられるものとして扱う ─ 従来どおり)
        max: Option<u32>,
    },
    /// このアダプタは `*ReceiveBuffers` を公開していない。
    /// **「小さい」ではない**ので警告しない
    Unsupported,
    /// 調べられなかった(Windows以外、経路が引けない、レジストリが読めない等)
    Unknown,
}

impl Buffers {
    /// 警告を出すべきか。読めて、かつ小さいときだけ true
    pub fn should_warn(&self) -> bool {
        matches!(self, Self::Known { value, .. } if *value < WARN_BELOW)
    }

    /// 表示用のアダプタ名(不明なら None)
    pub fn adapter(&self) -> Option<&str> {
        match self {
            Self::Known { adapter, .. } => Some(adapter.as_str()),
            _ => None,
        }
    }

    pub fn value(&self) -> Option<u32> {
        match self {
            Self::Known { value, .. } => Some(*value),
            _ => None,
        }
    }

    pub fn max(&self) -> Option<u32> {
        match self {
            Self::Known { max, .. } => *max,
            _ => None,
        }
    }

    /// 直すときに設定する値。推奨値か、NIC の上限か、小さい方
    pub fn target(&self) -> u32 {
        self.max().map_or(RECOMMENDED, |m| m.min(RECOMMENDED))
    }

    /// 上げる余地があるか(「直す」を出すか)。すでに上限なら押しても変わらない
    pub fn can_fix(&self) -> bool {
        self.value().is_some_and(|v| v < self.target())
    }

    /// **上限まで上げても警告の閾値に届かない NIC**か。別の NIC を勧める
    pub fn nic_limited(&self) -> bool {
        self.max().is_some_and(|m| m < WARN_BELOW)
    }

    /// 直し方のコマンド(`target` まで上げる)
    pub fn fix_command(&self) -> String {
        fix_command(self.adapter(), self.target())
    }
}

impl Buffers {
    /// 警告の1行目。上限が足りない NIC では「2048 にできる」と言わない
    pub fn headline(&self) -> String {
        let v = self.value().unwrap_or(0);
        match self.max() {
            Some(m) if self.nic_limited() => format!(
                "受信バッファーが {v} です。この NIC は {m} までしか広げられず、足りません"),
            _ => format!("受信バッファーが {v} です(推奨 {})", self.target()),
        }
    }
}

/// ジャンボパケットがこれ以上なら、ボードのジャンボ(UDP 8972 = MTU 9000)を受けられる。
/// `*JumboPacket` の値は Ethernet フレームの大きさ(ヘッダ 14 バイト込み)で、
/// 「無効」は 1514、I219 は 4088 / 9014 から選ばせる(TS-P330 で確認)
pub const JUMBO_NEEDED: u32 = 9014;

/// ジャンボパケット(`*JumboPacket`)の設定を調べた結果
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Jumbo {
    /// 読めた。`max` はドライバが選ばせる最大(読めなければ None)
    Known {
        adapter: String,
        /// NIC の識別子(NetCfgInstanceId)。設定を変えたあとの調べ直しは、この同じ NIC に
        /// 対して行う(`probe_jumbo_nic`)。Windows 以外では空
        guid: String,
        value: u32,
        max: Option<u32>,
    },
    /// このアダプタは `*JumboPacket` を公開していない(ジャンボに対応していない)
    Unsupported,
    /// 調べられなかった(Windows以外、経路が引けない、レジストリが読めない等)
    Unknown,
}

impl Jumbo {
    /// ボードのジャンボを受けられる大きさになっているか
    pub fn ok(&self) -> bool {
        matches!(self, Self::Known { value, .. } if *value >= JUMBO_NEEDED)
    }

    /// 直せるか。足りなくて、ドライバが足りる大きさを選ばせている(上限が読めない
    /// ときは試す価値がある)
    pub fn can_fix(&self) -> bool {
        matches!(self, Self::Known { value, max, .. }
                 if *value < JUMBO_NEEDED && max.map_or(true, |m| m >= JUMBO_NEEDED))
    }

    /// 足りないが、ドライバの上限が足りない(この NIC ではジャンボを受けられない)
    pub fn nic_limited(&self) -> bool {
        matches!(self, Self::Known { value, max: Some(m), .. }
                 if *value < JUMBO_NEEDED && *m < JUMBO_NEEDED)
    }

    pub fn adapter(&self) -> Option<&str> {
        match self {
            Self::Known { adapter, .. } => Some(adapter.as_str()),
            _ => None,
        }
    }

    /// 直すときに設定する値。ドライバの上限か、読めなければ 9014
    pub fn target(&self) -> u32 {
        match self {
            Self::Known { max: Some(m), .. } => (*m).max(JUMBO_NEEDED),
            _ => JUMBO_NEEDED,
        }
    }

    /// 直し方のコマンド(`target` にする)
    pub fn fix_command(&self) -> String {
        adv_command(self.adapter(), "*JumboPacket", self.target())
    }

    /// 元に戻すコマンド(ジャンボパケットを無効 = 1514 にする)
    pub fn restore_command(&self) -> String {
        adv_command(self.adapter(), "*JumboPacket", JUMBO_OFF)
    }
}

/// ジャンボパケットの「無効」の値(標準の Ethernet フレーム 1514 バイト)
pub const JUMBO_OFF: u32 = 1514;

/// 上限が足りない NIC のときに勧めること。
/// I219 は TS-P330 で 2048 にでき、取りこぼしが消えることを測ってある
pub const NIC_ADVICE: &str =
    "取りこぼしが続くときは、受信バッファーを 2048 以上にできる NIC\n\
     (Intel の I219 など)に替えてください";

/// まとめ送りに対応したボードで、バッファーを広げる代わりに(広げられないときにも)使える手
pub const BUNDLE_ADVICE: &str =
    "「通信」の「ジャンボフレームで受ける」と「複数のラインをまとめて受ける」を\n\
     両方オンにしても減らせます(NIC とハブがジャンボフレームに対応していること)";

/// `Ndi\Params\*ReceiveBuffers` から上限を読む。`ty` はドライバが書いた型
/// (int / long / word / dword / enum)。列挙のときは値の名前("256" "512" …)が
/// 選べる値なので、その最大を取る。読めなければ None。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn param_max(ty: Option<&str>, max: Option<&str>, enum_names: &[String]) -> Option<u32> {
    if ty.is_some_and(|t| t.eq_ignore_ascii_case("enum")) {
        enum_names.iter().filter_map(|n| n.trim().parse::<u32>().ok()).max()
    } else {
        max.and_then(|m| m.trim().parse().ok())
    }
}

/// 直し方。警告と一緒に出してコピーさせる。**そのまま昇格実行にも渡す**。
///
/// ★**アダプタ名をエスケープする。** PowerShell の単引用符の中では `'` を `''` と
///   書く。名前は OS から来る文字列で、こちらが選べない ─ エスケープを省くと、
///   引用符を含む名前でコマンドが壊れる(黙って別のことをする方が、動かないより悪い)。
pub fn fix_command(adapter: Option<&str>, value: u32) -> String {
    adv_command(adapter, "*ReceiveBuffers", value)
}

/// NIC の advanced property を1つ書き換えるコマンド(受信バッファー・ジャンボパケット)
pub fn adv_command(adapter: Option<&str>, keyword: &str, value: u32) -> String {
    let name = adapter.unwrap_or("イーサネット").replace('\'', "''");
    format!(
        "Set-NetAdapterAdvancedProperty -Name '{name}' \
         -RegistryKeyword '{keyword}' -RegistryValue {value}"
    )
}

/// 昇格実行に渡す powershell.exe の引数。
///
/// ★**引用符の入れ子を1段で済ませる。** `Start-Process -Verb RunAs` を PowerShell
///   から呼ぶ形にすると引用が二重三重になり、空白入りのアダプタ名
///   (「イーサネット 2」は実在する)で壊れる。ShellExecuteW に直接 runas を
///   頼めば、外側の `"` 1段だけで済む。
///
/// Windows 以外でも組み立てられるようにしてある(**この文字列だけは試験できる**
/// ため。実行そのものは Windows でしか確かめられない)。
pub fn fix_params(adapter: Option<&str>, value: u32) -> String {
    ps_params(&fix_command(adapter, value))
}

/// 任意の PowerShell コマンドを昇格実行に渡す形にする(ファイアウォールの許可
/// でも使う。src/firewall.rs)
pub fn ps_params(command: &str) -> String {
    // コマンド側は単引用符しか使わないので、外側の二重引用符と衝突しない。
    // 将来 `"` が入る形に変えたときのために念のため退避する
    format!("-NoProfile -Command \"{}\"", command.replace('"', "`\""))
}

/// `board` (ボードのIPv4文字列) への経路上にある NIC の受信バッファー設定を返す。
pub fn probe(board: &str) -> Buffers {
    match board.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => imp::probe(ip),
        Err(_) => Buffers::Unknown,
    }
}

/// `board` への経路上にある NIC のジャンボパケットの設定を返す(Windows のみ)
pub fn probe_jumbo(board: &str) -> Jumbo {
    match board.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => imp::probe_jumbo(ip),
        Err(_) => Jumbo::Unknown,
    }
}

/// 前に調べた NIC(`Jumbo::Known` の guid と表示名)を、もう一度調べる。
///
/// ★**NIC の設定を変えたあとは、NIC を探し直さない。** アダプタのリセット中は経路も
///   ARP 表も当てにならず、探し直すと未接続の Wi-Fi を選んだ(2026-12-12)。
///   落ち着いているときに特定した同じ NIC のレジストリを読み直す
pub fn probe_jumbo_nic(guid: &str, adapter: &str) -> Jumbo {
    imp::probe_jumbo_nic(guid, adapter)
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::{Buffers, Jumbo};

    pub fn probe_jumbo(_ip: std::net::Ipv4Addr) -> Jumbo {
        // macOS / Linux は NIC の MTU を OS の設定で変える(ここでは調べない)
        Jumbo::Unknown
    }

    pub fn probe_jumbo_nic(_guid: &str, _adapter: &str) -> Jumbo {
        Jumbo::Unknown
    }

    pub fn probe(_ip: std::net::Ipv4Addr) -> Buffers {
        // 受信バッファーの取りこぼしは Windows 固有の問題。macOS/Linux では
        // 既定のリングで足りている(実測でロス0)
        Buffers::Unknown
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::net::Ipv4Addr;

    use windows_sys::Win32::Foundation::NO_ERROR;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        ConvertInterfaceIndexToLuid, ConvertInterfaceLuidToAlias, ConvertInterfaceLuidToGuid,
        GetBestInterfaceEx,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    use super::{Buffers, Jumbo};
    use crate::winreg::{from_wide, Key, HKEY_LOCAL_MACHINE};

    /// ネットワークアダプタのクラスキー。各アダプタが 0000, 0001, ... で並ぶ。
    /// `Set-NetAdapterAdvancedProperty -RegistryKeyword` が書くのもここ。
    const NET_CLASS_KEY: &str =
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}";

    pub fn probe_jumbo(ip: Ipv4Addr) -> Jumbo {
        let Some(index) = best_interface(ip) else { return Jumbo::Unknown };
        let Some((guid, alias)) = interface_identity(index) else { return Jumbo::Unknown };
        match adv_prop(&guid, "*JumboPacket") {
            Some(Some((value, max))) => Jumbo::Known { adapter: alias, guid, value, max },
            Some(None) => Jumbo::Unsupported,
            None => Jumbo::Unknown,
        }
    }

    pub fn probe_jumbo_nic(guid: &str, adapter: &str) -> Jumbo {
        match adv_prop(guid, "*JumboPacket") {
            Some(Some((value, max))) => Jumbo::Known {
                adapter: adapter.to_string(), guid: guid.to_string(), value, max },
            Some(None) => Jumbo::Unsupported,
            None => Jumbo::Unknown,
        }
    }

    pub fn probe(ip: Ipv4Addr) -> Buffers {
        let Some(index) = best_interface(ip) else { return Buffers::Unknown };
        let Some((guid, alias)) = interface_identity(index) else { return Buffers::Unknown };
        match adv_prop(&guid, "*ReceiveBuffers") {
            Some(Some((value, max))) => Buffers::Known { adapter: alias, value, max },
            // キーは見つかったが *ReceiveBuffers が無い = ドライバが公開していない
            Some(None) => Buffers::Unsupported,
            None => Buffers::Unknown,
        }
    }

    /// ボードと実際にやり取りしているインターフェース番号。
    /// 「全アダプタを見る」のではなく、ボードの居る NIC を選ぶのが要点(Wi-Fiと有線が
    /// 両方ある機械で誤判定しないため)。
    ///
    /// ★**リンクローカル(169.254.x.x)のボードは経路では引けない。** `GetBestInterfaceEx`
    ///   は成功しても番号 0(該当なし)を返した(実機、2026-12-12)。そのときは近隣キャッシュ
    ///   (ARP 表)でボードの IP が載っている NIC を使う。Viewer はボードへ CONFIG などを
    ///   直接送っているので、映像が届いている NIC に載る。
    /// ★**NIC が落ち着いているときに1回だけ引き、以後はその NIC(GUID)を使う。**
    ///   NIC の設定を変えている最中(アダプタのリセット中)に引き直すと、経路も ARP 表も
    ///   当てにならず、未接続の Wi-Fi を選んで「対応していません」と出た。調べ直しは
    ///   `probe_jumbo_nic` で同じ NIC に対して行う
    fn best_interface(ip: Ipv4Addr) -> Option<u32> {
        let mut sa: SOCKADDR_IN = unsafe { std::mem::zeroed() };
        sa.sin_family = AF_INET;
        sa.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
        let mut index: u32 = 0;
        let rc = unsafe {
            GetBestInterfaceEx(&sa as *const _ as *const _, &mut index)
        };
        if rc == NO_ERROR && index != 0 {
            Some(index)
        } else {
            neighbor_interface(ip)
        }
    }

    /// 近隣キャッシュ(ARP 表)で `ip` が載っている NIC の番号。
    ///
    /// ★**つながっている NIC の行だけを使い、Reachable を優先する。** 同じ IP が
    ///   未接続の Wi-Fi に Stale で残っていることがあり、NIC のリセット中(有線の行が
    ///   一時的に消える)にそれを拾って「Wi-Fi はジャンボ非対応」と出た(2026-12-12)
    fn neighbor_interface(ip: Ipv4Addr) -> Option<u32> {
        use windows_sys::Win32::NetworkManagement::IpHelper::{
            FreeMibTable, GetIpNetTable2, MIB_IPNET_TABLE2,
        };
        use windows_sys::Win32::Networking::WinSock::NlnsReachable;
        let want = u32::from_ne_bytes(ip.octets());
        let mut table: *mut MIB_IPNET_TABLE2 = std::ptr::null_mut();
        if unsafe { GetIpNetTable2(AF_INET, &mut table) } != NO_ERROR || table.is_null() {
            return None;
        }
        // SAFETY: GetIpNetTable2 が成功したので table は NumEntries 個の行を持つ。
        //   読み終えたら FreeMibTable で返す
        let rows: Vec<(u32, bool)> = unsafe {
            let n = (*table).NumEntries as usize;
            std::slice::from_raw_parts((*table).Table.as_ptr(), n)
                .iter()
                .filter(|r| r.Address.si_family == AF_INET
                            && r.Address.Ipv4.sin_addr.S_un.S_addr == want
                            && r.PhysicalAddressLength == 6)
                .map(|r| (r.InterfaceIndex, r.State == NlnsReachable))
                .collect()
        };
        unsafe { FreeMibTable(table as *const _) };
        let up: Vec<(u32, bool)> = rows.into_iter().filter(|(i, _)| is_up(*i)).collect();
        up.iter().find(|(_, reach)| *reach).or(up.first()).map(|(i, _)| *i)
    }

    /// NIC がつながっているか(OperStatus が Up)
    fn is_up(index: u32) -> bool {
        use windows_sys::Win32::NetworkManagement::IpHelper::{GetIfEntry2, MIB_IF_ROW2};
        use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
        let mut row: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
        row.InterfaceIndex = index;
        let rc = unsafe { GetIfEntry2(&mut row) };
        rc == NO_ERROR && row.OperStatus == IfOperStatusUp
    }

    /// index → (NetCfgInstanceId の GUID 文字列, 表示名)
    fn interface_identity(index: u32) -> Option<(String, String)> {
        let mut luid = unsafe { std::mem::zeroed() };
        if unsafe { ConvertInterfaceIndexToLuid(index, &mut luid) } != NO_ERROR {
            return None;
        }
        let mut guid = unsafe { std::mem::zeroed() };
        if unsafe { ConvertInterfaceLuidToGuid(&luid, &mut guid) } != NO_ERROR {
            return None;
        }
        // 表示名(「イーサネット」など)。直し方のコマンドに埋めるので要る
        let mut alias = [0u16; 260];
        let alias = if unsafe {
            ConvertInterfaceLuidToAlias(&luid, alias.as_mut_ptr(), alias.len())
        } == NO_ERROR
        {
            from_wide(&alias)
        } else {
            String::new()
        };
        Some((format_guid(&guid), alias))
    }

    /// レジストリの GUID 表記(中括弧つき大文字)にする。`NetCfgInstanceId` と
    /// 文字列比較するので、書式を合わせる必要がある(比較は大文字小文字を無視する)
    fn format_guid(g: &windows_sys::core::GUID) -> String {
        format!(
            "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            g.data1, g.data2, g.data3,
            g.data4[0], g.data4[1], g.data4[2], g.data4[3],
            g.data4[4], g.data4[5], g.data4[6], g.data4[7],
        )
    }

    /// クラスキーを列挙して `NetCfgInstanceId` が一致するものを探す。
    ///
    /// 戻り値: `None` = キーが見つからない/読めない、`Some(None)` = キーはあるが
    /// `keyword` が無い(ドライバが公開していない)、`Some(Some(v))` = (値, 上限)。
    fn adv_prop(guid: &str, keyword: &str) -> Option<Option<(u32, Option<u32>)>> {
        let class = Key::open(HKEY_LOCAL_MACHINE, NET_CLASS_KEY)?;
        for name in class.subkeys() {
            // 配下には番号のキー(0000, 0001, ...)のほかに `Properties` が混ざる。
            // これは管理者でも開けないので、開けなかったものは黙って飛ばす
            // パスは class キーからの相対で渡す(HKLM からの絶対パスを渡すと
            // class の下をもう一段掘りに行って必ず外す)
            let Some(sub) = class.sub(&name) else {
                continue;
            };
            let id = sub.string("NetCfgInstanceId");
            if id.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(guid)) {
                // 値は REG_SZ で入ることが多いが、ドライバによっては REG_DWORD。
                // どちらでも読めるようにする
                let Some(value) = sub.u32_or_string(keyword) else {
                    return Some(None);
                };
                // 上限。ドライバが書いた選べる範囲(Intel I219-LM: *ReceiveBuffers は
                // type=int, max=2048、*JumboPacket は enum で 1514/4088/9014。TS-P330 で
                // 確認)。読めなくても値の判定はできるので None で続ける
                let params = sub.sub(&format!(r"Ndi\Params\{keyword}"));
                let max = params.as_ref().and_then(|p| {
                    let names = p.sub("enum").map(|e| e.value_names()).unwrap_or_default();
                    super::param_max(p.string("type").as_deref(),
                                     p.string("max").as_deref(), &names)
                });
                return Some(Some((value, max)));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 「公開していない」を「小さい」と扱わないこと。ここを間違えると
    /// 問題の無い機械で嘘の警告を出す
    #[test]
    fn unsupported_and_unknown_never_warn() {
        assert!(!Buffers::Unsupported.should_warn());
        assert!(!Buffers::Unknown.should_warn());
    }

    #[test]
    fn warns_only_below_threshold() {
        let at = |value| Buffers::Known { adapter: "イーサネット".into(), value, max: None };
        assert!(at(256).should_warn(), "既定の256は警告する");
        assert!(!at(WARN_BELOW).should_warn(), "閾値ちょうどは警告しない");
        assert!(!at(RECOMMENDED).should_warn());
    }

    /// 直し方のコマンドにアダプタ名が入ること(名前が違うとそのまま貼れない)
    #[test]
    /// ★**引用符を含むアダプタ名で壊れないこと。** 名前は OS から来るので
    ///   こちらが選べない。壊れたコマンドが管理者権限で走るのは避けたい。
    #[test]
    fn fix_command_escapes_quotes_in_adapter_name() {
        let cmd = fix_command(Some("Bob's NIC"), RECOMMENDED);
        assert!(cmd.contains("-Name 'Bob''s NIC'"), "{cmd}");
        // 単引用符が偶数個 = 引用が閉じている
        assert_eq!(cmd.matches('\'').count() % 2, 0, "引用符が閉じていない: {cmd}");
    }

    /// 昇格実行に渡す引数。**外側の二重引用符は1段だけ**であること。
    #[test]
    fn fix_params_quote_only_once() {
        let p = fix_params(Some("イーサネット 2"), RECOMMENDED);
        assert!(p.starts_with("-NoProfile -Command \""), "{p}");
        assert!(p.ends_with('"'), "{p}");
        assert_eq!(p.matches('"').count(), 2, "二重引用符が入れ子になっている: {p}");
        assert!(p.contains("-Name 'イーサネット 2'"), "{p}");
    }

    fn known(value: u32, max: Option<u32>) -> Buffers {
        Buffers::Known { adapter: "イーサネット".into(), value, max }
    }

    /// Intel I219-LM(上限 2048): 従来どおり 2048 まで上げる
    #[test]
    fn enough_headroom_fixes_to_recommended() {
        let b = known(256, Some(2048));
        assert!(b.should_warn() && b.can_fix() && !b.nic_limited());
        assert_eq!(b.target(), RECOMMENDED);
        assert!(b.fix_command().contains("-RegistryValue 2048"), "{}", b.fix_command());
        // 上限が読めないときも従来どおり
        assert_eq!(known(256, None).target(), RECOMMENDED);
        assert!(!known(256, None).nic_limited());
    }

    /// ★**Realtek PCIe GbE(上限 512)。** 上限まで上げられるが、それでも足りない。
    ///   「2048 にする」と言ってはいけない(ドライバが受け付けない)
    #[test]
    fn nic_limited_below_threshold() {
        let b = known(256, Some(512));
        assert!(b.should_warn() && b.can_fix() && b.nic_limited());
        assert_eq!(b.target(), 512);
        assert!(b.fix_command().contains("-RegistryValue 512"), "{}", b.fix_command());
        // すでに上限: 直す余地は無い。警告は残す(NIC を替えるしかない)
        let at_max = known(512, Some(512));
        assert!(at_max.should_warn() && !at_max.can_fix() && at_max.nic_limited());
    }

    /// 上限が閾値と推奨の間(1024): 上限まで上げれば警告は消える
    #[test]
    fn max_between_threshold_and_recommended() {
        let b = known(256, Some(1024));
        assert!(b.can_fix() && !b.nic_limited());
        assert_eq!(b.target(), 1024);
        assert!(!known(1024, Some(1024)).should_warn());
    }

    #[test]
    fn param_max_reads_int_and_enum() {
        assert_eq!(param_max(Some("int"), Some("2048"), &[]), Some(2048));
        assert_eq!(param_max(None, Some(" 512 "), &[]), Some(512));
        let names: Vec<String> = ["64", "128", "256", "512"].iter().map(|s| s.to_string()).collect();
        assert_eq!(param_max(Some("enum"), None, &names), Some(512));
        assert_eq!(param_max(Some("Enum"), Some("9999"), &names), Some(512), "enum は max を見ない");
        assert_eq!(param_max(Some("int"), None, &[]), None);
        assert_eq!(param_max(Some("enum"), None, &[]), None);
    }

    #[test]
    fn jumbo_needs_9014_and_fixes_to_driver_max() {
        let j = |value, max| Jumbo::Known {
            adapter: "イーサネット".into(), guid: String::new(), value, max };
        // I219: 無効(1514)→ 9014 にできる
        assert!(!j(1514, Some(9014)).ok());
        assert!(j(1514, Some(9014)).can_fix());
        assert_eq!(j(1514, Some(9014)).target(), 9014);
        assert!(j(9014, Some(9014)).ok());
        assert!(!j(9014, Some(9014)).can_fix(), "足りているのに直すと言った");
        // 4088 までの NIC は直せない(ボードの 8972 は収まらない)
        assert!(j(1514, Some(4088)).nic_limited());
        assert!(!j(1514, Some(4088)).can_fix());
        // 上限が読めなければ 9014 を試す
        assert_eq!(j(1514, None).target(), 9014);
        assert!(j(1514, None).can_fix());
        // 9216 まで選べる NIC はその上限にする
        assert_eq!(j(1514, Some(9216)).target(), 9216);
        assert!(!Jumbo::Unsupported.ok() && !Jumbo::Unknown.can_fix());
        let cmd = j(1514, Some(9014)).fix_command();
        assert!(cmd.contains("'*JumboPacket'") && cmd.ends_with("9014"), "{cmd}");
    }

    #[test]
    fn fix_command_uses_adapter_name() {
        let cmd = fix_command(Some("イーサネット 2"), RECOMMENDED);
        assert!(cmd.contains("-Name 'イーサネット 2'"), "{cmd}");
        assert!(cmd.contains("*ReceiveBuffers"), "{cmd}");
        assert!(cmd.contains("2048"), "{cmd}");
        // 名前が取れなかったときも貼れる形にしておく
        assert!(fix_command(None, RECOMMENDED).contains("-Name 'イーサネット'"));
    }
}

/// 受信バッファーを**その場で直す**。
///
/// ★**コマンドを見せて終わりにしない。** 直すには管理者権限が要るので、
///   これまでは「コピーして管理者の PowerShell で実行してください」と頼んでいた。
///   PowerShell を管理者で開く手順を知らない人はここで詰まるし、知っていても
///   毎回の作業が残る。**押したら UAC が出て、承諾すれば直る**ようにする。
///
/// ★**こちらでは昇格しない。** アプリ自体を管理者で動かすと、以後すべての操作が
///   管理者権限で走る(映像を受けるだけのアプリでそれは重い)。`ShellExecuteW` の
///   `runas` で**この1コマンドだけ**を別プロセスとして昇格させる。
///
/// ★**NICが一瞬切れる。** advanced property を変えるとドライバがアダプタを
///   リセットするので、リンクが数秒落ちる。呼ぶ側はそれを伝えること。
///
/// 戻り値は「起動できたか」。**直ったかどうかではない**(UACで拒否されることも
/// あるし、反映の確認は `probe` をやり直して行う)。
pub fn apply_fix(b: &Buffers) -> Result<(), String> {
    imp_fix::apply(&fix_params(b.adapter(), b.target()))
}

/// PowerShell のコマンドを**それだけ**管理者で実行する(UAC が出る)。
/// 戻り値は「起動できたか」で、効いたかどうかではない(`apply_fix` と同じ)
pub fn run_elevated(command: &str) -> Result<(), String> {
    imp_fix::apply(&ps_params(command))
}

/// `run_elevated` と同じだが、**コマンドが終わるまで待つ**(最大 60 秒)。戻り値は
/// 終了コード。NIC の設定を変えてから接続し直すときに、変わり終わったことを知るため
pub fn run_elevated_wait(command: &str) -> Result<u32, String> {
    imp_fix::apply_wait(&ps_params(command))
}

#[cfg(not(target_os = "windows"))]
mod imp_fix {
    pub fn apply(_params: &str) -> Result<(), String> {
        Err("この機能は Windows だけです".into())
    }

    pub fn apply_wait(_params: &str) -> Result<u32, String> {
        Err("この機能は Windows だけです".into())
    }
}

#[cfg(target_os = "windows")]
mod imp_fix {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn apply_wait(params: &str) -> Result<u32, String> {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        use windows_sys::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        let op = wide("runas");
        let file = wide("powershell.exe");
        let par = wide(params);
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = op.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = par.as_ptr();
        info.nShow = SW_HIDE as i32;
        // SAFETY: info の文字列はいずれも NUL 終端で、呼び出し中は生存している
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            let e = std::io::Error::last_os_error();
            return Err(match e.raw_os_error() {
                Some(1223) => "許可されませんでした(UACで拒否)".into(),
                _ => format!("起動できませんでした ({e})"),
            });
        }
        if info.hProcess.is_null() {
            return Ok(0);
        }
        // SAFETY: SEE_MASK_NOCLOSEPROCESS で受け取ったハンドル。読み終えたら閉じる
        let code = unsafe {
            let w = WaitForSingleObject(info.hProcess, 60_000);
            let mut code = 0u32;
            let got = GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
            if w != WAIT_OBJECT_0 {
                return Err("NIC の設定が終わりません(60秒)".into());
            }
            if got == 0 { 0 } else { code }
        };
        Ok(code)
    }

    pub fn apply(params: &str) -> Result<(), String> {
        let op = wide("runas");
        let file = wide("powershell.exe");
        let par = wide(params);
        // SAFETY: 3つの文字列はいずれもNUL終端で、呼び出し中は生存している
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                par.as_ptr(),
                std::ptr::null(),
                SW_HIDE as i32,
            )
        };
        // ShellExecuteW は成功時に 32 より大きい値を返す(歴史的な仕様)
        if rc as isize > 32 {
            Ok(())
        } else {
            // 1223 = ERROR_CANCELLED。UACで「いいえ」を押した場合
            Err(match rc as isize {
                1223 => "許可されませんでした(UACで拒否)".into(),
                n => format!("起動できませんでした (code {n})"),
            })
        }
    }
}

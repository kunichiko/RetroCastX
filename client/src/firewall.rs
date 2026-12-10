//! Windows のファイアウォールが、この Viewer の受信を許可しているか調べ、
//! 許可されていなければ**その場で許可する**。
//!
//! ## なぜ要るか
//!
//! ★**許可ダイアログは出ない。** Windows は、アプリが**決まったポート**で
//!   待ち受けたときに「アクセスを許可しますか?」を出す。Viewer は v0.18.1
//!   (2026-11-23、a61cfee)から**空きポート(ポート 0)**で受けるようになり、
//!   以来ダイアログが出ないまま黙って遮断されている。TS-P330 で確かめた
//!   (2026-12-10): 同じ PowerShell で、ポート 0 では出ず、34600 では出た。
//!
//! ★**直結では許可が無くても動くので、気付かない。** Windows は自分の送った
//!   ブロードキャストへの返事を、**同じサブネットからなら**ルールが無くても通す。
//!   直結は PC もボードも 169.254/16 なので通る。ルータの LAN では PC が
//!   192.168.x、ボードが 169.254.x とサブネットが違うので遮られ、ボードが
//!   見つからない。実測(TS-P330、ボードをルータに挿して3回ずつ): ルールあり
//!   3/3、ルール無し 0/3、ルールを足すと 3/3。
//!
//! ## 仕組み
//!
//! ルールはレジストリに1行ずつ文字列で入っている(一般ユーザーでも読める):
//!
//! ```text
//! v2.10|Action=Allow|Active=TRUE|Dir=In|Protocol=17|Profile=Private|App=C:\...\RetroCastX.exe|Name=...|
//! ```
//!
//! これを読んで、この exe の受信を許可するルールがプライベートとパブリックの
//! 両方にあるか、ブロックするルールが無いかを見る。**ブロックは許可より強い**
//! (ダイアログを「キャンセル」で閉じるとブロックのルールができる)ので、
//! 直すときはブロックを消してから許可を足す。
//!
//! 直すには管理者権限が要るので、netcheck と同じく PowerShell の1コマンドだけを
//! UAC で昇格させる(`netcheck::run_elevated`)。

// 判定(evaluate)は Windows でしか呼ばれないが、どの OS でも試験できるよう
// 共通に置いてある
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

/// プロファイル(ネットワークの種類)。ルールの `Profile=` と同じ並び
pub const DOMAIN: u8 = 1;
pub const PRIVATE: u8 = 2;
pub const PUBLIC: u8 = 4;
const ALL: u8 = DOMAIN | PRIVATE | PUBLIC;

/// 調べた結果
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// 要るプロファイルはすべて許可されている(ファイアウォールが切ってある場合も)
    Allowed,
    /// 許可のルールが無いプロファイルがある(`missing` はそのビット)
    Missing { missing: u8 },
    /// ブロックのルールがある(`blocked` はそのプロファイルのビット)
    Blocked { blocked: u8 },
    /// 調べられなかった(Windows 以外、レジストリが読めない等)。**警告しない**
    Unknown,
}

impl Status {
    pub fn should_warn(&self) -> bool {
        matches!(self, Self::Missing { .. } | Self::Blocked { .. })
    }

    /// 画面に出す説明
    pub fn message(&self) -> Option<String> {
        match self {
            Self::Missing { missing } => Some(format!(
                "Windows のファイアウォールが RetroCast X の受信を許可していません({})。\n\
                 ボードがルータ経由の LAN にあると、返事が遮られて見つかりません",
                profile_names(*missing))),
            Self::Blocked { blocked } => Some(format!(
                "Windows のファイアウォールが RetroCast X の受信をブロックしています({})。\n\
                 以前、許可の確認を「キャンセル」で閉じた可能性があります",
                profile_names(*blocked))),
            _ => None,
        }
    }
}

fn profile_names(bits: u8) -> String {
    let mut v = Vec::new();
    if bits & PRIVATE != 0 {
        v.push("プライベート");
    }
    if bits & PUBLIC != 0 {
        v.push("パブリック");
    }
    if bits & DOMAIN != 0 {
        v.push("ドメイン");
    }
    v.join("・")
}

/// ルール1行を読んだもの(判定に要る項目だけ)
#[derive(Debug, Default, PartialEq, Eq)]
struct Rule {
    allow: bool,
    active: bool,
    inbound: bool,
    /// None = すべてのプロトコル
    protocol: Option<u32>,
    profiles: u8,
    app: Option<String>,
    /// サービスに限ったルール(Svc=)。この exe のプロセスには効かない
    service: bool,
    /// ポートや相手のアドレスを絞ってある。**許可としては数えない** ─
    /// 「ローカル サブネットだけ許可」はまさに今回遮られる形
    narrowed: bool,
}

fn parse_rule(line: &str) -> Rule {
    let mut r = Rule::default();
    let mut profiles = 0u8;
    for field in line.split('|') {
        let Some((k, v)) = field.split_once('=') else { continue };
        match k {
            "Action" => r.allow = v.eq_ignore_ascii_case("Allow"),
            "Active" => r.active = v.eq_ignore_ascii_case("TRUE"),
            "Dir" => r.inbound = v.eq_ignore_ascii_case("In"),
            "Protocol" => r.protocol = v.parse().ok(),
            "Profile" => {
                profiles |= match v {
                    "Domain" => DOMAIN,
                    "Private" => PRIVATE,
                    "Public" => PUBLIC,
                    _ => 0,
                }
            }
            "App" => r.app = Some(v.to_string()),
            "Svc" => r.service = true,
            "LPort" | "LPort2_10" | "RPort" | "RPort2_10" | "RA4" | "RA42" | "LA4" | "LA42"
            | "RMauth" | "RUAuth" | "Security" | "Security2" | "Security2_9" => r.narrowed = true,
            _ => {}
        }
    }
    // Profile= が無いルールはすべてのプロファイルに効く
    r.profiles = if profiles == 0 { ALL } else { profiles };
    r
}

/// `%SystemDrive%` のような環境変数を展開する(ルールの App= に入ることがある)
fn expand_env(s: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        let Some(b) = rest[a + 1..].find('%') else { break };
        let name = &rest[a + 1..a + 1 + b];
        out.push_str(&rest[..a]);
        match env(name) {
            Some(v) => out.push_str(&v),
            None => out.push_str(&rest[a..a + b + 2]),
        }
        rest = &rest[a + b + 2..];
    }
    out.push_str(rest);
    out
}

/// パスを比べられる形にする(大文字小文字・`\\?\`・区切りの向きを揃える)
fn norm_path(p: &str) -> String {
    p.trim_start_matches(r"\\?\").replace('/', "\\").to_lowercase()
}

/// ルールの一覧から判定する。`enabled` はファイアウォールが有効なプロファイル。
///
/// ★**見るのはプライベートとパブリックだけ。** ドメインは会社の管理下で、
///   ここで許可を足すものではない。
fn evaluate<'a>(
    rules: impl IntoIterator<Item = &'a str>,
    exe: &str,
    enabled: u8,
    env: &dyn Fn(&str) -> Option<String>,
) -> Status {
    let need = enabled & (PRIVATE | PUBLIC);
    if need == 0 {
        return Status::Allowed;
    }
    let exe = norm_path(exe);
    let (mut allowed, mut blocked) = (0u8, 0u8);
    for line in rules {
        let r = parse_rule(line);
        if !r.active || !r.inbound || r.service {
            continue;
        }
        if r.protocol.is_some_and(|p| p != 17) {
            continue; // UDP(17)に効かないルール
        }
        let Some(app) = &r.app else { continue };
        if norm_path(&expand_env(app, env)) != exe {
            continue;
        }
        if r.allow {
            if !r.narrowed {
                allowed |= r.profiles;
            }
        } else if !r.narrowed {
            blocked |= r.profiles;
        }
    }
    if blocked & need != 0 {
        Status::Blocked { blocked: blocked & need }
    } else if allowed & need != need {
        Status::Missing { missing: need & !allowed }
    } else {
        Status::Allowed
    }
}

/// 直すコマンド。この exe のブロックを消し、プライベートとパブリックで受信を許す。
///
/// ★**パスをエスケープする。** 単引用符の中では `'` を `''` と書く
///   (netcheck::fix_command と同じ理由)。
/// ★**フィルタの Program は `-eq` で比べる。** 大文字小文字を無視するので、
///   ダイアログが小文字で残したパスにも当たる。
pub fn fix_command(exe: &str) -> String {
    let p = exe.trim_start_matches(r"\\?\").replace('\'', "''");
    format!(
        "$p = '{p}'; \
         Get-NetFirewallApplicationFilter | Where-Object {{ $_.Program -eq $p }} | \
         Get-NetFirewallRule | Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' }} | \
         Remove-NetFirewallRule; \
         New-NetFirewallRule -DisplayName 'RetroCast X' -Direction Inbound -Action Allow \
         -Protocol UDP -Program $p -Profile Private,Public | Out-Null"
    )
}

/// この Viewer の exe について調べる
pub fn check() -> Status {
    match std::env::current_exe() {
        Ok(exe) => imp::check(&exe.to_string_lossy()),
        Err(_) => Status::Unknown,
    }
}

/// 許可する(UAC が出る)。戻り値は「起動できたか」で、効いたかは `check` で確かめる
pub fn apply_fix() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    crate::netcheck::run_elevated(&fix_command(&exe.to_string_lossy()))
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn check(_exe: &str) -> super::Status {
        super::Status::Unknown
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{evaluate, Status, DOMAIN, PRIVATE, PUBLIC};
    use crate::winreg::{Key, HKEY_LOCAL_MACHINE};

    const LOCAL: &str =
        r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy";
    /// グループポリシーで配られたもの。家庭の PC にはまず無いが、あれば同じ形
    const POLICY: &str = r"SOFTWARE\Policies\Microsoft\WindowsFirewall";

    pub fn check(exe: &str) -> Status {
        let Some(local) = Key::open(HKEY_LOCAL_MACHINE, LOCAL) else { return Status::Unknown };
        let policy = Key::open(HKEY_LOCAL_MACHINE, POLICY);
        let Some(rules_key) = local.sub("FirewallRules") else { return Status::Unknown };
        let mut rules = rules_key.string_values();
        if let Some(p) = policy.as_ref().and_then(|p| p.sub("FirewallRules")) {
            rules.extend(p.string_values());
        }

        // 有効なプロファイル。ポリシーに値があればそちらが勝つ
        let mut enabled = 0u8;
        for (bit, name) in [(DOMAIN, "DomainProfile"), (PRIVATE, "StandardProfile"),
                            (PUBLIC, "PublicProfile")] {
            let pol = policy.as_ref().and_then(|p| p.sub(name))
                .and_then(|k| k.u32_or_string("EnableFirewall"));
            let loc = local.sub(name).and_then(|k| k.u32_or_string("EnableFirewall"));
            // 値が無ければ有効(既定)とみなす
            if pol.or(loc).unwrap_or(1) != 0 {
                enabled |= bit;
            }
        }
        evaluate(rules.iter().map(|s| s.as_str()), exe, enabled,
                 &|name| std::env::var(name).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\kuni\AppData\Local\Programs\RetroCast X\RetroCastX.exe";

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// 許可ダイアログが作る形(TS-P330 のレジストリから写した。パスは小文字になる)
    fn dialog(proto: u32, profile: &str, action: &str) -> String {
        format!("v2.10|Action={action}|Active=TRUE|Dir=In|Protocol={proto}|Profile={profile}|\
                 App=c:\\users\\kuni\\appdata\\local\\programs\\retrocast x\\retrocastx.exe|\
                 Name=retrocastx.exe|Desc=retrocastx.exe|Defer=User|")
    }

    fn eval(rules: &[String]) -> Status {
        evaluate(rules.iter().map(|s| s.as_str()), EXE, ALL, &no_env)
    }

    /// 先方の PC と同じ: ルールが1つも無い
    #[test]
    fn no_rules_is_missing_both() {
        assert_eq!(eval(&[]), Status::Missing { missing: PRIVATE | PUBLIC });
        assert!(eval(&[]).should_warn());
    }

    #[test]
    fn dialog_rules_for_both_profiles_are_allowed() {
        let r = [dialog(6, "Private", "Allow"), dialog(17, "Private", "Allow"),
                 dialog(6, "Public", "Allow"), dialog(17, "Public", "Allow")];
        assert_eq!(eval(&r), Status::Allowed);
    }

    /// 古い版のダイアログはプライベートだけ許可していた(TS-P330 に残っていた形)
    #[test]
    fn private_only_is_missing_public() {
        let r = [dialog(17, "Private", "Allow")];
        assert_eq!(eval(&r), Status::Missing { missing: PUBLIC });
    }

    /// TCP だけ許可しても UDP は通らない
    #[test]
    fn tcp_only_does_not_count() {
        let r = [dialog(6, "Private", "Allow"), dialog(6, "Public", "Allow")];
        assert_eq!(eval(&r), Status::Missing { missing: PRIVATE | PUBLIC });
    }

    /// 「キャンセル」で閉じるとブロックができる。ブロックは許可より強い
    #[test]
    fn block_wins_over_allow() {
        let r = [dialog(17, "Private", "Block"), dialog(17, "Private", "Allow"),
                 dialog(17, "Public", "Allow")];
        assert_eq!(eval(&r), Status::Blocked { blocked: PRIVATE });
    }

    /// fix_command が作るルール(New-NetFirewallRule は Profile を並べて書く)
    #[test]
    fn own_rule_is_allowed() {
        let r = [format!("v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol=17|Profile=Private|\
                          Profile=Public|App={EXE}|Name=RetroCast X|")];
        assert_eq!(eval(&r), Status::Allowed);
    }

    /// 別の exe・無効・送信方向・ローカルサブネット限定は数えない
    #[test]
    fn unrelated_or_narrowed_rules_do_not_count() {
        let r = [
            "v2.10|Action=Allow|Active=TRUE|Dir=In|App=C:\\other\\RetroCastX.exe|".to_string(),
            format!("v2.10|Action=Allow|Active=FALSE|Dir=In|App={EXE}|"),
            format!("v2.10|Action=Allow|Active=TRUE|Dir=Out|App={EXE}|"),
            format!("v2.10|Action=Allow|Active=TRUE|Dir=In|RA4=LocalSubnet|App={EXE}|"),
        ];
        assert_eq!(eval(&r), Status::Missing { missing: PRIVATE | PUBLIC });
    }

    /// Profile= も Protocol= も無いルールは全部に効く
    #[test]
    fn rule_without_profile_or_protocol_covers_all() {
        let r = [format!("v2.10|Action=Allow|Active=TRUE|Dir=In|App={EXE}|")];
        assert_eq!(eval(&r), Status::Allowed);
    }

    /// ファイアウォールが切ってあれば警告しない
    #[test]
    fn disabled_firewall_is_allowed() {
        let none: [&str; 0] = [];
        assert_eq!(evaluate(none, EXE, 0, &no_env), Status::Allowed);
        assert_eq!(evaluate(none, EXE, DOMAIN, &no_env), Status::Allowed);
        assert_eq!(evaluate(none, EXE, PUBLIC, &no_env), Status::Missing { missing: PUBLIC });
    }

    #[test]
    fn env_vars_in_app_are_expanded() {
        let env = |n: &str| (n == "LOCALAPPDATA").then(|| r"C:\Users\kuni\AppData\Local".to_string());
        let r = ["v2.10|Action=Allow|Active=TRUE|Dir=In|\
                  App=%LOCALAPPDATA%\\Programs\\RetroCast X\\RetroCastX.exe|"];
        assert_eq!(evaluate(r, EXE, ALL, &env), Status::Allowed);
        assert_eq!(expand_env("%NOPE%\\x", &no_env), "%NOPE%\\x");
    }

    #[test]
    fn verbatim_prefix_is_ignored() {
        let r = [dialog(17, "Private", "Allow"), dialog(17, "Public", "Allow")];
        let exe = format!(r"\\?\{EXE}");
        assert_eq!(evaluate(r.iter().map(|s| s.as_str()), &exe, ALL, &no_env), Status::Allowed);
    }

    /// パスの引用符が閉じていること(壊れたコマンドを管理者で走らせない)
    #[test]
    fn fix_command_escapes_path() {
        let cmd = fix_command(r"C:\Users\O'Brien\RetroCastX.exe");
        assert!(cmd.contains(r"$p = 'C:\Users\O''Brien\RetroCastX.exe'"), "{cmd}");
        assert_eq!(cmd.matches('\'').count() % 2, 0, "{cmd}");
        assert!(!cmd.contains('"'), "外側の二重引用符と衝突する: {cmd}");
        assert!(cmd.contains("-Profile Private,Public"), "{cmd}");
        assert!(!fix_command(&format!(r"\\?\{EXE}")).contains(r"\\?\"));
    }
}

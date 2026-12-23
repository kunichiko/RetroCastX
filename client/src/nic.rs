//! NIC ごとの送り分けと、受けた NIC の記録。
//!
//! ★**サブネット宛ブロードキャストだけでは、NIC を選べない。** ボードの既定の
//!   アドレスはリンクローカル(169.254/16)で、Mac は Ethernet にも 169.254/16 を
//!   振る。Wi-Fi と Ethernet の両方に 169.254/16 の経路ができると、macOS は片方
//!   (サービスの順序が上の方、ふつうは Wi-Fi)しか使わない。そのため
//!   `169.254.255.255` へ送っても Wi-Fi から出て、**直結した Ethernet には1つも
//!   出なかった**。ボードは「相手が見えたポートへ返す」ので、映像(約300Mbps)が
//!   LAN0 → Wi-Fi で届き、Wi-Fi が溢れた(2026-12-06、Wi-Fi の先に LAN0、
//!   Ethernet 直結で LAN1)。
//!
//!   そこで次のように分ける:
//!   - **発見の問いかけは NIC ごとの専用ソケット(`Prober`)から出す。** 返事が
//!     返ってきた NIC の先にボードが居る(`Paths`)。
//!   - **映像を受けるソケットは、選んだ NIC に縛る(`bind_to_if`)。** SUBSCRIBE・
//!     延長・CONFIG はすべてその NIC から出て、映像もその NIC で受ける。
//!
//! ★**macOS では `IP_PKTINFO` で NIC を指定してもブロードキャストには効かない。**
//!   経路の控え(`169.254.255.255` のホスト経路)が指す NIC から出る。en0 を指定して
//!   en7 から出たのを実測した(2026-12-06)。効くのは `IP_BOUND_IF`(ソケットごと)
//!   だけなので、NIC ごとにソケットを分けている。Linux / Android は `IP_PKTINFO` で
//!   送る(ソケットを NIC に縛るには特権が要る)。
//!
//! ★**Windows はこれをしない。** 宛先ごとに `send_to` する以前の動きのまま。
//!   受けた NIC も分からない(None)ので、`Paths` は空のまま全宛先へ出す。

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};

/// ブロードキャストの宛先1つ(= NIC 1つ)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// 宛先(サブネット宛ブロードキャスト、または `--board` の IP)
    pub dest: String,
    /// 出す NIC。None なら OS の経路に任せる
    pub ifindex: Option<u32>,
    /// その NIC の自分のアドレスとネットマスク(ボードが同じサブネットかを見る)
    pub local: Option<(Ipv4Addr, Ipv4Addr)>,
    /// NIC の名前(表示用。例 en7)
    pub name: String,
    /// Wi-Fi か。**映像は Wi-Fi より有線で受ける**(receiver.rs の経路選び)
    pub wifi: bool,
}

impl Target {
    /// 宛先だけ(NIC を指定しない)
    pub fn plain(dest: &str) -> Self {
        Target { dest: dest.to_string(), ifindex: None, local: None, name: String::new(), wifi: false }
    }

    /// 表示用。NIC が分かっていれば `169.254.255.255(en7)`
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.dest.clone()
        } else {
            format!("{}({})", self.dest, self.name)
        }
    }

    /// `ip` がこの NIC のサブネットに入っているか
    pub fn on_link(&self, ip: Ipv4Addr) -> bool {
        self.local.is_some_and(|(me, mask)| {
            u32::from(me) & u32::from(mask) == u32::from(ip) & u32::from(mask)
        })
    }
}

/// `Target::label` の表示から宛先を取り出す(`169.254.255.255(en7)` → `169.254.255.255`)
pub fn dest_of_label(label: &str) -> &str {
    label.split('(').next().unwrap_or(label)
}

/// 宛先を並べて表示する
pub fn labels(targets: &[Target]) -> String {
    targets.iter().map(Target::label).collect::<Vec<_>>().join(" ")
}

/// 受信で「届いた NIC」を取れるようにする。失敗しても受信はできる(NIC が分からないだけ)
pub fn enable_recv_ifindex(sock: &UdpSocket) {
    #[cfg(unix)]
    unsafe {
        use std::os::fd::AsRawFd;
        let on: libc::c_int = 1;
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_PKTINFO,
            &on as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
    #[cfg(not(unix))]
    let _ = sock;
}

/// 受ける。届いた NIC の番号も返す(取れなければ None)。
#[cfg(unix)]
pub fn recv(sock: &UdpSocket, buf: &mut [u8]) -> std::io::Result<(usize, SocketAddr, Option<u32>)> {
    use std::os::fd::AsRawFd;
    unsafe {
        let mut from: libc::sockaddr_in = std::mem::zeroed();
        let mut iov = libc::iovec { iov_base: buf.as_mut_ptr() as *mut libc::c_void, iov_len: buf.len() };
        // in_pktinfo 1つぶんの制御メッセージ。u64 で並べて境界を合わせる
        let mut cbuf = [0u64; 8];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_name = &mut from as *mut _ as *mut libc::c_void;
        msg.msg_namelen = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = std::mem::size_of_val(&cbuf) as _;
        let n = libc::recvmsg(sock.as_raw_fd(), &mut msg, 0);
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut ifindex = None;
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::IPPROTO_IP && (*c).cmsg_type == libc::IP_PKTINFO {
                let pi = libc::CMSG_DATA(c) as *const libc::in_pktinfo;
                ifindex = Some(std::ptr::read_unaligned(pi).ipi_ifindex as u32);
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
        let ip = Ipv4Addr::from(u32::from_be(from.sin_addr.s_addr));
        let src = SocketAddr::V4(SocketAddrV4::new(ip, u16::from_be(from.sin_port)));
        Ok((n as usize, src, ifindex))
    }
}

#[cfg(not(unix))]
pub fn recv(sock: &UdpSocket, buf: &mut [u8]) -> std::io::Result<(usize, SocketAddr, Option<u32>)> {
    sock.recv_from(buf).map(|(n, a)| (n, a, None))
}

/// `t` へ送る。NIC が指定されていればその NIC から出す。
pub fn send(sock: &UdpSocket, t: &Target, port: u16, pkt: &[u8]) -> std::io::Result<usize> {
    // 「IP:ポート」ならそのポートへ(アプリ内デモのボードは 127.0.0.1 の空きポートに
    // いる。launcher.rs)。ふつうは IP だけで、ボードの既定のポートへ送る
    let dest: SocketAddr = match t.dest.parse::<SocketAddr>() {
        Ok(a) => a,
        Err(_) => match t.dest.parse::<Ipv4Addr>() {
            Ok(ip) => SocketAddr::V4(SocketAddrV4::new(ip, port)),
            // 名前で渡されたとき(`--board host`)は OS に任せる
            Err(_) => return sock.send_to(pkt, (t.dest.as_str(), port)),
        },
    };
    // macOS は IP_PKTINFO の NIC 指定がブロードキャストに効かない(ソケットを
    // bind_to_if で縛る)。Linux / Android はこれで NIC を選ぶ
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let (Some(ifindex), SocketAddr::V4(d)) = (t.ifindex, dest) {
        return send_pinned(sock, d, ifindex, t.local.map(|l| l.0), pkt);
    }
    sock.send_to(pkt, dest)
}

/// UDP の受信バッファーがあふれて OS が捨てた数の累計(Mac 全体。`netstat -s -p udp` の
/// "dropped due to full socket buffers")。取れない環境では None。
///
/// Mac には届いていて、受け取りが間に合わなかった分だけが入る。NIC より手前(Wi-Fi の
/// 瞬断など)で落ちた分は入らないので、取りこぼしの場所を分けられる
pub fn udp_socket_full() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        // struct udpstat(netinet/udp_var.h)の7番目 udps_fullsock
        const FULLSOCK: usize = 6;
        let mut st = [0u32; 256];
        let mut len = std::mem::size_of_val(&st);
        // SAFETY: 名前は NUL 終端、書き込み先の大きさを len で渡している
        let r = unsafe {
            libc::sysctlbyname(c"net.inet.udp.stats".as_ptr(), st.as_mut_ptr() as *mut libc::c_void,
                               &mut len, std::ptr::null_mut(), 0)
        };
        (r == 0 && len >= (FULLSOCK + 1) * 4).then_some(st[FULLSOCK])
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// ソケットを NIC に縛る(None で解く)。縛ったソケットは、その NIC からしか出さず、
/// その NIC に届いたものしか受けない。macOS / iOS だけ(他は何もしない)
pub fn bind_to_if(sock: &UdpSocket, ifindex: Option<u32>) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    unsafe {
        use std::os::fd::AsRawFd;
        let idx: libc::c_uint = ifindex.unwrap_or(0);
        let r = libc::setsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_BOUND_IF,
            &idx as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_uint>() as libc::socklen_t,
        );
        if r != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = (sock, ifindex);
    Ok(())
}

/// NIC ごとに縛ったソケットから問いかけを出し、返事を集める。
///
/// 映像を受けるソケットとは別。**返事の宛先(ポート)がこちらになるので、映像の
/// 送り先は動かない**(ANNOUNCE_ONLY の問いかけだけを出すこと)。
/// ソケットはノンブロッキングなので、送信で止まることもない。
#[derive(Default)]
pub struct Prober {
    socks: Vec<(Target, UdpSocket)>,
}

impl Prober {
    /// NIC の増減に合わせてソケットを作り直す。NIC を指定できない宛先は扱わない
    pub fn sync(&mut self, targets: &[Target]) {
        if !cfg!(unix) {
            return;
        }
        self.socks.retain(|(t, _)| targets.contains(t));
        for t in targets.iter().filter(|t| t.ifindex.is_some()) {
            if self.socks.iter().any(|(have, _)| have == t) {
                continue;
            }
            let Ok(s) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { continue };
            if s.set_broadcast(true).is_err() || s.set_nonblocking(true).is_err() {
                continue;
            }
            if bind_to_if(&s, t.ifindex).is_err() {
                continue;
            }
            enable_recv_ifindex(&s);
            self.socks.push((t.clone(), s));
        }
    }

    /// 全 NIC へ送る。送れた数を返す
    pub fn send(&self, port: u16, pkt: &[u8]) -> usize {
        self.socks.iter().filter(|(t, s)| send(s, t, port, pkt).is_ok()).count()
    }

    /// 溜まっている返事を全部受ける。`f(パケット, 送信元, 届いた NIC)`
    pub fn poll(&self, buf: &mut [u8], mut f: impl FnMut(&[u8], SocketAddr, u32)) {
        for (t, s) in &self.socks {
            // 1回で吸い尽くさない(返事は問いかけ1回につきボード1枚あたり1つ)
            for _ in 0..64 {
                let Ok((n, src, ifindex)) = recv(s, buf) else { break };
                if let Some(i) = ifindex.or(t.ifindex) {
                    f(&buf[..n], src, i);
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn send_pinned(
    sock: &UdpSocket, dest: SocketAddrV4, ifindex: u32, local: Option<Ipv4Addr>, pkt: &[u8],
) -> std::io::Result<usize> {
    use std::os::fd::AsRawFd;
    unsafe {
        let mut to: libc::sockaddr_in = std::mem::zeroed();
        to.sin_family = libc::AF_INET as libc::sa_family_t;
        #[cfg(target_vendor = "apple")]
        {
            to.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
        }
        to.sin_port = dest.port().to_be();
        to.sin_addr.s_addr = u32::from(*dest.ip()).to_be();
        let mut iov = libc::iovec { iov_base: pkt.as_ptr() as *mut libc::c_void, iov_len: pkt.len() };
        let mut cbuf = [0u64; 8];
        let space = libc::CMSG_SPACE(std::mem::size_of::<libc::in_pktinfo>() as u32) as usize;
        debug_assert!(space <= std::mem::size_of_val(&cbuf));
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_name = &mut to as *mut _ as *mut libc::c_void;
        msg.msg_namelen = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = space as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::IPPROTO_IP;
        (*c).cmsg_type = libc::IP_PKTINFO;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::in_pktinfo>() as u32) as _;
        let mut pi: libc::in_pktinfo = std::mem::zeroed();
        pi.ipi_ifindex = ifindex as _;
        // 送信元はその NIC のアドレス。ボードはこのアドレスへ映像を返す
        if let Some(l) = local {
            pi.ipi_spec_dst.s_addr = u32::from(l).to_be();
        }
        std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut libc::in_pktinfo, pi);
        let n = libc::sendmsg(sock.as_raw_fd(), &msg, 0);
        if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
    }
}

/// Wi-Fi の NIC の名前(BSD 名)。分からない OS では空
#[cfg(target_os = "macos")]
pub fn wifi_names() -> Vec<String> {
    use std::ffi::{c_char, c_void, CStr};
    type CFTypeRef = *const c_void;
    #[link(name = "SystemConfiguration", kind = "framework")]
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn SCNetworkInterfaceCopyAll() -> CFTypeRef;
        fn SCNetworkInterfaceGetBSDName(i: CFTypeRef) -> CFTypeRef;
        fn SCNetworkInterfaceGetInterfaceType(i: CFTypeRef) -> CFTypeRef;
        static kSCNetworkInterfaceTypeIEEE80211: CFTypeRef;
        fn CFArrayGetCount(a: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
        fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
        fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, len: isize, enc: u32) -> u8;
        fn CFRelease(a: CFTypeRef);
    }
    const UTF8: u32 = 0x0800_0100;
    let mut out = Vec::new();
    unsafe {
        let all = SCNetworkInterfaceCopyAll();
        if all.is_null() {
            return out;
        }
        for i in 0..CFArrayGetCount(all) {
            let ifc = CFArrayGetValueAtIndex(all, i);
            let ty = SCNetworkInterfaceGetInterfaceType(ifc);
            if ty.is_null() || CFEqual(ty, kSCNetworkInterfaceTypeIEEE80211) == 0 {
                continue;
            }
            let name = SCNetworkInterfaceGetBSDName(ifc);
            let mut buf = [0 as c_char; 64];
            if !name.is_null() && CFStringGetCString(name, buf.as_mut_ptr(), buf.len() as isize, UTF8) != 0 {
                out.push(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
            }
        }
        CFRelease(all);
    }
    out
}

#[cfg(target_os = "linux")]
pub fn wifi_names() -> Vec<String> {
    let Ok(rd) = std::fs::read_dir("/sys/class/net") else { return Vec::new() };
    rd.filter_map(|e| e.ok())
        .filter(|e| e.path().join("wireless").exists() || e.path().join("phy80211").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn wifi_names() -> Vec<String> {
    Vec::new()
}

/// ボードがどの NIC の先に居るかと、映像をどの NIC で受けるか。
///
/// ★**映像を受ける NIC は1つに決める。** ボードは LAN0 / LAN1 で同じ MAC・同じ IP を
///   名乗り、映像を「最後の SUBSCRIBE の送信元」へ送る。Wi-Fi と Ethernet の両方から
///   SUBSCRIBE を出すと、どちらの NIC で受けるかは届いた順で決まってしまう。
///   発見の問いかけ(ANNOUNCE_ONLY)は全 NIC へ出し、返ってきた NIC を覚え、
///   SUBSCRIBE・延長・CONFIG はその中から選んだ1つだけへ出す。
///
/// 選ぶ順:
/// 1. **有線を Wi-Fi より先に。** 映像は数百 Mbps あり、Wi-Fi では溢れる。
/// 2. **ボードの IP が NIC のサブネットに入っている方。** 直結のリンクローカル同士など
/// 3. **いま使っている方。** 同点で行き来すると映像が途切れる
/// 4. NIC の列挙順
#[derive(Default)]
pub struct Paths {
    /// ボード → (NIC 番号 → (初めて見た, 最後に見た))
    seen: std::collections::HashMap<[u8; 6], std::collections::HashMap<u32, (std::time::Instant, std::time::Instant)>>,
}

/// 問いかけ(3秒ごと)に3回続けて返事が無ければ、その NIC の先には居ない
const PATH_GONE: std::time::Duration = std::time::Duration::from_secs(10);
/// 初めて見つけてから、他の NIC の返事を待つ時間。
///
/// 問いかけは全 NIC へほぼ同時に出るが、返事の届く順は決まっていない。Wi-Fi の
/// 返事が先に届いた瞬間に掴むと、まず Wi-Fi で映像が流れてから有線へ移る。
const SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

impl Paths {
    /// ボードの ANNOUNCE が NIC `ifindex` に届いた
    pub fn on_announce(&mut self, mac: [u8; 6], ifindex: u32, now: std::time::Instant) {
        let e = self.seen.entry(mac).or_default().entry(ifindex).or_insert((now, now));
        e.1 = now;
    }

    /// 返事の途絶えた NIC を忘れる
    pub fn expire(&mut self, now: std::time::Instant) {
        for m in self.seen.values_mut() {
            m.retain(|_, (_, last)| now.saturating_duration_since(*last) < PATH_GONE);
        }
        self.seen.retain(|_, m| !m.is_empty());
    }

    /// 掴んでよいか。NIC ごとの返事がそろったか、そろうのを十分待った
    pub fn settled(&self, mac: [u8; 6], targets: &[Target], now: std::time::Instant) -> bool {
        let Some(m) = self.seen.get(&mac) else { return true };
        let pinned = targets.iter().filter(|t| t.ifindex.is_some()).count();
        m.len() >= pinned
            || m.values().map(|(first, _)| *first).min()
                .is_some_and(|t| now.saturating_duration_since(t) >= SETTLE)
    }

    /// 映像を受ける NIC。分からなければ None(全宛先へ出す)
    pub fn choose(
        &self, mac: [u8; 6], board_ip: Option<Ipv4Addr>, targets: &[Target], current: Option<u32>,
    ) -> Option<u32> {
        let m = self.seen.get(&mac)?;
        targets
            .iter()
            .enumerate()
            .filter_map(|(pos, t)| t.ifindex.filter(|i| m.contains_key(i)).map(|i| (pos, t, i)))
            .min_by_key(|(pos, t, i)| {
                (t.wifi, !board_ip.is_some_and(|ip| t.on_link(ip)), current != Some(*i), *pos)
            })
            .map(|(_, _, i)| i)
    }
}

/// `via` の NIC へ出す宛先。NIC が決まっていない・もう無ければ全部
pub fn only_via(targets: &[Target], via: Option<u32>) -> Vec<Target> {
    let picked: Vec<Target> = targets.iter().filter(|t| via.is_some() && t.ifindex == via).cloned().collect();
    if picked.is_empty() { targets.to_vec() } else { picked }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// 表示から宛先へ戻せる(NIC 名あり・なしの両方)
    #[test]
    fn dest_of_label_inverts_label() {
        let t = nic("en1", 5, "192.168.11.2", "255.255.255.0", "192.168.11.255", false);
        assert_eq!(dest_of_label(&t.label()), "192.168.11.255");
        assert_eq!(dest_of_label(&Target::plain("10.0.0.42").label()), "10.0.0.42");
    }

    fn nic(name: &str, idx: u32, ip: &str, mask: &str, bcast: &str, wifi: bool) -> Target {
        Target {
            dest: bcast.into(),
            ifindex: Some(idx),
            local: Some((ip.parse().unwrap(), mask.parse().unwrap())),
            name: name.into(),
            wifi,
        }
    }

    const MAC: [u8; 6] = [0xd8, 0x47, 0x8f, 0xcc, 0xf7, 0x6f];

    /// 実機の構成(2026-12-06): Wi-Fi の先に LAN0、Ethernet 直結で LAN1。
    /// ボードはどちらの NIC にも返事をするが、映像は直結の Ethernet で受ける
    fn wifi_and_direct() -> Vec<Target> {
        vec![
            nic("en0", 15, "192.168.11.13", "255.255.255.0", "192.168.11.255", true),
            nic("en7", 31, "169.254.49.117", "255.255.0.0", "169.254.255.255", false),
        ]
    }

    #[test]
    fn prefers_wired_over_wifi() {
        let t = wifi_and_direct();
        let mut p = Paths::default();
        let now = Instant::now();
        p.on_announce(MAC, 15, now);
        p.on_announce(MAC, 31, now);
        let ip = Some("169.254.247.111".parse().unwrap());
        assert_eq!(p.choose(MAC, ip, &t, None), Some(31));
        // Wi-Fi を使っている最中でも、有線で見えたら移る
        assert_eq!(p.choose(MAC, ip, &t, Some(15)), Some(31));
    }

    /// 有線に関係の無い機器が繋がっているだけなら(返事が無い)、Wi-Fi で受ける
    #[test]
    fn uses_only_nics_that_answered() {
        let t = wifi_and_direct();
        let mut p = Paths::default();
        p.on_announce(MAC, 15, Instant::now());
        assert_eq!(p.choose(MAC, Some("169.254.247.111".parse().unwrap()), &t, None), Some(15));
    }

    /// 有線が2本なら、ボードと同じサブネットの方。同点ならいま使っている方
    #[test]
    fn prefers_on_link_then_current() {
        let t = vec![
            nic("en5", 5, "192.168.11.20", "255.255.255.0", "192.168.11.255", false),
            nic("en7", 7, "169.254.49.117", "255.255.0.0", "169.254.255.255", false),
        ];
        let mut p = Paths::default();
        let now = Instant::now();
        p.on_announce(MAC, 5, now);
        p.on_announce(MAC, 7, now);
        assert_eq!(p.choose(MAC, Some("169.254.247.111".parse().unwrap()), &t, Some(5)), Some(7));
        assert_eq!(p.choose(MAC, Some("10.0.0.9".parse().unwrap()), &t, Some(7)), Some(7));
        assert_eq!(p.choose(MAC, Some("10.0.0.9".parse().unwrap()), &t, Some(5)), Some(5));
    }

    #[test]
    fn forgets_silent_nics_and_waits_to_settle() {
        let t = wifi_and_direct();
        let mut p = Paths::default();
        let t0 = Instant::now();
        p.on_announce(MAC, 15, t0);
        assert!(!p.settled(MAC, &t, t0), "Wi-Fi の返事だけで掴んではいけない");
        assert!(p.settled(MAC, &t, t0 + SETTLE));
        p.on_announce(MAC, 31, t0 + Duration::from_millis(5));
        assert!(p.settled(MAC, &t, t0 + Duration::from_millis(5)), "全 NIC から返事が来た");
        p.on_announce(MAC, 15, t0 + PATH_GONE);
        p.expire(t0 + PATH_GONE + Duration::from_millis(10));
        assert_eq!(p.choose(MAC, None, &t, Some(31)), Some(15), "返事の途絶えた NIC は使わない");
    }

    #[test]
    fn only_via_falls_back_to_all() {
        let t = wifi_and_direct();
        assert_eq!(only_via(&t, Some(31)).len(), 1);
        assert_eq!(only_via(&t, Some(99)).len(), 2);
        assert_eq!(only_via(&t, None).len(), 2);
    }
}

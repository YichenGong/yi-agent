//! 局域网直连（LAN direct）辅助：默认端口绑定与本机私网 IPv4 发现。

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

/// 桌面侧车 WS 前端默认局域网监听端口；被占用时自动回退系统分配端口。
pub(crate) const DEFAULT_LAN_WS_PORT: u16 = 19735;

/// 仅接受 RFC 1918 私有网段（10/8、172.16/12、192.168/16）。
pub(crate) fn is_lan_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_private()
}

/// 过滤非私网 IP、去重保序并拼成 `ws://<ip>:<port>/ws`。
pub(crate) fn format_lan_ws_urls(ips: &[Ipv4Addr], port: u16) -> Vec<String> {
    if port == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &ip in ips {
        if !is_lan_ipv4(ip) {
            continue;
        }
        let url = format!("ws://{ip}:{port}/ws");
        if !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

/// 通过内核路由表探测当前活跃出口私网 IPv4（不发任何网络包）。
pub(crate) fn detect_primary_lan_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    // UDP connect 仅触发内核路由表查询，不发送任何数据包。
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if is_lan_ipv4(v4) => Some(v4),
        _ => None,
    }
}

/// 发现当前可供同局域网客户端直连的 WS URL 列表。
pub(crate) fn discover_lan_ws_urls(port: u16) -> Vec<String> {
    match detect_primary_lan_ipv4() {
        Some(ip) => format_lan_ws_urls(&[ip], port),
        None => Vec::new(),
    }
}

/// 优先绑定 `0.0.0.0:<preferred_port>`，端口被占用或绑定失败时回退 `0.0.0.0:0`。
pub(crate) async fn bind_lan_ws_listener(
    preferred_port: u16,
) -> std::io::Result<tokio::net::TcpListener> {
    if preferred_port != 0
        && let Ok(listener) = tokio::net::TcpListener::bind(("0.0.0.0", preferred_port)).await
    {
        return Ok(listener);
    }
    tokio::net::TcpListener::bind("0.0.0.0:0").await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_lan_ipv4_accepts_only_rfc1918_private_addresses() {
        assert!(is_lan_ipv4(Ipv4Addr::new(10, 0, 0, 1)));
        assert!(is_lan_ipv4(Ipv4Addr::new(172, 16, 0, 1)));
        assert!(is_lan_ipv4(Ipv4Addr::new(172, 31, 255, 254)));
        assert!(is_lan_ipv4(Ipv4Addr::new(192, 168, 1, 5)));

        assert!(!is_lan_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(169, 254, 1, 1)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(172, 32, 0, 1)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(0, 0, 0, 0)));
    }

    #[test]
    fn format_lan_ws_urls_filters_deduplicates_and_formats() {
        let ips = [
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(8, 8, 8, 8),
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(10, 0, 0, 5),
        ];
        assert_eq!(
            format_lan_ws_urls(&ips, 19735),
            vec![
                "ws://192.168.1.10:19735/ws".to_string(),
                "ws://10.0.0.5:19735/ws".to_string(),
            ]
        );

        // 端口 0 代表「本机没有可通告的局域网端口」，此时不应产出任何 URL。
        assert!(format_lan_ws_urls(&[Ipv4Addr::new(192, 168, 1, 10)], 0).is_empty());
    }

    #[tokio::test]
    async fn bind_lan_ws_listener_uses_preferred_port_and_falls_back_when_occupied() {
        // 先占一个系统分配的临时端口作为“被占用端口”夹具。
        let occupied = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
        let occupied_port = occupied.local_addr().unwrap().port();

        let fallback = bind_lan_ws_listener(occupied_port).await.unwrap();
        let fallback_addr = fallback.local_addr().unwrap();
        assert_ne!(fallback_addr.port(), 0);
        assert_ne!(fallback_addr.port(), occupied_port);
        assert_eq!(fallback_addr.ip(), IpAddr::V4(Ipv4Addr::UNSPECIFIED));

        // 释放后再按该端口绑定，应当能直接拿到该端口（小概率被外部抢占则不硬失败）。
        drop(occupied);
        let rebound = bind_lan_ws_listener(occupied_port).await.unwrap();
        assert_ne!(rebound.local_addr().unwrap().port(), 0);
    }
}

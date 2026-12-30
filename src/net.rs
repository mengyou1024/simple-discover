//! 共享网络工具：IPv4 接口枚举、端口绑定与组播成员关系刷新。
//! 客户端（每接口建 socket）与服务端（组播自愈）共用。

use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
};

use tokio::net::UdpSocket;

use crate::{DiscoverError, Result};

/// 枚举所有 IPv4 网络接口（按 IP 去重，保持枚举顺序），包含回环接口，
/// 是否使用回环由调用方决定
pub(crate) fn ipv4_interfaces() -> Result<Vec<(String, Ipv4Addr)>> {
    let interfaces =
        local_ip_address::list_afinet_netifas().map_err(|e| DiscoverError::Other(e.to_string()))?;

    let mut seen_ips = HashSet::new();
    let mut result = Vec::new();
    for (name, addr) in interfaces {
        let IpAddr::V4(ip) = addr else {
            continue;
        };
        if seen_ips.insert(ip) {
            result.push((name, ip));
        } else {
            tracing::debug!(ip = %ip, "skipping duplicate interface IP");
        }
    }
    Ok(result)
}

/// 绑定端口列表中的第一个可用端口（服务端）。
///
/// 必须绑定 `0.0.0.0`：按标准 socket 语义，UDP 收包匹配要求本地绑定地址等于
/// 报文目的地址或为任意地址——组播报文的目的地址是组地址，绑定到具体接口 IP
/// 的 socket 会被内核丢弃这类报文（服务静默不可发现）。
/// # Arguments
/// * `ports` - 可用的端口列表
pub(crate) async fn bind_first_available(ports: &[u16]) -> Result<UdpSocket> {
    for port in ports {
        match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, *port)).await {
            Ok(socket) => return Ok(socket),
            Err(err) => tracing::warn!(port = *port, error = %err, "port is not available"),
        }
    }
    Err(DiscoverError::NoAvailablePort)
}

/// 在所有非回环 IPv4 接口上强制刷新组播成员关系，返回是否至少有一个接口加入成功。
///
/// 关键点：先 leave 再 join。仅对已加入的组重复 join 不会触发 IGMP Report，
/// 必须先 leave 才能通过后续 join 重发 Report，用于修复：
/// - 交换机 IGMP snooping 无 querier 时组被剪枝；
/// - 网卡复位/禁用重启后 OS 层成员关系丢失；
/// - 接口 IP 变化（DHCP 重分配）后新接口未加组；
/// - 程序启动时网络未就绪导致的初始 join 失败（由退避快速重试补上）。
///
/// 单个接口的 join 失败会被忽略，后续轮次自动重试。
///
/// 方案局限：内核组播成员表跨 socket 引用计数。若本机其他 socket（同进程另一个
/// `DiscoverServer` 实例，或其他程序）也加入了同一组，本次 leave 不会让组真正
/// 退出（不发 IGMP Done），随后的 join 只是加引用（不重发 Report），本次刷新在
/// 网络侧无实际效果——自愈依赖"本 socket 是该组唯一成员"这一前提，详见 README。
pub(crate) fn rejoin_multicast(socket: &UdpSocket, multicast_addr: Ipv4Addr) -> bool {
    let interfaces = match ipv4_interfaces() {
        Ok(interfaces) => interfaces,
        Err(_) => {
            tracing::warn!("rejoin_multicast: failed to list network interfaces");
            return false;
        }
    };

    let mut joined_any = false;
    for (_, ip) in interfaces {
        // 回环接口不参与组播发现
        if ip.is_loopback() {
            continue;
        }

        let _ = socket.leave_multicast_v4(multicast_addr, ip);
        match socket.join_multicast_v4(multicast_addr, ip) {
            Ok(_) => {
                joined_any = true;
                tracing::debug!(group = %multicast_addr, iface = %ip, "re-joined multicast group");
            }
            Err(err) => {
                tracing::debug!(
                    group = %multicast_addr,
                    iface = %ip,
                    error = %err,
                    "join multicast group failed"
                )
            }
        }
    }

    joined_any
}

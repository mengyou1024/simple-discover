//! 发现客户端：在所有可用 IPv4 接口上发送发现请求，收集响应并去重。

use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::Duration,
};

use socket2::SockRef;
use tokio::{
    net::UdpSocket,
    time::{Instant, sleep_until, timeout_at},
};

use crate::{
    DiscoverConfig, DiscoverError,
    protocol::{
        MSG_TYPE_RESPONSE, PROTOCOL_BUFFER_SIZE, ResponsePayload, decode_message, encode_request,
    },
};

/// 发现的设备信息
///
/// 标记为 `#[non_exhaustive]`：后续可能新增字段，外部 crate 请勿穷举字段构造
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DiscoveredDevice {
    /// 设备 IP 地址
    pub ip: Ipv4Addr,
    /// 自定义数据（如果服务器提供了的话）
    pub data: Option<serde_json::Value>,
    /// 响应来源端口（用于区分同一IP的不同服务实例）
    pub source_port: u16,
    /// 机器标识。默认是服务端软硬件组件指纹（改名/升级系统/更换硬件会改变，不保证跨时间稳定）；
    /// 服务端关闭身份广播（`broadcast_machine_id=false`）时改为一次性随机实例 ID（不含机器信息）；
    /// 获取失败时为 None
    pub machine_uuid: Option<String>,
    /// 进程 ID（用于区分同一机器上的不同进程；服务端关闭身份广播时为 None）
    pub pid: Option<u32>,
    /// 响应延迟（毫秒）：从最近一次发送探测请求到收到响应的时间。
    /// 响应可能对应重发窗口内更早的请求，此值是实际延迟的下界估计
    pub latency_ms: u32,
}

struct ClientSocket {
    socket: Arc<UdpSocket>,
    /// 发送目标地址：普通网卡为组播地址，回环接口为本机单播地址
    target_ip: Ipv4Addr,
}

/// 组播 TTL 固定为 1，限制在本链路内，避免跨子网传播
const MULTICAST_TTL: u32 = 1;
/// 超时窗口内发现请求的周期性重发间隔（固定）：降低 UDP 丢包导致的漏发现，
/// 同时避免过小间隔造成自残式请求洪泛
const RESEND_INTERVAL: Duration = Duration::from_millis(500);
/// 单个 socket 在超时窗口内最多收集的响应数，防止洪泛对端导致内存无界增长
const MAX_COLLECTED_RESPONSES: usize = 10_000;

/// 设备发现客户端
pub struct DiscoverClient {
    config: DiscoverConfig,
}

impl DiscoverClient {
    /// 创建一个发现客户端，使用默认配置
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self::with_config(DiscoverConfig::default())
    }

    /// 创建一个发现客户端，使用自定义配置
    pub fn with_config(config: DiscoverConfig) -> Self {
        Self { config }
    }

    /// 启动设备发现
    /// # Arguments
    /// * `timeout` - 设备发现超时时间
    /// # Returns
    /// `Vec<DiscoveredDevice>` - 发现到的设备列表（包含 IP 和可选的自定义数据）
    /// 启动设备发现。结果概要（socket 数、发现设备数）记录在 `discover` span 上，
    /// 订阅了 tracing 的应用可直接按字段过滤；未安装 subscriber 时经 log 门面
    /// 输出为 `key=value` 追加字段。
    #[tracing::instrument(
        level = "info",
        name = "discover",
        skip(self),
        err,
        fields(
            timeout_ms = timeout.as_millis(),
            multicast = %self.config.multicast_addr,
            ports = ?self.config.ports,
            sockets = tracing::field::Empty,
            found = tracing::field::Empty,
        )
    )]
    pub async fn discover(&self, timeout: Duration) -> crate::Result<Vec<DiscoveredDevice>> {
        self.config.validate()?;

        let sockets = bind_client_sockets(&self.config).await?;
        let span = tracing::Span::current();
        span.record("sockets", sockets.len());
        tracing::debug!(
            socket_count = sockets.len(),
            "created sockets for discovery"
        );

        let mut devices = collect_responses(&sockets, &self.config, timeout).await;
        dedup_devices(&mut devices);

        span.record("found", devices.len());
        tracing::info!(device_count = devices.len(), "discovery completed");
        Ok(devices)
    }
}

/// 为每个可用的 IPv4 接口创建 socket。
/// 响应是单播回源地址的，客户端无需加入组播组——多余的成员关系反而会
/// 抑制同机服务端的 leave+join 自愈刷新（内核成员表跨 socket 引用计数，
/// 见 [`crate::net::rejoin_multicast`] 的方案局限说明）。
/// 回环接口使用单播（避免部分系统不支持回环组播）；
/// 仅回环环境（如容器/CI）、或存在非回环接口但全部绑定失败（输出 warn）时，
/// 自动回退到本机单播发现。
async fn bind_client_sockets(config: &DiscoverConfig) -> crate::Result<Vec<ClientSocket>> {
    // 获取所有可用的 IPv4 网络接口（按 IP 去重）
    let interfaces = crate::net::ipv4_interfaces()?;
    let mut sockets: Vec<ClientSocket> = Vec::new();

    for (name, ip) in &interfaces {
        if ip.is_loopback() {
            if !config.include_loopback {
                tracing::debug!(iface = %name, "skipping loopback interface");
                continue;
            }

            // 回环地址使用单播，避免部分系统不支持回环组播
            if let Ok(socket) = UdpSocket::bind(SocketAddrV4::new(*ip, 0)).await {
                tracing::debug!(iface = %name, ip = %ip, "using loopback interface with unicast");
                sockets.push(ClientSocket {
                    socket: Arc::new(socket),
                    target_ip: *ip,
                });
            }
            continue;
        }

        // 绑定到指定接口的 IP；响应为单播，无需加入组播组
        let bind_addr = SocketAddrV4::new(*ip, 0);
        match UdpSocket::bind(bind_addr).await {
            Ok(socket) => {
                if let Err(err) = socket.set_multicast_ttl_v4(MULTICAST_TTL) {
                    tracing::debug!(
                        iface = %name,
                        ip = %ip,
                        error = %err,
                        "failed to set multicast TTL"
                    );
                }
                // 显式固定组播出接口（IP_MULTICAST_IF）：bind 只固定源地址，
                // 在 Linux 等平台上组播出口由路由表决定，不设置会导致所有 socket
                // 都从默认路由网卡发包，其他链路上的设备收不到请求
                if let Err(err) = SockRef::from(&socket).set_multicast_if_v4(ip) {
                    tracing::debug!(
                        iface = %name,
                        ip = %ip,
                        error = %err,
                        "failed to set multicast interface"
                    );
                }
                tracing::debug!(iface = %name, ip = %ip, "using interface for multicast discovery");
                sockets.push(ClientSocket {
                    socket: Arc::new(socket),
                    target_ip: config.multicast_addr,
                });
            }
            Err(err) => {
                tracing::debug!(
                    iface = %name,
                    ip = %ip,
                    error = %err,
                    "failed to bind socket on interface"
                );
            }
        }
    }

    // 存在非回环接口却没有任何可用的非回环 socket（全部绑定失败）时，
    // 远端发现已经失效——无论此时是否因 include_loopback 已有回环 socket，
    // 都必须 warn 暴露，而不是静默地只发现本机
    let has_non_loopback_iface = interfaces.iter().any(|(_, ip)| !ip.is_loopback());
    let bound_non_loopback = sockets.iter().any(|entry| !entry.target_ip.is_loopback());
    if has_non_loopback_iface && !bound_non_loopback {
        tracing::warn!(
            "No non-loopback interface socket is usable (all binds failed); \
             discovery will only find local services via loopback"
        );
    }

    // 仅回环环境（如容器/CI）下自动回退到本机单播发现
    if sockets.is_empty() {
        match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).await {
            Ok(socket) => {
                tracing::debug!("falling back to loopback unicast discovery");
                sockets.push(ClientSocket {
                    socket: Arc::new(socket),
                    target_ip: Ipv4Addr::LOCALHOST,
                });
            }
            Err(err) => {
                tracing::debug!(error = %err, "failed to bind loopback socket");
            }
        }
    }

    if sockets.is_empty() {
        return Err(DiscoverError::NoAvailableInterface);
    }

    Ok(sockets)
}

/// 首发请求后，在超时窗口内周期性重发（降低 UDP 丢包导致的漏发现），
/// 同时每个 socket 并行接收响应直到超时，汇总所有收到的设备
async fn collect_responses(
    sockets: &[ClientSocket],
    config: &DiscoverConfig,
    timeout: Duration,
) -> Vec<DiscoveredDevice> {
    let request_buf = encode_request();

    let instant = Instant::now();
    let deadline = instant + timeout;
    let last_send = Arc::new(Mutex::new(instant));

    // 首次发送请求
    send_requests(sockets, &request_buf, &config.ports).await;
    *last_send.lock().unwrap() = Instant::now();

    tracing::info!(
        multicast = %config.multicast_addr,
        ports = ?config.ports,
        interfaces = sockets.len(),
        "sent discovery requests"
    );

    // 每个 socket 持续接收直到超时，收集所有响应
    let ports = Arc::new(config.ports.clone());
    let mut join_handles = Vec::with_capacity(sockets.len());

    for entry in sockets {
        let socket = entry.socket.clone();
        let ports = ports.clone();
        let last_send = last_send.clone();
        let join_handle = tokio::spawn(async move {
            socket_receive_responses(socket, deadline, last_send, ports).await
        });

        join_handles.push(join_handle);
    }

    // 在超时窗口内按固定间隔周期性重发请求，降低 UDP 丢包导致的漏发现
    let mut next_send = instant + RESEND_INTERVAL.min(timeout);
    while next_send < deadline {
        sleep_until(next_send).await;
        if Instant::now() >= deadline {
            break;
        }
        send_requests(sockets, &request_buf, &config.ports).await;
        *last_send.lock().unwrap() = Instant::now();
        next_send = Instant::now() + RESEND_INTERVAL;
    }

    let mut devices = Vec::new();
    for handle in join_handles {
        match handle.await {
            Ok(mut found) => devices.append(&mut found),
            Err(err) => tracing::warn!(error = %err, "receive task failed"),
        }
    }

    devices
}

async fn send_requests(sockets: &[ClientSocket], request_buf: &[u8], ports: &[u16]) {
    for entry in sockets {
        for port in ports {
            let target = SocketAddrV4::new(entry.target_ip, *port);
            if let Err(err) = entry.socket.send_to(request_buf, target).await {
                tracing::debug!(
                    local_addr = ?entry.socket.local_addr(),
                    target = %target,
                    error = %err,
                    "failed to send request"
                );
            }
        }
    }
}

async fn socket_receive_responses(
    socket: Arc<UdpSocket>,
    deadline: Instant,
    last_send: Arc<Mutex<Instant>>,
    ports: Arc<Vec<u16>>,
) -> Vec<DiscoveredDevice> {
    let mut buf = vec![0u8; PROTOCOL_BUFFER_SIZE];
    let mut devices = Vec::new();

    loop {
        match timeout_at(deadline, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, src))) => {
                // 计算延迟（从最近一次发送请求到收到响应的时间）
                let latency = last_send.lock().unwrap().elapsed();

                if let Some(device) = parse_response(&buf[..len], src, latency, &ports) {
                    devices.push(device);
                    if devices.len() >= MAX_COLLECTED_RESPONSES {
                        tracing::warn!(
                            cap = MAX_COLLECTED_RESPONSES,
                            local_addr = ?socket.local_addr(),
                            "response collection cap reached, stopping early"
                        );
                        break;
                    }
                }
            }
            Ok(Err(err)) => {
                // Windows 上向未监听端口发包可能收到 ICMP 触发的错误，继续接收直到超时
                tracing::debug!(local_addr = ?socket.local_addr(), error = %err, "recv error");
                if Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(_) => break,
        }
    }

    devices
}

/// 去重：同一实例保留延迟最低的记录
fn dedup_devices(devices: &mut Vec<DiscoveredDevice>) {
    devices.sort_by(|a, b| {
        dedup_key(a)
            .cmp(&dedup_key(b))
            .then_with(|| a.latency_ms.cmp(&b.latency_ms))
    });
    devices.dedup_by(|a, b| dedup_key(a) == dedup_key(b));
}

/// 去重键：UUID 存在时（机器指纹或 opt-out 的一次性实例 ID）按 (UUID, PID, 源端口)
/// 跨网卡合并，IP 置空；UUID 缺失时回退到 (IP, PID, 源端口)。
/// 源端口用于区分同一进程内的多个服务实例（各自绑定不同端口）；
/// 同一实例跨网卡的响应源端口相同，仍会被合并。
/// 已知局限：克隆 VM/容器可能产生相同的 UUID+PID，此时不同机器可能被误合并，
/// 详见 README 注意事项
fn dedup_key(device: &DiscoveredDevice) -> (Option<&str>, Option<u32>, Ipv4Addr, u16) {
    match device.machine_uuid.as_deref() {
        Some(uuid) => (
            Some(uuid),
            device.pid,
            Ipv4Addr::UNSPECIFIED,
            device.source_port,
        ),
        None => (None, device.pid, device.ip, device.source_port),
    }
}

/// 解析一条响应报文
fn parse_response(
    received_data: &[u8],
    src: SocketAddr,
    latency: Duration,
    ports: &[u16],
) -> Option<DiscoveredDevice> {
    let (msg_type, json) = match decode_message(received_data) {
        Ok(message) => message,
        Err(err) => {
            tracing::debug!(src = %src, error = %err, "received invalid message");
            return None;
        }
    };

    if msg_type != MSG_TYPE_RESPONSE {
        return None;
    }

    let SocketAddr::V4(src_addr) = src else {
        return None;
    };
    let ip = *src_addr.ip();
    let source_port = src_addr.port();

    if !ports.contains(&source_port) {
        tracing::debug!(port = source_port, "response from unexpected port");
        return None;
    }

    // 从 JSON 中提取 UUID、PID 和 custom 数据（宽松解析，与服务端共享结构定义）
    let payload = ResponsePayload::from_value(json.as_ref());

    tracing::debug!(
        ip = %ip,
        port = source_port,
        uuid = ?payload.uuid,
        pid = ?payload.pid,
        latency_ms = latency.as_millis(),
        "found device"
    );

    Some(DiscoveredDevice {
        ip,
        data: payload.custom,
        source_port,
        machine_uuid: payload.uuid,
        pid: payload.pid,
        latency_ms: latency.as_millis().min(u32::MAX as u128) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(
        ip: &str,
        port: u16,
        uuid: Option<&str>,
        pid: Option<u32>,
        latency_ms: u32,
    ) -> DiscoveredDevice {
        DiscoveredDevice {
            ip: ip.parse().unwrap(),
            data: None,
            source_port: port,
            machine_uuid: uuid.map(str::to_string),
            pid,
            latency_ms,
        }
    }

    #[test]
    fn dedup_keeps_lowest_latency_per_instance() {
        let mut devices = vec![
            device("10.0.0.1", 10001, Some("m1"), Some(7), 30),
            // 同一实例从另一网卡响应（IP 不同），应合并并保留更低延迟
            device("10.0.0.2", 10001, Some("m1"), Some(7), 10),
            // 同机不同进程，不应合并
            device("10.0.0.1", 10001, Some("m1"), Some(8), 5),
        ];
        dedup_devices(&mut devices);
        assert_eq!(devices.len(), 2);
        assert!(
            devices
                .iter()
                .any(|d| d.pid == Some(7) && d.latency_ms == 10)
        );
    }

    #[test]
    fn dedup_keeps_same_process_instances_on_different_ports() {
        // 同一进程内的两个服务实例（UUID/PID 相同、端口不同）不应合并
        let mut devices = vec![
            device("10.0.0.1", 10001, Some("m1"), Some(7), 3),
            device("10.0.0.1", 10010, Some("m1"), Some(7), 5),
            // 同一实例跨网卡（源端口相同）仍应合并
            device("10.0.0.2", 10001, Some("m1"), Some(7), 1),
        ];
        dedup_devices(&mut devices);
        assert_eq!(devices.len(), 2);
        assert!(
            devices
                .iter()
                .any(|d| d.source_port == 10001 && d.latency_ms == 1)
        );
        assert!(devices.iter().any(|d| d.source_port == 10010));
    }

    #[test]
    fn dedup_merges_cross_nic_with_instance_id_and_no_pid() {
        // opt-out：uuid 为一次性实例 ID、pid 缺失，仍应按 (uuid, 源端口) 跨网卡合并
        let mut devices = vec![
            device("10.0.0.1", 10001, Some("inst-1"), None, 30),
            device("10.0.0.2", 10001, Some("inst-1"), None, 10),
            // 不同实例 ID 不应合并
            device("10.0.0.1", 10001, Some("inst-2"), None, 5),
        ];
        dedup_devices(&mut devices);
        assert_eq!(devices.len(), 2);
        assert!(
            devices
                .iter()
                .any(|d| d.machine_uuid.as_deref() == Some("inst-1") && d.latency_ms == 10)
        );
    }

    #[test]
    fn dedup_falls_back_to_ip_port_without_uuid() {
        let mut devices = vec![
            device("10.0.0.1", 10001, None, None, 20),
            device("10.0.0.1", 10001, None, None, 5),
            // 同 IP 不同源端口视为不同实例
            device("10.0.0.1", 10010, None, None, 1),
        ];
        dedup_devices(&mut devices);
        assert_eq!(devices.len(), 2);
        assert!(
            devices
                .iter()
                .any(|d| d.source_port == 10001 && d.latency_ms == 5)
        );
    }
}

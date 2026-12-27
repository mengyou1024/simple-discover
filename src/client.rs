use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    net::UdpSocket,
    time::{Instant, sleep_until, timeout_at},
};

use crate::{
    DiscoverConfig, DiscoverError, DiscoveredDevice, MSG_TYPE_RESPONSE, PROTOCOL_BUFFER_SIZE,
    decode_message, encode_request,
};

struct ClientSocket {
    socket: Arc<UdpSocket>,
    /// 发送目标地址：普通网卡为组播地址，回环接口为本机单播地址
    target_ip: Ipv4Addr,
}

/// 组播 TTL 固定为 1，限制在本链路内，避免跨子网传播
const MULTICAST_TTL: u32 = 1;

/// 设备发现客户端
pub struct DiscoverClient {
    config: DiscoverConfig,
}

impl Default for DiscoverClient {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscoverClient {
    /// 创建一个发现客户端，使用默认配置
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
    pub async fn discover(&self, timeout: Duration) -> crate::Result<Vec<DiscoveredDevice>> {
        if self.config.ports.is_empty() {
            return Err(DiscoverError::InvalidConfig(
                "ports must not be empty".to_string(),
            ));
        }

        // 获取所有可用的 IPv4 网络接口
        let interfaces = local_ip_address::list_afinet_netifas()
            .map_err(|e| DiscoverError::Other(e.to_string()))?;

        // 为每个有效的 IPv4 接口创建 socket 并加入组播组
        let mut sockets: Vec<ClientSocket> = Vec::new();
        let mut seen_ips = HashSet::new();

        for (name, addr) in &interfaces {
            let IpAddr::V4(ip) = addr else {
                continue;
            };

            if !seen_ips.insert(*ip) {
                log::debug!("Skipping duplicate interface IP: {}", ip);
                continue;
            }

            if ip.is_loopback() {
                if !self.config.include_loopback {
                    log::debug!("Skipping loopback interface: {}", name);
                    continue;
                }

                // 回环地址使用单播，避免部分系统不支持回环组播
                if let Ok(socket) = UdpSocket::bind(SocketAddrV4::new(*ip, 0)).await {
                    log::debug!("Using loopback interface {} ({}) with unicast", name, ip);
                    sockets.push(ClientSocket {
                        socket: Arc::new(socket),
                        target_ip: *ip,
                    });
                }
                continue;
            }

            // 绑定到指定接口的 IP
            let bind_addr = SocketAddrV4::new(*ip, 0);
            match UdpSocket::bind(bind_addr).await {
                Ok(socket) => {
                    // 尝试加入组播组
                    if socket
                        .join_multicast_v4(self.config.multicast_addr, *ip)
                        .is_ok()
                    {
                        if let Err(err) = socket.set_multicast_ttl_v4(MULTICAST_TTL) {
                            log::debug!(
                                "Failed to set multicast TTL on interface {} ({}): {}",
                                name,
                                ip,
                                err
                            );
                        }
                        log::debug!("Joined multicast group on interface {} ({})", name, ip);
                        sockets.push(ClientSocket {
                            socket: Arc::new(socket),
                            target_ip: self.config.multicast_addr,
                        });
                    } else {
                        log::warn!(
                            "Failed to join multicast group on interface {} ({})",
                            name,
                            ip
                        );
                    }
                }
                Err(err) => {
                    log::debug!(
                        "Failed to bind socket on interface {} ({}): {}",
                        name,
                        ip,
                        err
                    );
                }
            }
        }

        // 仅回环环境（如容器/CI）下自动回退到本机单播发现
        if sockets.is_empty() {
            match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).await {
                Ok(socket) => {
                    log::debug!(
                        "No non-loopback interface available, falling back to loopback unicast"
                    );
                    sockets.push(ClientSocket {
                        socket: Arc::new(socket),
                        target_ip: Ipv4Addr::LOCALHOST,
                    });
                }
                Err(err) => {
                    log::debug!("Failed to bind loopback socket: {}", err);
                }
            }
        }

        if sockets.is_empty() {
            return Err(DiscoverError::NoAvailableInterface);
        }

        log::debug!("Created {} sockets for discovery", sockets.len());

        // 编码请求消息
        let request_buf = encode_request();

        let instant = Instant::now();
        let deadline = instant + timeout;
        let last_send = Arc::new(Mutex::new(instant));

        // 首次发送请求
        Self::send_requests(&sockets, &request_buf, &self.config.ports).await;
        *last_send.lock().unwrap() = Instant::now();

        log::info!(
            "Sent requests to {}:[{:?}] from {} interfaces",
            self.config.multicast_addr,
            self.config.ports,
            sockets.len()
        );

        // 每个 socket 持续接收直到超时，收集所有响应
        let ports = Arc::new(self.config.ports.clone());
        let mut join_handles = Vec::with_capacity(sockets.len());

        for entry in &sockets {
            let socket = entry.socket.clone();
            let ports = ports.clone();
            let last_send = last_send.clone();
            let join_handle = tokio::spawn(async move {
                Self::socket_receive_responses(socket, deadline, last_send, ports).await
            });

            join_handles.push(join_handle);
        }

        // 在超时窗口内周期性重发请求，降低 UDP 丢包导致的漏发现
        let resend_interval = self.config.resend_interval;
        if !resend_interval.is_zero() {
            let mut next_send = instant + resend_interval.min(timeout);
            while next_send < deadline {
                sleep_until(next_send).await;
                if Instant::now() >= deadline {
                    break;
                }
                Self::send_requests(&sockets, &request_buf, &self.config.ports).await;
                *last_send.lock().unwrap() = Instant::now();
                next_send = Instant::now() + resend_interval;
            }
        }

        let mut devices = Vec::new();
        for handle in join_handles {
            match handle.await {
                Ok(mut found) => devices.append(&mut found),
                Err(err) => log::warn!("Receive task failed: {}", err),
            }
        }

        // 去重：同一实例保留延迟最低的记录
        devices.sort_by(|a, b| {
            dedup_key(a)
                .cmp(&dedup_key(b))
                .then_with(|| a.latency_ms.cmp(&b.latency_ms))
        });
        devices.dedup_by(|a, b| dedup_key(a) == dedup_key(b));

        log::info!("Discovery completed, found {} devices", devices.len());

        Ok(devices)
    }

    async fn send_requests(sockets: &[ClientSocket], request_buf: &[u8], ports: &[u16]) {
        for entry in sockets {
            for port in ports {
                let target = SocketAddrV4::new(entry.target_ip, *port);
                if let Err(err) = entry.socket.send_to(request_buf, target).await {
                    log::debug!(
                        "Failed to send request via {:?}: {}",
                        entry.socket.local_addr(),
                        err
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
                    }
                }
                Ok(Err(err)) => {
                    // Windows 上向未监听端口发包可能收到 ICMP 触发的错误，继续接收直到超时
                    log::debug!("Recv error from {:?}: {}", socket.local_addr(), err);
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
}

/// 去重键：优先使用 (UUID, PID)，缺失时回退到 (IP, 源端口)，避免跨机器误合并
fn dedup_key(device: &DiscoveredDevice) -> (Option<&str>, Option<u32>, Ipv4Addr, u16) {
    match (device.machine_uuid.as_deref(), device.pid) {
        (Some(uuid), Some(pid)) => (Some(uuid), Some(pid), Ipv4Addr::UNSPECIFIED, 0),
        _ => (None, device.pid, device.ip, device.source_port),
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
            log::debug!("Received invalid message from {}: {}", src, err);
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
        log::debug!("Received response from unexpected port: {}", source_port);
        return None;
    }

    // 从 JSON 中提取 UUID、PID 和 custom 数据
    let mut machine_uuid = None;
    let mut pid = None;
    let mut custom_data = None;

    if let Some(data_obj) = json.as_ref().and_then(|v| v.as_object()) {
        // 提取 uuid
        if let Some(uuid_val) = data_obj.get("uuid")
            && let Some(uuid_str) = uuid_val.as_str()
        {
            machine_uuid = Some(uuid_str.to_string());
        }

        // 提取 pid
        if let Some(pid_val) = data_obj.get("pid")
            && let Some(pid_num) = pid_val.as_u64()
            && let Ok(pid_num) = u32::try_from(pid_num)
        {
            pid = Some(pid_num);
        }

        // 提取 custom 字段（用户自定义数据）
        if let Some(custom_val) = data_obj.get("custom")
            && !custom_val.is_null()
        {
            custom_data = Some(custom_val.clone());
        }
    }

    log::debug!(
        "Found device at {}:{} \n   UUID: {}\n   PID : {:?}\n   Latency: {:?}",
        ip,
        source_port,
        machine_uuid.as_deref().unwrap_or("N/A"),
        pid,
        latency
    );

    Some(DiscoveredDevice {
        ip,
        data: custom_data,
        source_port,
        machine_uuid,
        pid,
        latency_ms: latency.as_millis().min(u32::MAX as u128) as u32,
    })
}

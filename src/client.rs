use std::{
    net::{IpAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};

use futures::future::join_all;
use tokio::{
    net::UdpSocket,
    time::{Instant, timeout_at},
};

use crate::{
    DiscoverConfig, DiscoverError, DiscoveredDevice, MSG_TYPE_RESPONSE, PROTOCOL_BUFFER_SIZE,
    decode_message, encode_request,
};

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
        // 获取所有可用的 IPv4 网络接口
        let interfaces = local_ip_address::list_afinet_netifas()
            .map_err(|e| DiscoverError::Other(e.to_string()))?;

        // 为每个有效的 IPv4 接口创建 socket 并加入组播组
        let mut sockets = Vec::new();

        for (name, addr) in &interfaces {
            let IpAddr::V4(ip) = addr else {
                continue;
            };

            // 跳过回环地址
            if ip.is_loopback() {
                log::debug!("Skipping loopback interface: {}", name);
                continue;
            }

            // 绑定到指定接口的 IP
            let bind_addr = SocketAddrV4::new(*ip, 0);
            if let Ok(socket) = UdpSocket::bind(bind_addr).await {
                // 尝试加入组播组
                if socket
                    .join_multicast_v4(self.config.multicast_addr, *ip)
                    .is_ok()
                {
                    log::debug!("Joined multicast group on interface {} ({})", name, ip);
                    sockets.push((socket, *ip));
                } else {
                    log::warn!(
                        "Failed to join multicast group on interface {} ({})",
                        name,
                        ip
                    );
                }
            }
        }

        if sockets.is_empty() {
            return Err(DiscoverError::NoAvailablePort);
        }

        log::info!(
            "Created {} sockets for discovery, {:?}",
            sockets.len(),
            sockets.iter().map(|s| s.1)
        );

        // 编码请求消息
        let request_buf = encode_request();

        // 向所有 socket 和所有端口发送请求
        for (socket, _ip) in &sockets {
            for port in &self.config.ports {
                let multiaddr = SocketAddrV4::new(self.config.multicast_addr, *port);
                if let Err(err) = socket.send_to(&request_buf, multiaddr).await {
                    log::warn!(
                        "Failed to send request via {:?}: {}",
                        socket.local_addr(),
                        err
                    );
                }
            }
        }

        log::info!(
            "Sent requests to {}:[{:?}] from {} interfaces",
            self.config.multicast_addr,
            self.config.ports,
            sockets.len()
        );

        let instant = Instant::now();

        let mut join_handles = vec![];
        let ports = Arc::new(self.config.ports.clone());

        for (socket, _ip) in sockets.into_iter() {
            let ports = ports.clone();
            let join_handle = tokio::spawn(async move {
                Self::socket_receive_response(socket, timeout, instant, ports).await
            });

            join_handles.push(join_handle);
        }

        let mut devices = join_all(join_handles)
            .await
            .into_iter()
            .filter_map(Result::unwrap_or_default)
            .collect::<Vec<_>>();

        // 去重：基于 UUID + PID，保留延迟最低的设备
        devices.sort_by(|a, b| {
            // 首先按 UUID 和 PID 排序
            let key_a = (&a.machine_uuid, a.pid);
            let key_b = (&b.machine_uuid, b.pid);

            match key_a.cmp(&key_b) {
                std::cmp::Ordering::Equal => {
                    // 如果是同一设备，按延迟升序排序（延迟低的在前）
                    a.latency_ms.cmp(&b.latency_ms)
                }
                other => other,
            }
        });

        // 去重：对于相同的 UUID + PID，只保留第一个（即延迟最低的）
        devices.dedup_by(|a, b| a.machine_uuid == b.machine_uuid && a.pid == b.pid);

        log::info!("Discovery completed, found {} devices", devices.len());

        Ok(devices)
    }

    async fn socket_receive_response(
        socket: UdpSocket,
        timeout: Duration,
        instant: Instant,
        ports: Arc<Vec<u16>>,
    ) -> Option<DiscoveredDevice> {
        let mut buf = vec![0u8; PROTOCOL_BUFFER_SIZE];

        match timeout_at(instant + timeout, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, src))) => {
                // 计算延迟（从请求发送开始到收到响应的时间）
                let latency = instant.elapsed();

                let received_data = &buf[..len];

                // 尝试解码消息
                if let Ok((msg_type, json)) = decode_message(received_data) {
                    if msg_type == MSG_TYPE_RESPONSE {
                        // 从源地址提取 IP 和端口
                        if let std::net::SocketAddr::V4(src_addr) = src {
                            let ip = *src_addr.ip();
                            let source_port = src_addr.port();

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
                                {
                                    pid = Some(pid_num as u32);
                                }

                                // 提取 custom 字段（用户自定义数据）
                                if let Some(custom_val) = data_obj.get("custom")
                                    && !custom_val.is_null()
                                {
                                    custom_data = Some(custom_val.clone());
                                }
                            }

                            log::info!(
                                "Found device at {}:{} \n   UUID: {}\n   PID : {:?}\n   Latency: {:?}",
                                ip,
                                source_port,
                                machine_uuid.as_deref().unwrap_or("N/A"),
                                pid,
                                latency
                            );

                            if ports.contains(&source_port) {
                                return Some(DiscoveredDevice {
                                    ip,
                                    data: custom_data,
                                    source_port,
                                    machine_uuid,
                                    pid,
                                    latency_ms: latency.as_millis() as u32,
                                });
                            } else {
                                log::warn!(
                                    "Received response from unexpected port: {}",
                                    source_port
                                );
                            }
                        }
                    }
                } else {
                    log::warn!("Received invalid message from {}", src);
                }
            }
            Ok(Err(err)) => {
                log::error!("Recv error from {:?}: {}", socket.local_addr(), err);
            }
            Err(_) => {}
        }
        None
    }
}

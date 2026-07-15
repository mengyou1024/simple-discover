use std::{
    net::{IpAddr, SocketAddrV4},
    time::Duration,
};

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
        let instant = Instant::now();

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
            match UdpSocket::bind(bind_addr).await {
                Ok(socket) => {
                    // 尝试加入组播组
                    if socket
                        .join_multicast_v4(self.config.multicast_addr, *ip)
                        .is_ok()
                    {
                        log::info!("Joined multicast group on interface {} ({})", name, ip);
                        sockets.push((socket, *ip));
                    } else {
                        log::warn!(
                            "Failed to join multicast group on interface {} ({})",
                            name,
                            ip
                        );
                    }
                }
                Err(err) => {
                    log::warn!("Failed to bind to interface {} ({}): {}", name, ip, err);
                }
            }
        }

        if sockets.is_empty() {
            return Err(DiscoverError::NoAvailablePort);
        }

        log::info!("Created {} sockets for discovery", sockets.len());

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

        // 使用较大的缓冲区以支持自定义数据
        let mut buf = [0u8; PROTOCOL_BUFFER_SIZE];
        let mut devices = vec![];

        // 从所有 socket 接收响应
        loop {
            let mut received_any = false;

            for (socket, _ip) in &sockets {
                match timeout_at(instant + timeout, socket.recv_from(&mut buf)).await {
                    Ok(Ok((len, src))) => {
                        received_any = true;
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

                                    if let Some(data_obj) =
                                        json.as_ref().and_then(|v| v.as_object())
                                    {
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
                                        "Found device at {}:{} (UUID: {}, PID: {:?})",
                                        ip,
                                        source_port,
                                        machine_uuid.as_deref().unwrap_or("N/A"),
                                        pid
                                    );

                                    if self.config.ports.contains(&source_port) {
                                        devices.push(DiscoveredDevice {
                                            ip,
                                            data: custom_data,
                                            source_port,
                                            machine_uuid,
                                            pid,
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
                    Err(_) => {
                        // 超时，继续检查其他 socket
                    }
                }
            }

            // 如果所有 socket 都超时了，退出循环
            if !received_any {
                break;
            }
        }

        // 去重：基于 UUID + PID（同一机器上的同一进程只保留一个）
        devices.sort_by_key(|a| (a.machine_uuid.clone(), a.pid));
        devices.dedup_by(|a, b| a.machine_uuid == b.machine_uuid && a.pid == b.pid);

        log::info!("Discovery completed, found {} devices", devices.len());

        Ok(devices)
    }
}

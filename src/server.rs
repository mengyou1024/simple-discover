use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::atomic::{AtomicBool, Ordering},
};

use machineid_rs::{Encryption, HWIDComponent, IdBuilder};
use tokio::{net::UdpSocket, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::{
    DiscoverConfig, DiscoverError, MSG_TYPE_REQUEST, PROTOCOL_BUFFER_SIZE, UUID_BUILD_KEY,
    decode_message, encode_response,
};

/// 获取可用的套接字
/// # Arguments
/// * ports: 可用的端口
/// * listen_addr: 自定义监听地址（可选）
/// # Returns
/// 可用的套接字
async fn get_available_socket(ports: &[u16], listen_addr: Ipv4Addr) -> crate::Result<UdpSocket> {
    // 否则尝试所有端口
    for port in ports {
        if let Ok(socket) = UdpSocket::bind(SocketAddrV4::new(listen_addr, *port)).await {
            return Ok(socket);
        } else {
            log::warn!("Port {} is not available", port);
        }
    }
    Err(DiscoverError::NoAvailablePort)
}

/// 获取机器 UUID
fn get_machine_uuid() -> Option<String> {
    let mut builder = IdBuilder::new(Encryption::SHA256);
    builder
        .add_component(HWIDComponent::SystemID)
        .add_component(HWIDComponent::CPUCores)
        .add_component(HWIDComponent::OSName)
        .add_component(HWIDComponent::Username)
        .add_component(HWIDComponent::MachineName)
        .add_component(HWIDComponent::MacAddress)
        .add_component(HWIDComponent::CPUID)
        .add_component(HWIDComponent::DriveSerial);

    builder.build(UUID_BUILD_KEY).ok()
}

/// 获取当前进程 ID
fn get_pid() -> u32 {
    std::process::id()
}

/// 构建响应数据（uuid + pid + custom 嵌套结构）
fn build_response_data(
    machine_uuid: Option<&str>,
    pid: u32,
    custom_data: Option<&serde_json::Value>,
) -> serde_json::Value {
    let mut response_data = serde_json::Map::new();
    response_data.insert(
        "uuid".to_string(),
        machine_uuid
            .map(|uuid| serde_json::Value::String(uuid.to_string()))
            .unwrap_or(serde_json::Value::Null),
    );
    response_data.insert("pid".to_string(), serde_json::Value::Number(pid.into()));
    response_data.insert(
        "custom".to_string(),
        custom_data.cloned().unwrap_or(serde_json::Value::Null),
    );
    serde_json::Value::Object(response_data)
}

/// 处理单个发现请求
/// # Arguments
/// * `socket` - UDP 套接字
/// * `src` - 请求来源地址
/// * `received_data` - 接收到的数据
/// * `multicast_addr` - 组播地址（用于日志）
/// * `response_buf` - 预先编码好的响应报文
async fn handle_discover_request(
    socket: &UdpSocket,
    src: SocketAddr,
    received_data: &[u8],
    multicast_addr: Ipv4Addr,
    response_buf: &[u8],
) {
    // 尝试解码消息
    match decode_message(received_data) {
        Ok((MSG_TYPE_REQUEST, _json)) => {
            log::debug!("recv request from {} at multicast {}", src, multicast_addr);
            match socket.send_to(response_buf, src).await {
                Ok(_) => log::debug!("send response to {}", src),
                Err(err) => log::error!("send error: {}", err),
            }
        }
        Ok(_) => {}
        Err(err) => {
            log::warn!("decode message error from {}: {}", src, err);
        }
    }
}

/// 发现服务器
pub struct DiscoverServer {
    cancellation_token: CancellationToken,
    config: DiscoverConfig,
    custom_data: Option<serde_json::Value>,
    machine_uuid: Option<String>,
    pid: u32,
    started: AtomicBool,
}

impl Drop for DiscoverServer {
    fn drop(&mut self) {
        self.cancellation_token.cancel();
    }
}

impl Default for DiscoverServer {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscoverServer {
    /// 创建一个发现服务，使用默认配置
    pub fn new() -> Self {
        Self::with_config(DiscoverConfig::default())
    }

    /// 创建一个发现服务，使用自定义配置
    pub fn with_config(config: DiscoverConfig) -> Self {
        Self {
            cancellation_token: CancellationToken::new(),
            config,
            custom_data: None,
            machine_uuid: get_machine_uuid(),
            pid: get_pid(),
            started: AtomicBool::new(false),
        }
    }

    /// 设置自定义数据（便捷方法）
    /// # Arguments
    /// * `data` - 实现了 Serialize trait 的数据
    /// # Panics
    /// 数据无法序列化为 JSON
    /// 编码后的响应超过协议缓冲区大小
    pub fn with_custom_data<T: serde::Serialize>(mut self, data: T) -> Self {
        let value = match serde_json::to_value(data) {
            Ok(value) => value,
            Err(err) => panic!("Failed to serialize custom data to JSON: {}", err),
        };

        // 使用完整响应（含 uuid/pid/custom 包装）校验实际编码长度
        let response_data =
            build_response_data(self.machine_uuid.as_deref(), self.pid, Some(&value));
        match encode_response(Some(&response_data)) {
            Ok(buf) if buf.len() <= PROTOCOL_BUFFER_SIZE => {
                self.custom_data = Some(value);
            }
            Ok(buf) => panic!(
                "Custom data is too large: encoded response is {} bytes, maximum is {} bytes",
                buf.len(),
                PROTOCOL_BUFFER_SIZE
            ),
            Err(err) => panic!("Failed to encode custom data: {}", err),
        }

        self
    }

    /// 启动服务
    pub async fn start(&self) -> crate::Result<JoinHandle<()>> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err(DiscoverError::AlreadyStarted);
        }

        match self.start_inner().await {
            Ok(handle) => Ok(handle),
            Err(err) => {
                self.started.store(false, Ordering::SeqCst);
                Err(err)
            }
        }
    }

    async fn start_inner(&self) -> crate::Result<JoinHandle<()>> {
        let socket = get_available_socket(&self.config.ports, self.config.listen_addr).await?;

        for (_, addr) in local_ip_address::list_afinet_netifas()
            .map_err(|e| DiscoverError::Other(e.to_string()))?
        {
            let IpAddr::V4(addr) = addr else {
                continue;
            };

            // 加入组播
            if socket
                .join_multicast_v4(self.config.multicast_addr, addr)
                .is_err()
            {
                log::warn!("Failed to join multicast group, ip: {}", addr);
            }
        }

        // 响应内容与请求无关，预先编码一次即可
        let response_data = build_response_data(
            self.machine_uuid.as_deref(),
            self.pid,
            self.custom_data.as_ref(),
        );
        let response_buf = encode_response(Some(&response_data))?;

        log::info!("start discover server: {}", socket.local_addr()?);

        let cancellation_token = self.cancellation_token.clone();
        let multicast_addr = self.config.multicast_addr;

        Ok(tokio::spawn(async move {
            // 使用较大的缓冲区以支持自定义数据
            let mut buf = [0u8; PROTOCOL_BUFFER_SIZE];
            loop {
                tokio::select! {
                    _ = cancellation_token.cancelled() => break,
                    result = socket.recv_from(&mut buf) => {
                        log::debug!("recv {:?}", result);
                        if let Ok((len, src)) = result {
                            // 处理发现请求
                            handle_discover_request(
                                &socket,
                                src,
                                &buf[..len],
                                multicast_addr,
                                &response_buf,
                            ).await;
                        }
                    }
                };
            }
            log::info!("stop discover server");
        }))
    }

    /// 停止服务
    pub fn stop(self) {
        drop(self);
    }
}

use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};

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

/// 处理单个发现请求
/// # Arguments
/// * `socket` - UDP 套接字
/// * `src` - 请求来源地址
/// * `received_data` - 接收到的数据
/// * `multicast_addr` - 组播地址（用于日志）
/// * `custom_data` - 自定义数据
async fn handle_discover_request(
    socket: &UdpSocket,
    src: std::net::SocketAddr,
    received_data: &[u8],
    multicast_addr: Ipv4Addr,
    custom_data: Option<&serde_json::Value>,
) {
    // 尝试解码消息
    match decode_message(received_data) {
        Ok((msg_type, _json)) => {
            if msg_type == MSG_TYPE_REQUEST {
                log::info!("recv request from {} at multicast {}", src, multicast_addr);

                // 构建响应数据，使用嵌套结构
                let mut response_data = serde_json::Map::new();

                // 添加机器 UUID
                if let Some(uuid) = get_machine_uuid() {
                    response_data.insert("uuid".to_string(), serde_json::Value::String(uuid));
                } else {
                    response_data.insert("uuid".to_string(), serde_json::Value::Null);
                }

                // 添加进程 ID
                response_data.insert(
                    "pid".to_string(),
                    serde_json::Value::Number(get_pid().into()),
                );

                // 添加自定义数据（放在 custom 字段中，可以为 null）
                response_data.insert(
                    "custom".to_string(),
                    custom_data.cloned().unwrap_or(serde_json::Value::Null),
                );

                let merged_data = serde_json::Value::Object(response_data);

                // 编码响应
                match encode_response(Some(&merged_data)) {
                    Ok(response_buf) => match socket.send_to(&response_buf, src).await {
                        Ok(_) => log::info!("send response to {}", src),
                        Err(err) => log::error!("send error: {}", err),
                    },
                    Err(err) => log::error!("encode response error: {}", err),
                }
            }
        }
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
        }
    }

    /// 设置自定义数据（便捷方法）
    /// # Arguments
    /// * `data` - 实现了 Serialize trait 的数据
    /// # Panics
    /// 数据无法序列化为 JSON
    /// 数据太大
    pub fn with_custom_data<T: serde::Serialize>(mut self, data: T) -> Self {
        match serde_json::to_value(data) {
            Ok(value) => {
                if encode_response(Some(&value)).unwrap().len() > PROTOCOL_BUFFER_SIZE {
                    panic!("Custom data is too large");
                }
                self.custom_data = Some(value)
            }
            Err(err) => panic!("Failed to serialize custom data to JSON: {}", err),
        }
        self
    }

    /// 启动服务
    pub async fn start(&self) -> crate::Result<JoinHandle<()>> {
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

        log::info!("start discover server: {}", socket.local_addr()?);

        let cancellation_token = self.cancellation_token.clone();
        let multicast_addr = self.config.multicast_addr;
        let custom_data = self.custom_data.clone();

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
                                custom_data.as_ref(),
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

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use machineid_rs::{Encryption, HWIDComponent, IdBuilder};
use tokio::{net::UdpSocket, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::{
    DiscoverConfig, DiscoverError, MAX_RESPONSE_SIZE, MSG_TYPE_REQUEST, PROTOCOL_BUFFER_SIZE,
    UUID_BUILD_KEY, decode_message, encode_response,
};

/// 获取可用的套接字
/// # Arguments
/// * ports: 可用的端口
/// * listen_addr: 自定义监听地址
/// # Returns
/// 可用的套接字
async fn get_available_socket(ports: &[u16], listen_addr: Ipv4Addr) -> crate::Result<UdpSocket> {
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

/// 限速状态定期清理间隔
const RATE_LIMIT_CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
/// 来源 IP 桶闲置多久后清理
const RATE_LIMIT_SOURCE_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// 最多跟踪的来源 IP 数量，防止伪造源地址导致内存无限增长
const MAX_TRACKED_SOURCES: usize = 10_000;

/// 令牌桶
struct TokenBucket {
    tokens: f64,
    capacity: f64,
    rate: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(rate: u32, now: Instant) -> Self {
        let capacity = rate as f64;
        Self {
            tokens: capacity,
            capacity,
            rate: capacity,
            last_refill: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.rate).min(self.capacity);
            self.last_refill = now;
        }
    }

    fn available(&self) -> bool {
        self.tokens >= 1.0
    }

    fn consume(&mut self) {
        self.tokens = (self.tokens - 1.0).max(0.0);
    }
}

/// 服务端请求限速器：同时支持按来源 IP 限速和全局限速
pub(crate) struct RateLimiter {
    per_source_rate: u32,
    global: Option<TokenBucket>,
    sources: HashMap<IpAddr, TokenBucket>,
    last_cleanup: Instant,
}

impl RateLimiter {
    pub(crate) fn new(per_source_rate: u32, global_rate: u32, now: Instant) -> Self {
        let global = if global_rate > 0 {
            Some(TokenBucket::new(global_rate, now))
        } else {
            None
        };
        Self {
            per_source_rate,
            global,
            sources: HashMap::new(),
            last_cleanup: now,
        }
    }

    pub(crate) fn allow(&mut self, src: IpAddr, now: Instant) -> bool {
        if self.per_source_rate == 0 && self.global.is_none() {
            return true;
        }

        if now.saturating_duration_since(self.last_cleanup) >= RATE_LIMIT_CLEANUP_INTERVAL {
            self.sources.retain(|_, bucket| {
                now.saturating_duration_since(bucket.last_refill) < RATE_LIMIT_SOURCE_IDLE_TIMEOUT
            });
            self.last_cleanup = now;
        }

        let per_source_rate = self.per_source_rate;
        if per_source_rate > 0
            && !self.sources.contains_key(&src)
            && self.sources.len() >= MAX_TRACKED_SOURCES
        {
            self.sources.clear();
        }

        if let Some(global) = self.global.as_mut() {
            global.refill(now);
            if !global.available() {
                return false;
            }
        }

        if per_source_rate > 0 {
            let bucket = self
                .sources
                .entry(src)
                .or_insert_with(|| TokenBucket::new(per_source_rate, now));
            bucket.refill(now);
            if !bucket.available() {
                return false;
            }
        }

        if let Some(global) = self.global.as_mut() {
            global.consume();
        }
        if let Some(bucket) = self.sources.get_mut(&src) {
            bucket.consume();
        }
        true
    }
}

/// 处理单个发现请求
/// # Arguments
/// * `socket` - UDP 套接字
/// * `src` - 请求来源地址
/// * `received_data` - 接收到的数据
/// * `multicast_addr` - 组播地址（用于日志）
/// * `response_buf` - 预先编码好的响应报文
fn handle_discover_request(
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
            match socket.try_send_to(response_buf, src) {
                Ok(_) => log::debug!("send response to {}", src),
                Err(err) => log::debug!("send error to {}: {}", src, err),
            }
        }
        Ok(_) => {}
        Err(err) => {
            log::debug!("decode message error from {}: {}", src, err);
        }
    }
}

/// 发现服务器
pub struct DiscoverServer {
    cancellation_token: CancellationToken,
    config: DiscoverConfig,
    custom_data: Option<serde_json::Value>,
    machine_uuid: OnceLock<Option<String>>,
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
            machine_uuid: OnceLock::new(),
            pid: get_pid(),
            started: AtomicBool::new(false),
        }
    }

    /// 设置自定义数据（便捷方法）
    /// # Arguments
    /// * `data` - 实现了 Serialize trait 的数据
    /// # Panics
    /// 数据无法序列化为 JSON
    /// 编码后的响应超过 MTU 安全上限
    pub fn with_custom_data<T: serde::Serialize>(self, data: T) -> Self {
        match self.try_with_custom_data(data) {
            Ok(server) => server,
            Err(err) => panic!("{}", err),
        }
    }

    /// 尝试设置自定义数据，失败时返回错误而不是 panic
    /// # Arguments
    /// * `data` - 实现了 Serialize trait 的数据
    pub fn try_with_custom_data<T: serde::Serialize>(mut self, data: T) -> crate::Result<Self> {
        let value = serde_json::to_value(data).map_err(|err| {
            DiscoverError::InvalidConfig(format!(
                "Failed to serialize custom data to JSON: {}",
                err
            ))
        })?;

        // 使用完整响应（含 uuid/pid/custom 包装）校验实际编码长度
        let buf = {
            let machine_uuid = self.machine_uuid.get_or_init(get_machine_uuid);
            let response_data =
                build_response_data(machine_uuid.as_deref(), self.pid, Some(&value));
            encode_response(Some(&response_data))?
        };

        if buf.len() > MAX_RESPONSE_SIZE {
            return Err(DiscoverError::InvalidConfig(format!(
                "Custom data is too large: encoded response is {} bytes, maximum is {} bytes",
                buf.len(),
                MAX_RESPONSE_SIZE
            )));
        }

        self.custom_data = Some(value);
        Ok(self)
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
        if self.config.ports.is_empty() {
            return Err(DiscoverError::InvalidConfig(
                "ports must not be empty".to_string(),
            ));
        }

        let socket = get_available_socket(&self.config.ports, self.config.listen_addr).await?;

        for (_, addr) in local_ip_address::list_afinet_netifas()
            .map_err(|e| DiscoverError::Other(e.to_string()))?
        {
            let IpAddr::V4(addr) = addr else {
                continue;
            };

            // 回环地址通过单播发现，无需加入组播组
            if addr.is_loopback() {
                continue;
            }

            // 加入组播
            if socket
                .join_multicast_v4(self.config.multicast_addr, addr)
                .is_err()
            {
                log::warn!("Failed to join multicast group, ip: {}", addr);
            }
        }

        // 响应内容与请求无关，预先编码一次即可
        let response_data = {
            let machine_uuid = self.machine_uuid.get_or_init(get_machine_uuid);
            build_response_data(machine_uuid.as_deref(), self.pid, self.custom_data.as_ref())
        };
        let response_buf = encode_response(Some(&response_data))?;

        log::info!("start discover server: {}", socket.local_addr()?);

        let cancellation_token = self.cancellation_token.clone();
        let multicast_addr = self.config.multicast_addr;
        let rate_limit_per_source = self.config.rate_limit_per_source;
        let rate_limit_global = self.config.rate_limit_global;

        Ok(tokio::spawn(async move {
            // 使用较大的缓冲区以支持自定义数据
            let mut buf = [0u8; PROTOCOL_BUFFER_SIZE];
            let mut rate_limiter =
                RateLimiter::new(rate_limit_per_source, rate_limit_global, Instant::now());
            loop {
                tokio::select! {
                    _ = cancellation_token.cancelled() => break,
                    result = socket.recv_from(&mut buf) => {
                        log::debug!("recv {:?}", result);
                        if let Ok((len, src)) = result {
                            if !rate_limiter.allow(src.ip(), Instant::now()) {
                                log::debug!("Rate limited request from {}", src);
                                continue;
                            }
                            // 处理发现请求
                            handle_discover_request(
                                &socket,
                                src,
                                &buf[..len],
                                multicast_addr,
                                &response_buf,
                            );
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

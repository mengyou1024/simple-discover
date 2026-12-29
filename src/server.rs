use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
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

/// 组播刷新间隔的最小值，防止 0 值导致定时器空转
const MIN_REJOIN_INTERVAL: Duration = Duration::from_millis(100);

/// 在所有非回环 IPv4 接口上强制刷新组播成员关系。
///
/// 关键点：先 leave 再 join。仅对已加入的组重复 join 不会触发 IGMP Report，
/// 必须先 leave 才能通过后续 join 重发 Report，用于修复：
/// - 交换机 IGMP snooping 无 querier 时组被剪枝；
/// - 网卡复位/禁用重启后 OS 层成员关系丢失；
/// - 接口 IP 变化（DHCP 重分配）后新接口未加组；
/// - 程序启动时网络未就绪导致的初始 join 失败（后续 tick 自动补上）。
///
/// 单个接口的 join 失败会被忽略，下一个刷新周期自动重试。
fn rejoin_multicast(socket: &UdpSocket, multicast_addr: Ipv4Addr) {
    let Ok(interfaces) = local_ip_address::list_afinet_netifas() else {
        log::warn!("rejoin_multicast: failed to list network interfaces");
        return;
    };

    for (_, addr) in interfaces {
        let IpAddr::V4(ip) = addr else {
            continue;
        };

        // 回环接口不参与组播发现
        if ip.is_loopback() {
            continue;
        }

        let _ = socket.leave_multicast_v4(multicast_addr, ip);
        match socket.join_multicast_v4(multicast_addr, ip) {
            Ok(_) => log::debug!("re-joined multicast group {} on {}", multicast_addr, ip),
            Err(err) => {
                log::debug!(
                    "join multicast group {} on {} failed: {}",
                    multicast_addr,
                    ip,
                    err
                )
            }
        }
    }
}

/// 任务退出守卫：无论接收循环如何结束（正常停止、panic、future 被 drop），
/// 都复位 started 标志，使调用方可以重新 start()，避免服务永久失联
struct StartedGuard(Arc<AtomicBool>);

impl Drop for StartedGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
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
    started: Arc<AtomicBool>,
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
            started: Arc::new(AtomicBool::new(false)),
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

        // 初始加入组播。失败（如启动时网络未就绪）不再致命，
        // 接收循环内的定期刷新会随网络恢复自动补上
        //
        // 故障注入：跳过初始 join，复现"启动时网络未就绪"的现场状态，
        // 用于对比测试定期刷新的自愈能力
        #[cfg(test)]
        let skip_initial_join = self.config.fault_skip_initial_join;
        #[cfg(not(test))]
        let skip_initial_join = false;

        if !skip_initial_join {
            rejoin_multicast(&socket, self.config.multicast_addr);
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
        let rejoin_interval = self.config.rejoin_interval.max(MIN_REJOIN_INTERVAL);
        let started = self.started.clone();

        Ok(tokio::spawn(async move {
            // 任务退出（含 panic）后复位 started，允许调用方重新 start()
            let _started_guard = StartedGuard(started);

            // 使用较大的缓冲区以支持自定义数据
            let mut buf = [0u8; PROTOCOL_BUFFER_SIZE];
            let mut rate_limiter =
                RateLimiter::new(rate_limit_per_source, rate_limit_global, Instant::now());

            let mut rejoin = tokio::time::interval(rejoin_interval);
            // 跳过立即触发的首个 tick（初始 join 已在 start_inner 完成）
            rejoin.reset();
            rejoin.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    _ = cancellation_token.cancelled() => break,
                    // 定期强制刷新组播成员关系（leave+join 重发 IGMP Report），
                    // 自愈网络状态丢失，无需重启进程
                    _ = rejoin.tick() => rejoin_multicast(&socket, multicast_addr),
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

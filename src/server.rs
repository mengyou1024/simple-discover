//! 发现服务端：绑定可用端口应答发现请求。
//!
//! 可靠性机制（间隔与限速均为内部固定值，不对外暴露）：
//! - 组播成员关系自愈：周期性 leave+join 重发 IGMP Report（见 [`crate::net::rejoin_multicast`]），
//!   成员关系完全未建立时（如启动时网络未就绪）按指数退避快速重试，成功后恢复稳态周期；
//! - 接收循环监督：接收 task panic 或持续接收错误（疑似 socket 卡死）后自动冷却、
//!   重建套接字、重新加组并重启（见 [`supervise`]）；连续快速失败时冷却指数退避，
//!   某轮健康运行足够久后复位。

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use machineid_rs::{Encryption, HWIDComponent, IdBuilder};
use tokio::{net::UdpSocket, sync::watch, task::JoinHandle};

use crate::{
    DiscoverConfig, DiscoverError,
    net::{bind_first_available, rejoin_multicast},
    protocol::{
        MAX_RESPONSE_SIZE, MSG_TYPE_REQUEST, PROTOCOL_BUFFER_SIZE, ResponsePayload, decode_message,
        encode_response, is_plausible_frame,
    },
    rate_limit::RateLimiter,
};

/// UUID生成器使用的key
const UUID_BUILD_KEY: &str = "simple-discover";
/// 机器 UUID 为 SHA256 十六进制串（`Encryption::SHA256`），长度固定 64 字符。
/// with_custom_data 用它做占位上界校验编码长度，避免同步 builder 查询硬件信息
const MACHINE_UUID_HEX_LEN: usize = 64;

/// 服务端组播成员关系周期性刷新间隔（固定）。
/// 网卡复位/组播被交换机剪枝等状态丢失后最迟经此周期自愈；
/// 过小会无谓多发 IGMP 报文，过大则故障恢复变慢
const REJOIN_INTERVAL: Duration = Duration::from_secs(30);
/// 组播加入全部失败时的退避重试起始间隔：成员关系未建立（如启动时网络未就绪）
/// 时从该值开始快速重试，每次失败翻倍，封顶 `REJOIN_INTERVAL`，成功后恢复稳态周期
const REJOIN_RETRY_MIN: Duration = Duration::from_secs(1);
/// 服务端响应限速（固定）：每来源 IP 每秒最大响应数
const RATE_LIMIT_PER_SOURCE: u32 = 50;
/// 服务端响应限速（固定）：全局每秒最大响应数
const RATE_LIMIT_GLOBAL: u32 = 500;
/// 接收循环失败后重建套接字的基础冷却时间：避免持续失败时高频重建循环，
/// 同时给失败轮套接字留出彻底释放时间
const PANIC_RESTART_COOLDOWN: Duration = Duration::from_secs(1);
/// 重建冷却/绑定退避的上限：端口被长期占用或持续快速失败时避免无限刷日志
const MAX_RESTART_DELAY: Duration = Duration::from_secs(30);
/// 某轮接收循环健康运行达到此时长后，将连续失败退避复位为基础冷却
const HEALTHY_UPTIME_RESET: Duration = Duration::from_secs(30);
/// 连续接收错误达到此数（期间无任何成功接收）判定 socket 卡死，请求监督重建
const MAX_CONSECUTIVE_RECV_ERRORS: u32 = 100;

/// 接收循环的运行时上下文（启动后不可变），panic 重建的各轮之间共享
struct RecvCtx {
    multicast_addr: Ipv4Addr,
    /// 预先编码好的响应报文（响应内容与请求无关，编码一次即可）
    response_buf: Arc<[u8]>,
    /// 故障注入：首轮接收循环收到首个数据报即 panic（早于解码/应答，仅测试构建）
    #[cfg(test)]
    panic_on_first_request: bool,
    /// 故障注入：首轮接收循环收到首个数据报即请求重建（早于解码/应答，仅测试构建，
    /// 覆盖"持续接收错误判定卡死 → Rebuild"的监督路径）
    #[cfg(test)]
    rebuild_on_first_request: bool,
}

/// 等待停止信号：通道值变为 true 时返回。主路径是 [`RunningServer::stop`]/Drop
/// 中的 `send(true)`（supervise 自身持有 Sender 副本，运行期间发送端不会被释放）；
/// 发送端全部释放（理论上仅 supervise 退出后的残余接收者可见）按停止兜底。
/// 替代 tokio_util 的 CancellationToken，避免为单一功能引入额外依赖。
async fn wait_stopped(mut rx: watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            // 发送端已释放：无人再能撤销停止，按停止处理
            return;
        }
    }
}

/// 接收循环退出原因，供监督循环决定是否重建
enum RecvExit {
    /// 收到停止/取消，正常退出
    Stopped,
    /// 持续接收错误（疑似 socket 卡死），请求重建套接字
    Rebuild,
}

/// 接收循环：以独立 task 运行，panic 或持续接收错误时可被监督循环整体重建重启（见 [`supervise`]）。
///
/// `joined_at_bind` 表示本轮套接字建立时组播是否至少在一个接口加入成功；
/// 未加入时（如启动时网络未就绪）前几次刷新按指数退避快速重试而非等满周期。
async fn recv_loop(
    socket: UdpSocket,
    stop_rx: watch::Receiver<bool>,
    ctx: Arc<RecvCtx>,
    joined_at_bind: bool,
    panic_on_first_request: bool,
    rebuild_on_first_request: bool,
) -> RecvExit {
    // 使用较大的缓冲区以支持自定义数据
    let mut buf = [0u8; PROTOCOL_BUFFER_SIZE];
    let mut rate_limiter =
        RateLimiter::new(RATE_LIMIT_PER_SOURCE, RATE_LIMIT_GLOBAL, Instant::now());
    let mut consecutive_recv_errors: u32 = 0;

    let mut retry_delay = REJOIN_RETRY_MIN;
    let mut rejoin = tokio::time::interval(REJOIN_INTERVAL);
    rejoin.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // 跳过立即触发的首个 tick（初始 join 已在建组播套接字处完成），按加入结果调度
    rejoin.reset_after(if joined_at_bind {
        REJOIN_INTERVAL
    } else {
        retry_delay
    });

    loop {
        tokio::select! {
            _ = wait_stopped(stop_rx.clone()) => return RecvExit::Stopped,
            // 定期强制刷新组播成员关系（leave+join 重发 IGMP Report），自愈网络状态丢失；
            // 成员关系完全未建立时自动加速为退避重试
            _ = rejoin.tick() => {
                if rejoin_multicast(&socket, ctx.multicast_addr) {
                    retry_delay = REJOIN_RETRY_MIN;
                    rejoin.reset_after(REJOIN_INTERVAL);
                } else {
                    let next = retry_delay;
                    retry_delay = retry_delay.saturating_mul(2).min(REJOIN_INTERVAL);
                    rejoin.reset_after(next);
                }
            }
            result = socket.recv_from(&mut buf) => {
                match result {
                    Ok((len, src)) => {
                        consecutive_recv_errors = 0;
                        // 故障注入：首个数据报即 panic（早于解码/应答），模拟接收 task 因程序缺陷崩溃
                        if panic_on_first_request {
                            panic!("fault injection: panic on first received request");
                        }
                        // 故障注入：首个数据报即请求重建（早于解码/应答），模拟"持续接收错误判定
                        // socket 卡死"触发 Rebuild 的监督路径
                        if rebuild_on_first_request {
                            tracing::debug!("fault injection: request rebuild on first request");
                            return RecvExit::Rebuild;
                        }
                        let data = &buf[..len];
                        // 头部预检：非请求型/明显无关的垃圾报文不消耗限速令牌
                        if !is_plausible_frame(data, MSG_TYPE_REQUEST) {
                            tracing::debug!(src = %src, "ignoring non-protocol packet");
                            continue;
                        }
                        if !rate_limiter.allow(src.ip(), Instant::now()) {
                            tracing::debug!(src = %src, "rate limited request");
                            continue;
                        }
                        // 处理发现请求
                        handle_discover_request(&socket, src, data, &ctx);
                    }
                    Err(err) => {
                        // 接收错误（如 Windows 上 ICMP 触发的 ConnectionReset）：
                        // 短暂退避，避免持续错误时热循环
                        tracing::debug!(error = %err, "recv error");
                        consecutive_recv_errors += 1;
                        if consecutive_recv_errors >= MAX_CONSECUTIVE_RECV_ERRORS {
                            tracing::warn!(
                                consecutive_errors = consecutive_recv_errors,
                                "persistent recv errors, requesting socket rebuild"
                            );
                            return RecvExit::Rebuild;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }
        };
    }
}

/// 监督循环：以子 task 运行接收循环；接收循环 panic 或持续接收错误时冷却后重建套接字、
/// 重新加入组播并重启，正常退出（停止/取消）时随之结束。连续快速失败时冷却指数退避，
/// 某轮健康运行足够久后复位
async fn supervise(
    first_socket: UdpSocket,
    joined_at_bind: bool,
    stop_tx: watch::Sender<bool>,
    ctx: Arc<RecvCtx>,
    ports: Vec<u16>,
) {
    let mut pending_socket = Some(first_socket);
    let mut pending_joined = joined_at_bind;
    // 重建前的冷却：连续快速失败（panic/持续接收错误）时指数增长，封顶 MAX_RESTART_DELAY；
    // 某轮健康运行足够久后复位。绑定连续失败也复用此退避
    let mut restart_delay = PANIC_RESTART_COOLDOWN;
    let mut fast_failures: u32 = 0;

    // 故障注入轮次计数（仅测试构建）：只有首轮接收循环会被注入武装
    #[cfg(test)]
    let mut round: u32 = 0;

    loop {
        let socket = match pending_socket.take() {
            Some(socket) => socket,
            None => {
                // 失败后冷却：stop 可提前唤醒，也避免持续失败时高频重建
                tokio::select! {
                    _ = tokio::time::sleep(restart_delay) => {}
                    _ = wait_stopped(stop_tx.subscribe()) => break,
                }
                match bind_first_available(&ports).await {
                    Ok(socket) => {
                        tracing::info!(
                            multicast = %ctx.multicast_addr,
                            cooldown_ms = restart_delay.as_millis(),
                            "discover server restarting"
                        );
                        pending_joined = rejoin_multicast(&socket, ctx.multicast_addr);
                        socket
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            next_delay_ms = (restart_delay * 2).min(MAX_RESTART_DELAY).as_millis(),
                            "restart bind failed, retrying"
                        );
                        restart_delay = restart_delay.saturating_mul(2).min(MAX_RESTART_DELAY);
                        continue;
                    }
                }
            }
        };

        // 故障注入：仅首轮接收循环生效（panic 或请求重建），用于验证监督自动恢复
        #[cfg(test)]
        let panic_on_first = ctx.panic_on_first_request && round == 0;
        #[cfg(not(test))]
        let panic_on_first = false;
        #[cfg(test)]
        let rebuild_on_first = ctx.rebuild_on_first_request && round == 0;
        #[cfg(not(test))]
        let rebuild_on_first = false;
        #[cfg(test)]
        {
            round += 1;
        }

        let round_start = Instant::now();
        let handle = tokio::spawn(recv_loop(
            socket,
            stop_tx.subscribe(),
            ctx.clone(),
            pending_joined,
            panic_on_first,
            rebuild_on_first,
        ));

        match handle.await {
            // 接收循环正常退出（收到停止/取消），监督随之结束
            Ok(RecvExit::Stopped) => break,
            Ok(RecvExit::Rebuild) => {
                tracing::warn!("discover server rebuilding socket after persistent recv errors");
            }
            Err(err) if err.is_panic() => {
                tracing::error!(error = %err, "discover server receive loop panicked");
            }
            // 接收循环 task 被外部取消，等同停止
            Err(_) => break,
        }

        // 走到这里说明需要重建（Rebuild 或 panic）：本轮健康运行足够久则复位退避，
        // 否则累计快速失败次数，冷却按 2^(n-1) 增长（首次失败仍为基础冷却）。
        // 取 max 而非直接覆盖：端口争用期内 bind 失败已累计的更高退避，不应被
        // 随后"绑定成功但快速失败"的一轮回落到基础冷却
        if round_start.elapsed() >= HEALTHY_UPTIME_RESET {
            fast_failures = 0;
            restart_delay = PANIC_RESTART_COOLDOWN;
        } else {
            fast_failures = fast_failures.saturating_add(1);
            let panic_backoff = PANIC_RESTART_COOLDOWN
                .saturating_mul(2u32.saturating_pow(fast_failures.saturating_sub(1)))
                .min(MAX_RESTART_DELAY);
            restart_delay = restart_delay.max(panic_backoff);
        }
        pending_socket = None;
    }

    tracing::info!("stop discover server");
}

/// 获取机器 UUID（进程级缓存：查询涉及 WMI/注册表/子进程，代价高且结果
/// 在本进程生命周期内不会变化，多个 DiscoverServer 实例共享一次查询）。
/// 仍为阻塞调用，异步上下文中须通过 spawn_blocking 执行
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

/// 进程级缓存的机器 UUID：查询成功时缓存，同进程多个 DiscoverServer 只查一次。
/// **失败不缓存**——开机自启时 WMI 服务可能尚未就绪，若把失败冻结整个进程
/// 生命周期，此后所有实例将永久广播 uuid=null，跨网卡去重静默退化。
/// 阻塞调用，异步上下文中须通过 spawn_blocking 执行
fn machine_uuid_cached() -> Option<String> {
    static CACHE: OnceLock<String> = OnceLock::new();
    if let Some(uuid) = CACHE.get() {
        return Some(uuid.clone());
    }
    let uuid = get_machine_uuid();
    if let Some(value) = &uuid {
        let _ = CACHE.set(value.clone());
    }
    uuid
}

/// 获取当前进程 ID
fn get_pid() -> u32 {
    std::process::id()
}

/// 生成一次性随机实例 ID：隐私 opt-out 时替代可追踪的机器指纹。
/// 不含任何机器信息、无法跨会话追踪；仅用于客户端去重，64-bit 随机足以避免
/// 局域网内跨机器碰撞。
///
/// 熵源组合：进程随机种子（RandomState，每进程一次）× 进程 ID × 进程内序号 ×
/// 当前时间纳秒。RandomState 的 seed 在进程内固定，单用它会让同进程多个实例
/// 得到相同 ID，序号与时间项保证进程内互不相同、跨进程几乎不碰撞
fn random_instance_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(u64::from(get_pid()));
    hasher.write_u64(SEQ.fetch_add(1, Ordering::Relaxed));
    hasher.write_u64(nanos);
    format!("{:016x}", hasher.finish())
}

/// 处理单个发现请求
/// # Arguments
/// * `socket` - UDP 套接字
/// * `src` - 请求来源地址
/// * `received_data` - 接收到的数据
/// * `ctx` - 运行时上下文（组播地址用于日志，response_buf 为预编码应答）
fn handle_discover_request(
    socket: &UdpSocket,
    src: SocketAddr,
    received_data: &[u8],
    ctx: &RecvCtx,
) {
    // 尝试解码消息
    match decode_message(received_data) {
        Ok((MSG_TYPE_REQUEST, _json)) => {
            tracing::debug!(
                src = %src,
                multicast = %ctx.multicast_addr,
                bytes = ctx.response_buf.len(),
                "recv request"
            );
            match socket.try_send_to(&ctx.response_buf, src) {
                Ok(_) => tracing::trace!(src = %src, "response sent"),
                Err(err) => tracing::debug!(src = %src, error = %err, "send response error"),
            }
        }
        Ok(_) => {}
        Err(err) => {
            tracing::debug!(src = %src, error = %err, "decode message error");
        }
    }
}

/// 发现服务器（构建阶段）：完成配置后通过 [`DiscoverServer::start`]
/// 消费自身，进入运行状态并返回 [`RunningServer`] 句柄
pub struct DiscoverServer {
    config: DiscoverConfig,
    custom_data: Option<serde_json::Value>,
    /// 隐私 opt-out 时替代机器指纹的一次性随机实例 ID（懒生成、本实例内稳定）。
    /// 机器 UUID 使用进程级缓存（见 [`machine_uuid_cached`]），不在此处保存
    instance_id: OnceLock<String>,
    pid: u32,
}

impl DiscoverServer {
    /// 创建一个发现服务，使用默认配置
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self::with_config(DiscoverConfig::default())
    }

    /// 创建一个发现服务，使用自定义配置
    pub fn with_config(config: DiscoverConfig) -> Self {
        Self {
            config,
            custom_data: None,
            instance_id: OnceLock::new(),
            pid: get_pid(),
        }
    }

    /// 设置自定义数据
    ///
    /// 纯 CPU 操作（JSON 序列化与长度校验），**不会查询机器硬件信息**：
    /// 长度校验对 uuid 采用定长占位（SHA256 hex = 64 字符，上界），实际响应只会
    /// 更短或相等；真实 UUID 的获取延迟到 [`DiscoverServer::start`]（阻塞线程池执行）。
    /// # Arguments
    /// * `data` - 实现了 Serialize trait 的数据
    /// # Errors
    /// 数据无法序列化为 JSON，或编码后的完整响应超过 MTU 安全上限
    /// （1472 字节）时返回 [`DiscoverError::InvalidConfig`]
    pub fn with_custom_data(mut self, data: impl serde::Serialize) -> crate::Result<Self> {
        let value = serde_json::to_value(data).map_err(|err| {
            DiscoverError::InvalidConfig(format!(
                "Failed to serialize custom data to JSON: {}",
                err
            ))
        })?;

        // 用定长占位 uuid 校验编码长度上界，避免在同步 builder 中触发 WMI 查询：
        // - 身份广播开启：uuid 为 SHA256 hex（64 字符）占位，pid 用真实值
        // - 身份广播关闭：uuid 为一次性随机实例 ID（定长 16 字符），pid 为 null
        let placeholder = self
            .config
            .broadcast_machine_id
            .then(|| "0".repeat(MACHINE_UUID_HEX_LEN));
        let payload = if self.config.broadcast_machine_id {
            ResponsePayload::new(placeholder, self.pid, Some(value.clone()))
        } else {
            let instance_id = self.instance_id.get_or_init(random_instance_id);
            ResponsePayload {
                uuid: Some(instance_id.clone()),
                pid: None,
                custom: Some(value.clone()),
            }
        };
        let buf = encode_response(Some(&payload.to_value()))?;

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

    /// 启动服务：消费构建器，绑定端口并启动后台任务，
    /// 返回 [`RunningServer`] 句柄用于停止服务。
    ///
    /// 初始加入组播失败（如启动时网络未就绪）不致命：
    /// 接收循环会按指数退避快速重试自动自愈。
    /// # Errors
    /// 配置无效（端口列表为空/含 0、组播地址非法）或所有端口均不可用时返回错误
    #[tracing::instrument(
        level = "info",
        name = "server_start",
        skip(self),
        err,
        fields(
            multicast = %self.config.multicast_addr,
            ports = ?self.config.ports,
            machine_id = self.config.broadcast_machine_id,
            bound = tracing::field::Empty,
            joined = tracing::field::Empty,
        )
    )]
    pub async fn start(self) -> crate::Result<RunningServer> {
        self.config.validate()?;

        // 服务端固定绑定 0.0.0.0：绑具体接口 IP 会导致内核丢弃目的为组播地址的入站报文
        let socket = bind_first_available(&self.config.ports).await?;

        // 初始加入组播。失败（如启动时网络未就绪）不致命：
        // 接收循环检测到成员关系完全未建立时会按指数退避快速重试
        //
        // 故障注入：跳过初始 join，复现"启动时网络未就绪"的现场状态，
        // 用于验证退避快速重试的自愈能力
        #[cfg(test)]
        let skip_initial_join = self.config.faults.skip_initial_join;
        #[cfg(not(test))]
        let skip_initial_join = false;

        let joined = !skip_initial_join && rejoin_multicast(&socket, self.config.multicast_addr);

        // 响应内容与请求无关，预先编码一次即可；Arc 化以便 panic 重启后复用。
        // 身份广播关闭时 uuid 为一次性实例 ID、pid 为 null，且不查询机器硬件信息
        let response_payload = if self.config.broadcast_machine_id {
            // 机器 UUID 查询涉及 WMI/注册表/子进程等阻塞操作，放到阻塞线程池执行，
            // 避免阻塞 tokio worker（进程级缓存，多实例仅查询一次）
            let machine_uuid = tokio::task::spawn_blocking(machine_uuid_cached)
                .await
                .map_err(|err| {
                    DiscoverError::Other(format!("machine UUID task failed: {}", err))
                })?;
            ResponsePayload::new(machine_uuid, self.pid, self.custom_data.clone())
        } else {
            let instance_id = self.instance_id.get_or_init(random_instance_id);
            ResponsePayload {
                uuid: Some(instance_id.clone()),
                pid: None,
                custom: self.custom_data.clone(),
            }
        };
        let response_buf: Arc<[u8]> = encode_response(Some(&response_payload.to_value()))?.into();
        // with_custom_data 用 64 字符占位做过上界校验；真实 uuid 恒为该长度是
        // machineid-rs 的行为假设，此处复核一次，防止依赖升级改变格式后静默超 MTU
        if response_buf.len() > MAX_RESPONSE_SIZE {
            return Err(DiscoverError::InvalidConfig(format!(
                "Encoded response is {} bytes, exceeding the {} byte MTU-safe limit",
                response_buf.len(),
                MAX_RESPONSE_SIZE
            )));
        }

        let span = tracing::Span::current();
        if let Ok(addr) = socket.local_addr() {
            span.record("bound", tracing::field::display(addr));
        }
        span.record("joined", joined);

        let ctx = Arc::new(RecvCtx {
            multicast_addr: self.config.multicast_addr,
            response_buf,
            #[cfg(test)]
            panic_on_first_request: self.config.faults.panic_on_first_request,
            #[cfg(test)]
            rebuild_on_first_request: self.config.faults.rebuild_on_first_request,
        });

        // 初始 Receiver 必须常驻存活于 RunningServer（_stop_rx）：watch::send 在
        // 无存活接收者时不写入值（返回 Err）。若此处丢弃初始 Receiver，而 supervise
        // 内部的 subscribe() 要到任务首次被轮询才执行，则 start() 后立即 stop()
        // 会因"暂无接收者"而丢失停止信号，后台任务永不停止。
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(supervise(
            socket,
            joined,
            stop_tx.clone(),
            ctx,
            self.config.ports,
        ));

        Ok(RunningServer {
            stop_tx,
            _stop_rx: stop_rx,
            task: Some(task),
        })
    }
}

/// 运行中的发现服务，由 [`DiscoverServer::start`] 返回。
///
/// [`RunningServer::stop`] 优雅停止并等待后台任务退出；
/// 直接 drop 也会通知服务停止（但不等待退出）。
pub struct RunningServer {
    stop_tx: watch::Sender<bool>,
    /// 见 start() 中的说明：保证 send() 永远至少有一个接收者、停止信号不丢失。
    /// 仅通过存活来起作用，从不读取，故以下划线前缀抑制 dead_code
    _stop_rx: watch::Receiver<bool>,
    task: Option<JoinHandle<()>>,
}

impl RunningServer {
    /// 停止服务并等待后台任务退出
    #[tracing::instrument(level = "info", name = "server_stop", skip(self))]
    pub async fn stop(mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            if let Err(err) = task.await {
                tracing::warn!(error = %err, "discover server task ended abnormally");
            }
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        // 未显式 stop() 时尽力通知停止，任务随后自行退出
        let _ = self.stop_tx.send(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_ids_unique_in_process() {
        // RandomState 种子在进程内固定，单用它同进程多次调用会得到相同 ID；
        // 序号 + 时间项保证进程内互不相同
        let mut ids: Vec<String> = (0..16).map(|_| random_instance_id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 16, "同进程生成的实例 ID 必须互不相同");
    }

    #[tokio::test]
    async fn wait_stopped_returns_on_true() {
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), wait_stopped(rx))
            .await
            .expect("stop 信号应唤醒等待");
    }

    #[tokio::test]
    async fn wait_stopped_returns_on_sender_drop() {
        let (tx, rx) = watch::channel(false);
        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), wait_stopped(rx))
            .await
            .expect("发送端释放应视为停止");
    }

    #[tokio::test]
    async fn wait_stopped_visible_to_late_subscriber() {
        // 回归测试：watch::Sender::send 在无存活接收者时不写入值。
        // RunningServer 常驻持有一个 Receiver，因此 start() 后立即 stop()、
        // supervise 之后才 subscribe() 的时序下，停止信号仍必须可见
        let (tx, _kept_rx) = watch::channel(false);
        tx.send(true).unwrap();
        let late_rx = tx.subscribe();
        tokio::time::timeout(Duration::from_secs(1), wait_stopped(late_rx))
            .await
            .expect("subscribe 晚于 send 时，停止信号不能丢失");
    }

    #[tokio::test]
    async fn wait_stopped_wakes_pending_waiter() {
        // 先挂起再置位：监督循环冷却 sleep 期间 stop 必须能提前唤醒
        let (tx, rx) = watch::channel(false);
        let waiter = tokio::spawn(wait_stopped(rx));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("pending 等待者应被唤醒")
            .unwrap();
    }
}

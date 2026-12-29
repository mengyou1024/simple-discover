use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

/// 客户端
mod client;
/// 服务器
mod server;

/// 默认组播地址
const DEFAULT_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 100);
/// 默认设备发现可用的端口(使用多个端口, 防止端口被某一程序占用)
const DEFAULT_DISCOVER_PORT: &[u16] = &[10001, 10010, 10100, 11000];
/// 默认发现请求重发间隔
const DEFAULT_RESEND_INTERVAL: Duration = Duration::from_millis(500);
/// 默认服务端组播成员关系刷新间隔
const DEFAULT_REJOIN_INTERVAL: Duration = Duration::from_secs(30);
/// 默认每来源 IP 每秒最大响应数
const DEFAULT_RATE_LIMIT_PER_SOURCE: u32 = 50;
/// 默认全局每秒最大响应数
const DEFAULT_RATE_LIMIT_GLOBAL: u32 = 500;

/// 协议魔数 "SDSC" (Simple Discover Service Code)
const PROTOCOL_MAGIC: u32 = 0x53445343;
/// 消息类型：请求
const MSG_TYPE_REQUEST: u8 = 0;
/// 消息类型：响应
const MSG_TYPE_RESPONSE: u8 = 1;
/// 协议头部长度：Magic(4) + Type(1) + Length(4) + CRC32(4) = 13 bytes
const PROTOCOL_HEADER_SIZE: usize = 13;
/// 协议缓冲区大小（接收缓冲区，兼容读取较大报文）
const PROTOCOL_BUFFER_SIZE: usize = 4096;
/// 单个响应报文最大长度：适配以太网 MTU 1500（1500 - 20 IP - 8 UDP），避免 IP 分片
const MAX_RESPONSE_SIZE: usize = 1472;
/// UUID生成器使用的key
const UUID_BUILD_KEY: &str = "simple-discover";

/// 发现配置
#[derive(Debug, Clone)]
pub struct DiscoverConfig {
    /// 组播地址
    pub multicast_addr: Ipv4Addr,
    /// 可用的端口列表
    pub ports: Vec<u16>,
    /// 自定义监听地址（可选），如果设置则使用此地址而不是 0.0.0.0
    pub listen_addr: Ipv4Addr,
    /// 是否同时使用回环接口发现本机服务（没有其他可用网卡时会自动回退到回环单播）
    pub include_loopback: bool,
    /// 发现请求重发间隔，设为 0 表示只发送一次不重发
    pub resend_interval: Duration,
    /// 服务端每秒每个来源 IP 最大响应数，0 表示不限制
    pub rate_limit_per_source: u32,
    /// 服务端每秒全局最大响应数，0 表示不限制
    pub rate_limit_global: u32,
    /// 服务端组播成员关系刷新间隔（自愈网卡复位/组播被交换机剪枝等状态丢失）。
    /// 过小会无谓地多发 IGMP 报文，过大则故障恢复变慢；实际生效值不小于 100ms
    pub rejoin_interval: Duration,
    /// 故障注入：跳过服务端初始加入组播组，模拟"程序启动时网络未就绪/
    /// 网卡复位导致成员关系丢失"的状态。仅测试构建可用
    #[cfg(test)]
    pub fault_skip_initial_join: bool,
}

impl Default for DiscoverConfig {
    fn default() -> Self {
        Self {
            multicast_addr: DEFAULT_MULTICAST_ADDR,
            ports: DEFAULT_DISCOVER_PORT.to_vec(),
            listen_addr: Ipv4Addr::UNSPECIFIED,
            include_loopback: false,
            resend_interval: DEFAULT_RESEND_INTERVAL,
            rate_limit_per_source: DEFAULT_RATE_LIMIT_PER_SOURCE,
            rate_limit_global: DEFAULT_RATE_LIMIT_GLOBAL,
            rejoin_interval: DEFAULT_REJOIN_INTERVAL,
            #[cfg(test)]
            fault_skip_initial_join: false,
        }
    }
}

impl DiscoverConfig {
    /// 创建一个新的配置，使用默认值
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置组播地址
    pub fn set_multicast_addr<A: Into<Ipv4Addr>>(mut self, addr: A) -> Self {
        self.multicast_addr = addr.into();
        self
    }

    /// 设置端口列表
    pub fn set_ports<P: Into<Vec<u16>>>(mut self, ports: P) -> Self {
        self.ports = ports.into();
        self
    }

    /// 设置自定义监听地址
    pub fn set_listen_addr<A: Into<Ipv4Addr>>(mut self, addr: A) -> Self {
        self.listen_addr = addr.into();
        self
    }

    /// 设置是否同时使用回环接口
    pub fn set_include_loopback(mut self, include_loopback: bool) -> Self {
        self.include_loopback = include_loopback;
        self
    }

    /// 设置发现请求重发间隔，设为 0 表示只发送一次不重发
    pub fn set_resend_interval(mut self, interval: Duration) -> Self {
        self.resend_interval = interval;
        self
    }

    /// 设置服务端每秒每个来源 IP 最大响应数，0 表示不限制
    pub fn set_rate_limit_per_source(mut self, limit: u32) -> Self {
        self.rate_limit_per_source = limit;
        self
    }

    /// 设置服务端每秒全局最大响应数，0 表示不限制
    pub fn set_rate_limit_global(mut self, limit: u32) -> Self {
        self.rate_limit_global = limit;
        self
    }

    /// 设置服务端组播成员关系刷新间隔
    pub fn set_rejoin_interval(mut self, interval: Duration) -> Self {
        self.rejoin_interval = interval;
        self
    }
}

/// 自定义错误类型
#[derive(Debug)]
pub enum DiscoverError {
    /// IO 错误
    Io(io::Error),
    /// 没有可用端口
    NoAvailablePort,
    /// 没有可用的网络接口
    NoAvailableInterface,
    /// 服务器已经启动
    AlreadyStarted,
    /// 配置无效
    InvalidConfig(String),
    /// 协议错误
    Protocol(String),
    /// 其他错误
    Other(String),
}

impl fmt::Display for DiscoverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiscoverError::Io(err) => write!(f, "{}", err),
            DiscoverError::NoAvailablePort => write!(f, "No available port"),
            DiscoverError::NoAvailableInterface => write!(f, "No available network interface"),
            DiscoverError::AlreadyStarted => write!(f, "Discover server is already started"),
            DiscoverError::InvalidConfig(msg) => write!(f, "Invalid config: {}", msg),
            DiscoverError::Protocol(msg) => write!(f, "Protocol error: {}", msg),
            DiscoverError::Other(msg) => write!(f, "Error: {}", msg),
        }
    }
}

impl std::error::Error for DiscoverError {}

impl From<io::Error> for DiscoverError {
    fn from(err: io::Error) -> Self {
        DiscoverError::Io(err)
    }
}

/// 结果类型别名
pub type Result<T> = std::result::Result<T, DiscoverError>;

/// 发现的设备信息
#[derive(Debug, Clone)]
pub struct DiscoveredDevice {
    /// 设备 IP 地址
    pub ip: Ipv4Addr,
    /// 自定义数据（如果服务器提供了的话）
    pub data: Option<serde_json::Value>,
    /// 响应来源端口（用于区分同一IP的不同服务实例）
    pub source_port: u16,
    /// 机器 UUID（用于唯一标识物理机器）
    pub machine_uuid: Option<String>,
    /// 进程 ID（用于区分同一机器上的不同进程）
    pub pid: Option<u32>,
    /// 响应延迟（毫秒）
    pub latency_ms: u32,
}

/// 计算 CRC32 校验码
fn calculate_crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

/// 编码请求消息
fn encode_request() -> Vec<u8> {
    // 请求消息没有payload
    let payload = &[];
    let crc = calculate_crc32(payload);

    let mut buffer = Vec::with_capacity(PROTOCOL_HEADER_SIZE + payload.len());

    // Magic (4 bytes, little-endian)
    buffer.extend_from_slice(&PROTOCOL_MAGIC.to_le_bytes());
    // Type (1 byte): 0 = Request
    buffer.push(MSG_TYPE_REQUEST);
    // Length (4 bytes, little-endian)
    buffer.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    // CRC32 (4 bytes, little-endian)
    buffer.extend_from_slice(&crc.to_le_bytes());
    // Payload (empty for request)
    buffer.extend_from_slice(payload);

    buffer
}

/// 编码响应消息
fn encode_response(custom_data: Option<&serde_json::Value>) -> crate::Result<Vec<u8>> {
    let payload = if let Some(data) = custom_data {
        // 如果有自定义数据，直接使用它作为payload
        serde_json::to_vec(data).map_err(|e| {
            DiscoverError::Protocol(format!("Failed to serialize custom data: {}", e))
        })?
    } else {
        // 如果没有自定义数据，payload为空
        vec![]
    };

    let crc = calculate_crc32(&payload);

    let mut buffer = Vec::with_capacity(PROTOCOL_HEADER_SIZE + payload.len());

    // Magic (4 bytes, little-endian)
    buffer.extend_from_slice(&PROTOCOL_MAGIC.to_le_bytes());
    // Type (1 byte): 1 = Response
    buffer.push(MSG_TYPE_RESPONSE);
    // Length (4 bytes, little-endian)
    buffer.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    // CRC32 (4 bytes, little-endian)
    buffer.extend_from_slice(&crc.to_le_bytes());
    // Payload
    buffer.extend_from_slice(&payload);

    Ok(buffer)
}

/// 解码消息
/// # Returns
/// (msg_type, payload_json) - 消息类型和payload的JSON值
/// 如果payload为空，返回None
fn decode_message(buffer: &[u8]) -> crate::Result<(u8, Option<serde_json::Value>)> {
    if buffer.len() < PROTOCOL_HEADER_SIZE {
        return Err(DiscoverError::Protocol(format!(
            "Buffer too short: {} bytes, expected at least {}",
            buffer.len(),
            PROTOCOL_HEADER_SIZE
        )));
    }

    // Parse header
    let magic = u32::from_le_bytes(buffer[0..4].try_into().unwrap());
    if magic != PROTOCOL_MAGIC {
        return Err(DiscoverError::Protocol(format!(
            "Invalid magic: 0x{:08X}",
            magic
        )));
    }

    let msg_type = buffer[4];
    if msg_type != MSG_TYPE_REQUEST && msg_type != MSG_TYPE_RESPONSE {
        return Err(DiscoverError::Protocol(format!(
            "Unknown message type: {}",
            msg_type
        )));
    }

    let length = u32::from_le_bytes(buffer[5..9].try_into().unwrap()) as usize;
    let expected_crc = u32::from_le_bytes(buffer[9..13].try_into().unwrap());

    let available = buffer.len() - PROTOCOL_HEADER_SIZE;
    if length > available {
        return Err(DiscoverError::Protocol(format!(
            "Incomplete message: buffer has {} bytes, payload needs {} bytes",
            available, length
        )));
    }

    let payload = &buffer[PROTOCOL_HEADER_SIZE..PROTOCOL_HEADER_SIZE + length];

    // Verify CRC32
    let actual_crc = calculate_crc32(payload);
    if actual_crc != expected_crc {
        return Err(DiscoverError::Protocol(format!(
            "CRC32 mismatch: expected 0x{:08X}, got 0x{:08X}",
            expected_crc, actual_crc
        )));
    }

    // Parse JSON payload (if not empty)
    let json = if payload.is_empty() {
        None
    } else {
        Some(
            serde_json::from_slice(payload)
                .map_err(|e| DiscoverError::Protocol(format!("Failed to parse JSON: {}", e)))?,
        )
    };

    Ok((msg_type, json))
}

pub use client::DiscoverClient;
pub use server::DiscoverServer;

#[cfg(test)]
mod tests;

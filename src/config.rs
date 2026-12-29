use std::net::Ipv4Addr;

use crate::{DiscoverError, Result};

/// 默认组播地址（管理 scoped 239.0.0.0/8，避开 224.0.0.x 控制协议保留段）
const DEFAULT_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 1, 1, 10);
/// 默认设备发现可用的端口(使用多个端口, 防止端口被某一程序占用)
const DEFAULT_DISCOVER_PORT: &[u16] = &[10001, 10010, 10100, 11000];

/// 测试故障注入开关（仅测试构建可见，收敛在一处，避免污染公共配置结构）
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct Faults {
    /// 跳过服务端初始加入组播组，模拟"程序启动时网络未就绪/
    /// 网卡复位导致成员关系丢失"的状态
    pub(crate) skip_initial_join: bool,
    /// 服务端接收循环收到首个数据报即 panic（早于解码/应答），模拟"接收 task
    /// 因程序缺陷崩溃"的现场，用于验证监督循环自动重建恢复
    pub(crate) panic_on_first_request: bool,
    /// 服务端接收循环收到首个数据报即请求重建（早于解码/应答），模拟"持续接收
    /// 错误判定 socket 卡死"，用于验证监督循环的 Rebuild 分支
    pub(crate) rebuild_on_first_request: bool,
}

/// 发现配置。
///
/// 通过 `DiscoverConfig::new()`（或 `Default::default()`）构造后调用各 setter
/// 链式定制；未提供配置项的行为（发现请求重发间隔、组播刷新间隔、服务端限速）
/// 固定为内部合理默认值，不对外暴露：
///
/// ```
/// use std::net::Ipv4Addr;
/// use simple_discover::DiscoverConfig;
///
/// let config = DiscoverConfig::new()
///     .multicast_addr(Ipv4Addr::new(239, 1, 1, 20))
///     .ports(vec![20001, 20010])
///     .include_loopback(true);
/// ```
#[derive(Debug, Clone)]
pub struct DiscoverConfig {
    /// 组播地址（必须是组播地址，`start()`/`discover()` 时校验）
    pub(crate) multicast_addr: Ipv4Addr,
    /// 可用的端口列表（不能为空或包含 0，`start()`/`discover()` 时校验）。
    /// 每个服务端实例占用其中一个可用端口，同机可运行的服务实例数
    /// 不超过列表长度
    pub(crate) ports: Vec<u16>,
    /// 是否同时使用回环接口发现本机服务。没有其他可用网卡、或存在非回环网卡
    /// 但全部绑定失败（输出 warn）时，会自动回退到回环单播（仅能发现本机服务）
    pub(crate) include_loopback: bool,
    /// 是否在响应中广播机器身份，默认 true（uuid=机器指纹，pid=进程 ID）。
    /// 设为 false 为隐私 opt-out：不查询机器硬件信息，uuid 改为一次性随机实例 ID
    /// （不含机器信息、每次启动重新生成、无法跨会话追踪），pid 为 null。
    /// 该随机实例 ID 仍支持客户端跨网卡去重合并同一实例
    pub(crate) broadcast_machine_id: bool,
    /// 测试故障注入开关（仅测试构建可见）
    #[cfg(test)]
    pub(crate) faults: Faults,
}

impl Default for DiscoverConfig {
    fn default() -> Self {
        Self {
            multicast_addr: DEFAULT_MULTICAST_ADDR,
            ports: DEFAULT_DISCOVER_PORT.to_vec(),
            include_loopback: false,
            broadcast_machine_id: true,
            #[cfg(test)]
            faults: Faults::default(),
        }
    }
}

impl DiscoverConfig {
    /// 创建一个新的配置，使用默认值
    pub fn new() -> Self {
        Self::default()
    }

    /// 校验配置（服务端 `start()` 与客户端 `discover()` 共用）。
    /// 无效配置尽早报错，避免静默失效：非组播地址会导致所有接口加组失败、
    /// 端口 0 会让服务端绑到随机临时端口而客户端无法探测
    pub(crate) fn validate(&self) -> Result<()> {
        if self.ports.is_empty() {
            return Err(DiscoverError::InvalidConfig(
                "ports must not be empty".to_string(),
            ));
        }
        if self.ports.contains(&0) {
            return Err(DiscoverError::InvalidConfig(
                "ports must not contain 0 (an ephemeral port cannot be probed by clients)"
                    .to_string(),
            ));
        }
        if !self.multicast_addr.is_multicast() {
            return Err(DiscoverError::InvalidConfig(format!(
                "multicast_addr {} is not a multicast address (224.0.0.0 - 239.255.255.255)",
                self.multicast_addr
            )));
        }
        Ok(())
    }

    /// 设置组播地址
    pub fn multicast_addr<A: Into<Ipv4Addr>>(mut self, addr: A) -> Self {
        self.multicast_addr = addr.into();
        self
    }

    /// 设置端口列表
    pub fn ports<P: Into<Vec<u16>>>(mut self, ports: P) -> Self {
        self.ports = ports.into();
        self
    }

    /// 设置是否同时使用回环接口
    pub fn include_loopback(mut self, include_loopback: bool) -> Self {
        self.include_loopback = include_loopback;
        self
    }

    /// 设置是否在响应中广播机器身份（uuid/pid），默认 true；false 为隐私 opt-out
    pub fn broadcast_machine_id(mut self, broadcast: bool) -> Self {
        self.broadcast_machine_id = broadcast;
        self
    }
}

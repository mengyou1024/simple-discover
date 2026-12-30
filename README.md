# Simple Discover

一个基于 Rust 的轻量级服务发现库，使用 UDP 组播实现局域网内的设备自动发现功能。支持自定义数据传递和可靠的应用层协议。

## ✨ 特性

- 🔍 **自动发现**：零配置，自动发现局域网内的设备
- 📦 **自定义数据**：服务器可在响应中携带任意 JSON 格式的自定义数据
- 🔄 **多端口容错**：支持多个端口（10001, 10010, 10100, 11000），防止端口被占用
- ✅ **数据校验**：使用 CRC32 校验确保数据完整性
- 📋 **可靠协议**：自定义应用层协议，CRC32 校验完整性，配合请求重发缓解 UDP 丢包
- ⚙️ **极简配置**：仅暴露组播地址、端口列表、回环接口、机器身份广播四项配置，重发间隔/组播刷新/限速等行为固定为安全默认值，开箱即用
- 🖥️ **多网卡支持**：自动在所有网络接口上发送组播请求，并显式固定每张网卡的组播出接口（IP_MULTICAST_IF），适配多网卡环境；无可用非回环网卡、或全部非回环接口绑定失败时自动回退到回环单播（仅本机，附 warn 日志）
- 🎯 **智能去重**：基于机器 UUID + 进程 PID + 源端口自动去重，同一进程内的多个服务实例也能区分；UUID 缺失时回退到 PID + IP + 源端口
- 🛡️ **基础防护**：服务端内置按来源 IP 与全局限速，组播 TTL 固定为 1 仅限本地链路；客户端响应收集有上限、请求重发有固定安全间隔；可关闭机器身份广播（隐私 opt-out）
- 🔁 **可靠发现**：超时窗口内周期性重发请求，并持续接收每张网卡上的所有设备响应
- 🧭 **可观测性**：基于 tracing 的结构化事件与生命周期 span；未安装 subscriber 时自动桥接 `log` 门面，env_logger 等传统后端无缝兼容
- 🩹 **组播自愈**：服务端周期性强制重新加入组播组（leave+join 触发 IGMP Report），网卡复位、网络重插、交换机 IGMP 剪枝、启动时网络未就绪等场景下自动恢复可发现性，无需重启进程；成员关系未建立时从 1s 起指数退避快速重试，成功后恢复稳态周期；接收任务 panic 或持续接收错误后自动监督重启（重建套接字并重新加组），连续快速失败时冷却指数退避，无需调用方介入

## 📦 安装

在 `Cargo.toml` 中添加依赖：

```toml
[dependencies]
simple-discover = "4"
serde_json = "*"
tokio = { version = "*", features = ["full"] }
```

## 🚀 快速开始

### 基础示例

#### 服务端

最简单的服务端实现：

```rust
use simple_discover::DiscoverServer;
use tokio::signal;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    
    let running = DiscoverServer::new().start().await?;
    
    println!("Server is running. Press Ctrl+C to stop.");
    signal::ctrl_c().await?;
    
    running.stop().await;
    Ok(())
}
```

#### 客户端

最简单的客户端实现：

```rust
use simple_discover::DiscoverClient;
use std::time::Duration;

#[tokio::main]
async fn main() {
    env_logger::init();
    
    let client = DiscoverClient::new();
    let devices = client.discover(Duration::from_secs(5)).await.unwrap();
    
    println!("发现了 {} 个设备:\n", devices.len());
    for (i, device) in devices.iter().enumerate() {
        println!("设备 {}: IP = {}", i + 1, device.ip);
    }
}
```

### 进阶用法

#### 带自定义数据的服务端

服务器可以在响应中携带自定义元数据（如服务名称、版本、能力等）：

```rust
use simple_discover::DiscoverServer;
use serde_json::json;
use tokio::signal;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    
    let custom_data = json!({
        "name": "My Service",
        "version": "1.0.0",
        "capabilities": ["http", "grpc", "websocket"],
        "metadata": {
            "region": "cn-north-1",
            "environment": "production"
        }
    });
    
    let server = DiscoverServer::new()
        .with_custom_data(custom_data)?;
    
    let running = server.start().await?;
    println!("Server is running with custom data. Press Ctrl+C to stop.");
    
    signal::ctrl_c().await?;
    running.stop().await;
    Ok(())
}
```

#### 完整自定义配置

同时自定义网络配置和服务数据：

```rust
use std::net::Ipv4Addr;
use simple_discover::{DiscoverConfig, DiscoverServer};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    
    // 自定义网络配置
    let config = DiscoverConfig::new()
        .multicast_addr(Ipv4Addr::new(239, 1, 1, 20))
        .ports(vec![20001, 20010, 20100])
        .include_loopback(false);
    
    // 创建带自定义数据的服务器
    let server = DiscoverServer::with_config(config)
        .with_custom_data(json!({
            "service": "my-app",
            "port": 8080
        }))?;
    
    let running = server.start().await?;
    println!("Server running with custom configuration.");
    
    // …服务持续运行，直到需要停止时：
    running.stop().await;
    Ok(())
}
```

#### 客户端接收自定义数据

客户端可以获取服务器返回的自定义数据，包括机器 UUID、进程 PID 和响应延迟：

```rust
use simple_discover::DiscoverClient;
use std::time::Duration;

#[tokio::main]
async fn main() {
    env_logger::init();
    
    let client = DiscoverClient::new();
    let devices = client.discover(Duration::from_secs(5)).await.unwrap();
    
    println!("发现了 {} 个设备:\n", devices.len());
    
    for (i, device) in devices.iter().enumerate() {
        println!("设备 {}:", i + 1);
        println!("  IP: {}", device.ip);
        println!("  端口: {}", device.source_port);
        println!("  延迟: {} ms", device.latency_ms);
        
        if let Some(uuid) = &device.machine_uuid {
            println!("  机器 UUID: {}", uuid);
        }
        
        if let Some(pid) = device.pid {
            println!("  进程 ID: {}", pid);
        }
        
        if let Some(data) = &device.data {
            println!("  自定义数据: {}", serde_json::to_string_pretty(data).unwrap());
        } else {
            println!("  自定义数据: <无>");
        }
        println!();
    }
}
```

输出示例：
```
发现了 2 个设备:

设备 1:
  IP: 192.168.1.100
  端口: 10001
  延迟: 3 ms
  机器 UUID: f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9
  进程 ID: 12345
  自定义数据: {
    "name": "My Service",
    "version": "1.0.0",
    "capabilities": ["http", "grpc"]
  }

设备 2:
  IP: 192.168.1.101
  端口: 10001
  延迟: 5 ms
  机器 UUID: a7e92c4d8f1b3a5e6c7d9f0a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c
  进程 ID: 67890
  自定义数据: <无>
```

**协议格式说明**：
服务器响应的 payload 采用嵌套结构：
```json
{
  "uuid": "f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9",
  "pid": 12345,
  "custom": {
    "name": "My Service",
    "version": "1.0.0"
  }
}
```
其中 `custom` 字段为用户自定义数据，可以为 `null`。

**智能去重说明**：
- 客户端会自动基于 `machine_uuid` + `pid` + `source_port` 进行去重，保留延迟最低的记录
- 同一服务实例（同进程同端口）只会被发现一次，跨网卡的响应自动合并
- 支持同一台机器上运行多个不同的进程实例，也支持同一进程内的多个服务实例（绑定不同端口）
- 当机器 UUID 缺失时，回退使用 `PID + IP + 响应源端口` 作为去重键
- 已知局限：克隆 VM/容器可能产生相同的 UUID 与 PID，此时不同机器可能被误合并（见注意事项 7）
- 无需任何配置，默认启用

## 📖 API 参考

### 配置项

`DiscoverConfig` 仅暴露四项常用配置，其余行为固定为安全默认值：

| setter | 类型 | 默认值 | 说明 |
|--------|------|--------|------|
| `multicast_addr` | `Ipv4Addr` | `239.1.1.10` | 组播地址（必须为组播地址，启动/发现时校验；默认取管理 scoped 239.0.0.0/8，避开 224.0.0.x 控制协议保留段） |
| `ports` | `Vec<u16>` | `[10001, 10010, 10100, 11000]` | 监听的端口列表（不能为空或包含 0，启动/发现时校验）；每个服务端实例占用其中一个可用端口，同机可运行的服务实例数不超过列表长度 |
| `include_loopback` | `bool` | `false` | 客户端是否同时使用回环接口发现本机服务（没有其他可用网卡、或存在非回环网卡但全部绑定失败时会自动回退到回环单播，无需开启此项） |
| `broadcast_machine_id` | `bool` | `true` | 是否在响应中广播机器身份；false 为隐私 opt-out：不查询硬件信息，uuid 改为一次性随机实例 ID（不含机器信息）、pid 为 null，跨网卡去重仍有效（见注意事项 7/10） |

内部固定的行为（不可配置）：发现请求每 500ms 重发一次；服务端组播成员关系每 30s 周期性刷新（leave+join 重发 IGMP Report；成员关系未建立时从 1s 起指数退避快速重试，恢复后回到 30s）；服务端响应限速每来源 50/s、全局 500/s。

使用链式 setter 配置：

```rust
use std::net::Ipv4Addr;
use simple_discover::DiscoverConfig;

let config = DiscoverConfig::new()
    .multicast_addr(Ipv4Addr::new(239, 1, 1, 20))
    .ports(vec![20001, 20010, 20100, 21000])
    .include_loopback(false)
    .broadcast_machine_id(true);
```

`DiscoverConfig` 字段全部私有，只能经 `DiscoverConfig::new()`（或 `Default::default()`）加 setter 构造；后续新增配置项或调整内部固定值均不影响既有构造代码。

`start()` / `discover()` 会校验配置：端口列表非空且不含 0、`multicast_addr` 必须是组播地址（224.0.0.0–239.255.255.255），否则返回 `DiscoverError::InvalidConfig`，避免无效配置静默失效。

### 服务器 API

#### 创建服务器

```rust
// 使用默认配置
let server = DiscoverServer::new();

// 使用自定义配置
let config = DiscoverConfig::new()
    .multicast_addr(Ipv4Addr::new(224, 0, 0, 200));
let server = DiscoverServer::with_config(config);
```

#### 设置自定义数据

`with_custom_data()` 返回 `Result<Self>`：数据无法序列化为 JSON，或编码后的完整响应超过 1472 字节上限时返回 `DiscoverError::InvalidConfig`，不会 panic。

该方法是纯 CPU 操作（序列化 + 长度校验），**不会同步查询机器硬件信息**：长度校验对 uuid 按 SHA256 十六进制串定长（64 字符）做上界估算，真实机器指纹的获取延迟到 `start()` 并在阻塞线程池中执行，可安全地在异步上下文中调用。

```rust
let server = DiscoverServer::new()
    .with_custom_data(serde_json::json!({"key": "value"}))?;
```

或者与配置结合使用：

```rust
let server = DiscoverServer::with_config(config)
    .with_custom_data(serde_json::json!({"service": "my-app"}))?;
```

#### 启动和停止

`start()` 消费构建器，返回运行句柄 `RunningServer`（重复启动在编译期即被阻止）：

```rust
// 启动服务器，获得运行句柄
let running = server.start().await?;

// 优雅停止：通知后台任务退出并等待其结束
running.stop().await;
```

`RunningServer` 的行为：

- `stop().await`：优雅停止，等待后台任务（含组播刷新/监督循环）完全退出，端口随之释放
- 直接 `drop`（未调用 `stop`）：也会通知服务停止，但不等待任务退出
- 需要"重启"时：停止后用同一配置重新构建 `DiscoverServer` 并再次 `start()` 即可

### 客户端 API

#### 创建客户端

```rust
// 使用默认配置
let client = DiscoverClient::new();

// 使用自定义配置
let config = DiscoverConfig::new()
    .multicast_addr(Ipv4Addr::new(224, 0, 0, 200));
let client = DiscoverClient::with_config(config);
```

#### 发起发现请求

```rust
let devices = client.discover(Duration::from_secs(5)).await?;
```

在 `timeout` 窗口内，客户端会按内部固定的 500ms 间隔周期性重发请求，并持续接收每张网卡上的全部响应，直到超时后统一去重返回。

如果环境中没有可用的非回环网卡（如只有 loopback 的容器/CI），或存在非回环网卡但全部 socket 绑定失败（会输出 warn 日志），客户端会自动回退到 `127.0.0.1` 单播发现本机服务（此时无法发现远端设备）；也可以通过 `include_loopback(true)` 在正常环境下额外启用回环接口。

### 数据结构

#### `DiscoveredDevice`

客户端发现设备后返回的结构体：

```rust
#[non_exhaustive]
pub struct DiscoveredDevice {
    /// 设备 IP 地址
    pub ip: Ipv4Addr,
    /// 自定义数据（如果服务器提供了的话，即服务端 custom 字段的内容）
    pub data: Option<serde_json::Value>,
    /// 响应来源端口
    pub source_port: u16,
    /// 机器标识（默认软硬件组件指纹，改名/升级系统等会改变，不保证跨时间稳定；
    /// 服务端关闭身份广播时为一次性随机实例 ID；获取失败时为 None）
    pub machine_uuid: Option<String>,
    /// 进程 ID（用于区分同一机器上的不同进程；服务端关闭身份广播时为 None）
    pub pid: Option<u32>,
    /// 响应延迟（毫秒）：从最近一次发送探测请求到收到响应的时间，
    /// 启用重发时是实际延迟的下界估计
    pub latency_ms: u32,
}
```

**字段说明**：
- `ip`: 设备的 IP 地址
- `data`: 用户自定义的业务数据（即服务端 `custom` 字段的内容）
- `source_port`: 服务器响应的源端口号
- `machine_uuid`: 机器标识。默认为 `machineid-rs` 基于软硬件组件生成的指纹（配置快照，改名/升级系统/更换硬件会使其变化，不保证跨时间稳定）；服务端关闭身份广播时改为一次性随机实例 ID；获取失败时为 None
- `pid`: 服务器进程的 ID；服务端关闭身份广播时为 None
- `latency_ms`: 从最近一次发送探测请求到收到响应的时间（毫秒）。启用重发时，响应可能对应更早的请求，此值是实际延迟的下界估计

**智能去重机制**：
- 客户端默认使用 `(machine_uuid, pid, source_port)` 组合进行去重；UUID 缺失时回退为 `(pid, ip, source_port)`
- 对于相同的实例，保留延迟最低的记录
- 确保同一服务实例只出现一次；同一进程内绑定不同端口的多个服务实例分别保留
- 支持多网卡环境下的设备发现（同一实例跨网卡的响应源端口相同，自动合并）

### 自定义数据格式

自定义数据可以是任何可以被序列化为 JSON 的类型：

```rust
use serde_json::json;

// 简单对象
let data1 = json!({"name": "service-a"});

// 嵌套对象
let data2 = json!({
    "service": "api-gateway",
    "config": {
        "port": 8080,
        "protocol": "https"
    },
    "tags": ["production", "v1"]
});

// 数组
let data3 = json!(["feature1", "feature2", "feature3"]);

// 基本类型
let data4 = json!("just a string");
let data5 = json!(42);
```

**注意**：
- Payload 始终为非空对象，包含 `uuid`、`pid` 和 `custom` 三个字段
- `custom` 字段为用户自定义数据，如果未设置则为 `null`
- 服务器响应始终使用嵌套结构：`{"uuid": "...", "pid": ..., "custom": {...}}`

## 🔧 协议设计

为了识别和校验 UDP 报文，simple-discover 使用了自定义的应用层协议（UDP 是面向报文的，本身不存在粘包；请求重发用于缓解丢包）：

### 协议头部结构

```
+--------+------+--------+--------+----------+
| Magic  | Type | Length | CRC32  | Payload  |
| 4 bytes|1 byte|4 bytes |4 bytes | variable |
+--------+------+--------+--------+----------+
```

### 字段说明

- **Magic**: `0x53445343` ("SDSC:Simple Discover Service Code") - 协议魔数，用于识别有效数据包
- **Type**: 消息类型（0=Request, 1=Response）
- **Length**: Payload 长度（字节）
- **CRC32**: Payload 的 CRC32 校验码，确保数据完整性
- **Payload**: JSON 格式的实际数据（可选）

### 消息格式

#### 请求消息

- **用途**：客户端发起设备发现请求
- **Payload**：为空（长度为 0）

```
Header: Magic + Type(0) + Length(0) + CRC32(empty)
Payload: (empty)
```

#### 响应消息

- **用途**：服务器响应发现请求
- **Payload**：包含机器 UUID、进程 PID 和自定义数据的嵌套结构

响应格式（始终为非空对象）：
```json
{
  "uuid": "f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9",
  "pid": 12345,
  "custom": {
    "name": "My Service",
    "version": "1.0.0"
  }
}
```

无自定义数据时的响应：
```json
{
  "uuid": "f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9",
  "pid": 12345,
  "custom": null
}
```

**字段说明**：
- `uuid`: 机器唯一标识符（SHA256 哈希值，如 `f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9`，可能为 null（获取失败）；服务端关闭身份广播时为一次性随机实例 ID）
- `pid`: 服务器进程 ID（服务端关闭身份广播时为 null）
- `custom`: 用户自定义的业务数据（可以为 null）

**设计优势**：
- 结构清晰，便于后续扩展新字段
- `custom` 字段独立，不影响系统元数据
- Payload 始终为非空对象，保持协议一致性

### 设计原则

1. **简洁性**：头部仅 13 字节，无冗余字段，减少协议开销
2. **职责分离**：消息类型由 Header 中的 Type 字段管理，Payload 只承载业务数据
3. **结构化**：使用统一的嵌套结构（uuid + pid + custom），便于扩展和解析
4. **可靠性**：通过 CRC32 校验确保 Payload 数据完整性

### 协议局限（因字节级冻结而固化）

本格式由金样测试锁定，以下局限无法在现有格式内修复，详见注意事项 11/12：

- **CRC32 仅覆盖 Payload**，不覆盖头部：Type/Length 字段位翻转无法检出
- **无版本字段**：新旧实现无法协商，演进只能启用新 Type 值或新 Magic
- **无请求-响应关联**（请求无载荷、无事务 ID）：响应可被局域网内任意主机伪造注入

## 🧭 日志与可观测性

本库通过 [tracing](https://docs.rs/tracing) 输出诊断日志：

- **已安装 tracing subscriber 的应用**（如 `tracing_subscriber::fmt().init()`）直接获得结构化事件与 span 上下文。生命周期 span（info 级）：
  - `server_start`：`multicast` / `ports` / `machine_id` / `bound` / `joined`
  - `server_stop`：`RunningServer::stop`
  - `discover`：`timeout_ms` / `multicast` / `ports` / `sockets` / `found`
- 热点事件：`recv request`（`src` / `multicast` / `bytes`）、`found device`（`ip` / `port` / `uuid` / `pid` / `latency_ms`）等为 debug 级，`response sent` 为 trace 级
- **未安装 subscriber 的应用**：tracing 的 `log` 特性会把事件自动降级到 `log` 门面，`env_logger` 等传统后端照常工作（本库示例即基于 env_logger），字段以 `key=value` 追加在消息之后
- 两点注意：① 桥接是"二选一"——安装 subscriber 后，`log` 门面不再收到本库日志；② log 桥接下 span 会额外产生其级别的单行记录（进入/退出为 trace 级、target `tracing::span*`），可按 target 过滤
- 库自身从不初始化任何全局订阅器/记录器；宿主两者都未安装时，日志调用点经静态门控近似无开销

## 🧪 运行示例

在项目根目录下打开两个终端：

```bash
# 终端1：启动服务端
cargo run --example server

# 终端2：运行客户端（在另一个终端中）
cargo run --example client
```

## 📝 应用场景

- **微服务发现**：局域网内微服务的自动发现和注册
- **P2P 网络**：点对点应用中的节点发现
- **IoT 设备管理**：物联网设备的自动发现和配置
- **分布式系统**：集群节点的动态加入和离开
- **开发工具**：本地开发环境中的服务自动连接

## ⚠️ 注意事项

1. **局域网限制**：仅适用于局域网（LAN）环境，依赖 UDP 组播支持
2. **防火墙配置**：确保防火墙允许组播流量和配置的端口
3. **跨子网限制**：组播通常不能跨越不同子网
4. **数据大小**：单个响应报文（含 13 字节协议头及 `uuid`/`pid`/`custom` 包装）上限为 1472 字节（适配标准以太网 MTU 1500；PPPoE 等更低 MTU 链路仍可能分片），自定义数据通常可用约 1.3 KB；数据过大时 `with_custom_data()` 返回 `DiscoverError::InvalidConfig` 错误
5. **安全性**：未提供加密或认证机制，仅适用于可信网络环境。服务端内置按来源 IP 与全局令牌桶限速（内部固定 50/s、500/s），客户端组播 TTL 固定为 1 限制在本地链路，但仍无法阻止伪造源地址的请求；限速位于完整解码之前且魔数是公开常量，知道协议格式即可用 4 字节头部自洽的垃圾包耗尽来源令牌桶造成发现服务不可用（拒绝服务而非数据泄露，属可信 LAN 前提下的有意取舍）
6. **序列化要求**：`with_custom_data()` 要求数据必须能成功序列化为 JSON，避免使用特殊浮点数（如 `NaN`、`Infinity`），否则返回错误
7. **机器 UUID**：使用 `machineid-rs` 库获取机器唯一标识符，在部分虚拟化环境中可能返回相同值；克隆 VM/容器还可能出现相同 PID，此时基于 UUID+PID 的去重可能把不同机器误合并为一个设备。该标识由用户名、机器名、MAC、系统名等组件生成，改名/升级系统/更换硬件会使其变化，不保证跨时间稳定。可通过 `broadcast_machine_id(false)` 关闭机器指纹广播（隐私 opt-out）：此时 uuid 改为一次性随机实例 ID（不含机器信息、每次启动重新生成）、pid 为 null，客户端仍能凭该实例 ID 跨网卡合并同一实例
8. **多网卡支持**：客户端会自动在所有可用的 IPv4 网络接口上发送组播请求，默认跳过回环地址；没有可用非回环网卡、或存在非回环网卡但全部绑定失败（输出 warn）时，自动回退到回环单播——仅能发现本机服务；也可通过 `include_loopback` 主动开启回环路径
9. **组播自愈的前提**：服务端周期性 leave+join 能重发 IGMP Report，依赖该 socket 是此组播组在接口上的**唯一成员**——内核组播成员表跨 socket 引用计数，若本机其他进程或同进程另一个 `DiscoverServer` 实例也加入了同一组，leave/join 都不会产生实际的 IGMP 报文，自愈会静默失效。本库客户端不加入组播组（响应为单播），不会触发此限制；典型设备场景（本程序是该组唯一成员）不受影响；可管理网络中在交换机启用 IGMP querier 才是治本方案。另两点细节：周期性 leave+join 本身会在支持 querier 的网络上每周期发送 IGMP Leave，若紧随的 Report 丢失可能短暂触发剪枝（"自愈"偶尔会制造它要治的故障）；默认组已改用管理 scoped 的 239.1.1.10（避开 224.0.0.x 控制协议保留段）；239.0.0.0/8 会被 IGMP snooping 剪枝，因此上述自愈对默认组确实生效（仍受"唯一成员"前提约束），自定义地址也建议留在该管理 scoped 范围内
10. **隐私**：响应中的机器 UUID 由用户名、机器名、MAC 地址等组件经 HMAC-SHA256 生成（key 为公开常量），会明文广播到整个局域网。低熵组件可被离线枚举还原，且该标识稳定不变、可跨网络追踪设备，仅建议在可信网络中使用。可通过 `broadcast_machine_id(false)` 关闭机器指纹广播作为缓解：以一次性随机实例 ID 替代，无法跨会话/跨网络追踪（见注意事项 7）
11. **协议冻结与已知线格式局限**：报文格式由金样测试字节级锁定，现有字段语义不得修改。由此固化了三个协议层局限：① CRC32 仅覆盖 Payload，不覆盖 13 字节头部，Type/Length 位翻转无法检出；② 头部无版本字段，新旧实现无法协商；③ 请求无载荷、无事务 ID，响应无法与请求关联（`latency_ms` 因此只是下界估计，见注意事项 12）。若未来需要演进协议，兼容路径是启用新的 Type 值（当前仅 0/1，其余值已按非法拒绝，可安全启用）或新 Magic 配合新端口，由新旧实现各自静默忽略未知报文、自然回退
12. **响应可被伪造**：由于协议无请求-响应关联机制（注意事项 11），局域网内任何知道组播地址与端口的主机都可以不经请求、直接单播构造"响应"报文，客户端会将其当作真实设备接收（`custom` 内容完全由伪造者决定）。本库仅提供魔数与 CRC 完整性校验，不提供来源认证——请勿把发现的 `custom` 数据当作可信输入处理，仅在可信网络中使用（见注意事项 5）

## 📄 许可证

本项目采用 MIT 许可证。

## 🤖 AI 辅助开发

本项目在 AI 辅助下开发，使用阿里云通义灵码进行代码生成、重构和文档编写。

## 🤝 贡献

欢迎提交 Issue 和 Pull Request！
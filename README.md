# Simple Discover

一个基于 Rust 的轻量级服务发现库，使用 UDP 组播实现局域网内的设备自动发现功能。支持自定义数据传递和可靠的应用层协议。

## ✨ 特性

- 🔍 **自动发现**：零配置，自动发现局域网内的设备
- 📦 **自定义数据**：服务器可在响应中携带任意 JSON 格式的自定义数据
- 🔄 **多端口容错**：支持多个端口（10001, 10010, 10100, 11000），防止端口被占用
- ✅ **数据校验**：使用 CRC32 校验确保数据完整性
- 📋 **可靠协议**：自定义应用层协议，CRC32 校验完整性，配合请求重发缓解 UDP 丢包
- ⚙️ **高度可配置**：支持自定义组播地址、端口列表、重发间隔和元数据
- 🖥️ **多网卡支持**：自动在所有网络接口上发送组播请求，适配多网卡环境；无可用非回环网卡时自动回退到回环单播
- 🎯 **智能去重**：基于机器 UUID + 进程 PID 自动去重，避免本地重复发现同一实例；UUID 缺失时回退到 IP + 端口
- 🛡️ **基础防护**：服务端内置按来源 IP 与全局限速，组播 TTL 固定为 1 仅限本地链路
- 🔁 **可靠发现**：超时窗口内周期性重发请求，并持续接收每张网卡上的所有设备响应
- 🩹 **组播自愈**：服务端周期性强制重新加入组播组（leave+join 触发 IGMP Report），网卡复位、网络重插、交换机 IGMP 剪枝、启动时网络未就绪等场景下自动恢复可发现性，无需重启进程；接收任务异常退出后亦可直接重新 `start()`

## 📦 安装

在 `Cargo.toml` 中添加依赖：

```toml
[dependencies]
simple-discover = "*"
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
    
    let server = DiscoverServer::new();
    let handle = server.start().await?;
    
    println!("Server is running. Press Ctrl+C to stop.");
    signal::ctrl_c().await?;
    
    server.stop();
    let _ = handle.await;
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
        .with_custom_data(custom_data);
    
    let handle = server.start().await?;
    println!("Server is running with custom data.");
    
    signal::ctrl_c().await?;
    server.stop();
    let _ = handle.await;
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
        .set_multicast_addr(Ipv4Addr::new(224, 0, 0, 200))
        .set_ports(vec![20001, 20010, 20100])
        .set_listen_addr(Ipv4Addr::new(192, 168, 1, 100));
    
    // 创建带自定义数据的服务器
    let server = DiscoverServer::with_config(config)
        .with_custom_data(json!({
            "service": "my-app",
            "port": 8080
        }));
    
    let handle = server.start().await?;
    handle.await?;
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
- 客户端会自动基于 `machine_uuid` + `pid` 进行去重，保留延迟最低的记录
- 同一台机器上的同一个进程实例只会被发现一次
- 支持同一台机器上运行多个不同的进程实例
- 当机器 UUID 或 PID 缺失时，回退使用 `IP + 响应源端口` 作为去重键，避免跨机器误合并
- 无需任何配置，默认启用

## 📖 API 参考

### 配置项

`DiscoverConfig` 结构体包含以下可配置项：

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `multicast_addr` | `Ipv4Addr` | `224.0.0.100` | 组播地址 |
| `ports` | `Vec<u16>` | `[10001, 10010, 10100, 11000]` | 监听的端口列表 |
| `listen_addr` | `Ipv4Addr` | `0.0.0.0` (UNSPECIFIED) | 自定义监听地址（设置为 UNSPECIFIED 时自动选择） |
| `include_loopback` | `bool` | `false` | 是否同时使用回环接口发现本机服务 |
| `resend_interval` | `Duration` | `500ms` | 发现请求重发间隔，设为 0 表示只发送一次不重发 |
| `rate_limit_per_source` | `u32` | `50` | 服务端每秒每个来源 IP 最大响应数，0 表示不限制 |
| `rate_limit_global` | `u32` | `500` | 服务端每秒全局最大响应数，0 表示不限制 |
| `rejoin_interval` | `Duration` | `30s` | 服务端组播成员关系刷新间隔（自愈），最小生效值 100ms |

使用 builder 模式配置：

```rust
let config = DiscoverConfig::new()
    .set_multicast_addr(Ipv4Addr::new(224, 0, 0, 200))
    .set_ports(vec![20001, 20010, 20100, 21000])
    .set_listen_addr(Ipv4Addr::new(192, 168, 1, 100))
    .set_include_loopback(false)
    .set_resend_interval(Duration::from_millis(500))
    .set_rate_limit_per_source(50)
    .set_rate_limit_global(500)
    .set_rejoin_interval(Duration::from_secs(30));
```

### 服务器 API

#### 创建服务器

```rust
// 使用默认配置
let server = DiscoverServer::new();

// 使用自定义配置
let config = DiscoverConfig::new()
    .set_multicast_addr(Ipv4Addr::new(224, 0, 0, 200));
let server = DiscoverServer::with_config(config);
```

#### 设置自定义数据

```rust
let server = DiscoverServer::new()
    .with_custom_data(serde_json::json!({"key": "value"}));
```

或者与配置结合使用：

```rust
let server = DiscoverServer::with_config(config)
    .with_custom_data(serde_json::json!({"service": "my-app"}));
```

如果希望自行处理序列化或大小超限错误，可以使用 `try_with_custom_data()`：

```rust
let server = DiscoverServer::new()
    .try_with_custom_data(serde_json::json!({"key": "value"}))?;
```

#### 启动和停止

```rust
// 启动服务器（每个服务器实例只能启动一次，重复调用返回 AlreadyStarted 错误）
let handle = server.start().await?;

// 停止服务器
server.stop();
let _ = handle.await;
```

### 客户端 API

#### 创建客户端

```rust
// 使用默认配置
let client = DiscoverClient::new();

// 使用自定义配置
let config = DiscoverConfig::new()
    .set_multicast_addr(Ipv4Addr::new(224, 0, 0, 200));
let client = DiscoverClient::with_config(config);
```

#### 发起发现请求

```rust
let devices = client.discover(Duration::from_secs(5)).await?;
```

在 `timeout` 窗口内，客户端会按 `resend_interval`（默认 500ms）周期性重发请求，并持续接收每张网卡上的全部响应，直到超时后统一去重返回。

如果环境中没有可用的非回环网卡（如只有 loopback 的容器/CI），客户端会自动回退到 `127.0.0.1` 单播发现本机服务；也可以通过 `set_include_loopback(true)` 在正常环境下额外启用回环接口。

### 数据结构

#### `DiscoveredDevice`

客户端发现设备后返回的结构体：

```rust
pub struct DiscoveredDevice {
    /// 设备 IP 地址
    pub ip: Ipv4Addr,
    /// 自定义数据（如果服务器提供了的话，即服务端 custom 字段的内容）
    pub data: Option<serde_json::Value>,
    /// 响应来源端口
    pub source_port: u16,
    /// 机器 UUID（用于唯一标识物理机器）
    pub machine_uuid: Option<String>,
    /// 进程 ID（用于区分同一机器上的不同进程）
    pub pid: Option<u32>,
    /// 响应延迟（毫秒）
    pub latency_ms: u32,
}
```

**字段说明**：
- `ip`: 设备的 IP 地址
- `data`: 用户自定义的业务数据（即服务端 `custom` 字段的内容）
- `source_port`: 服务器响应的源端口号
- `machine_uuid`: 机器的唯一标识符（由 `machineid-rs` 库生成）
- `pid`: 服务器进程的 ID
- `latency_ms`: 从发送请求到收到响应的延迟时间（毫秒）

**智能去重机制**：
- 客户端默认使用 `(machine_uuid, pid)` 组合进行去重；任一项缺失时回退为 `(ip, source_port)`
- 对于相同的实例，保留延迟最低的记录
- 确保同一台机器上的同一个进程实例只出现一次
- 支持多网卡环境下的设备发现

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
- `uuid`: 机器唯一标识符（SHA256 哈希值，如 `f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9`，可能为 null，如果获取失败）
- `pid`: 服务器进程 ID（始终存在）
- `custom`: 用户自定义的业务数据（可以为 null）

**设计优势**：
- 结构清晰，便于后续扩展新字段
- `custom` 字段独立，不影响系统元数据
- Payload 始终为非空对象，保持协议一致性

### 设计原则

1. **简洁性**：移除了冗余的 Version 字段，减少协议开销
2. **职责分离**：消息类型由 Header 中的 Type 字段管理，Payload 只承载业务数据
3. **结构化**：使用统一的嵌套结构（uuid + pid + custom），便于扩展和解析
4. **可靠性**：通过 CRC32 校验确保数据完整性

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
4. **数据大小**：单个响应报文（含 13 字节协议头及 `uuid`/`pid`/`custom` 包装）上限为 1472 字节（适配 MTU 1500，避免 IP 分片），自定义数据通常可用约 1.3 KB；数据过大时 `with_custom_data()` 会 panic，也可使用 `try_with_custom_data()` 返回错误
5. **安全性**：未提供加密或认证机制，仅适用于可信网络环境。服务端内置按来源 IP 与全局令牌桶限速（默认 50/s、500/s，可通过配置调整或设为 0 关闭），客户端组播 TTL 固定为 1 限制在本地链路，但仍无法完全阻止伪造源地址的请求
6. **序列化要求**：`with_custom_data()` / `try_with_custom_data()` 要求数据必须能成功序列化为 JSON，避免使用特殊浮点数（如 `NaN`、`Infinity`）
7. **机器 UUID**：使用 `machineid-rs` 库获取机器唯一标识符，在部分虚拟化环境中可能返回相同值
8. **多网卡支持**：客户端会自动在所有可用的 IPv4 网络接口上发送组播请求，默认跳过回环地址；没有可用非回环网卡时会自动回退到回环单播，也可通过 `include_loopback` 主动开启

## 📄 许可证

本项目采用 MIT 许可证。

## 🤖 AI 辅助开发

本项目在 AI 辅助下开发，使用阿里云通义灵码进行代码生成、重构和文档编写。

## 🤝 贡献

欢迎提交 Issue 和 Pull Request！
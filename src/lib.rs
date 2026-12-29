//! 基于 UDP 组播的轻量级局域网服务发现库。
//!
//! - 服务端：[`DiscoverServer`] 绑定可用端口应答发现请求，可携带自定义数据，
//!   内置组播成员关系自愈与接收循环 panic 自动重启；
//! - 客户端：[`DiscoverClient::discover`] 在所有可用 IPv4 接口上发送请求，
//!   收集响应并按实例去重。
//!
//! # 示例
//!
//! ```no_run
//! use std::time::Duration;
//! use simple_discover::{DiscoverClient, DiscoverServer};
//!
//! # async fn example() -> simple_discover::Result<()> {
//! // 服务端：携带自定义数据启动
//! let running = DiscoverServer::new()
//!     .with_custom_data(serde_json::json!({"service": "my-app"}))?
//!     .start()
//!     .await?;
//!
//! // 客户端：发现局域网内的服务
//! let devices = DiscoverClient::new().discover(Duration::from_secs(2)).await?;
//! for device in &devices {
//!     println!("{}:{} {:?}", device.ip, device.source_port, device.data);
//! }
//!
//! running.stop().await;
//! # Ok(())
//! # }
//! ```

/// 客户端
mod client;
/// 配置
mod config;
/// 错误类型
mod error;
/// 共享网络工具
mod net;
/// 线协议
mod protocol;
/// 请求限速
mod rate_limit;
/// 服务器
mod server;

pub use client::{DiscoverClient, DiscoveredDevice};
pub use config::DiscoverConfig;
pub use error::{DiscoverError, Result};
pub use server::{DiscoverServer, RunningServer};

#[cfg(test)]
mod tests;

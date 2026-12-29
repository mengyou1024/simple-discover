use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::*;
use crate::server::RateLimiter;

/// 为每个测试生成独立的组播地址和端口，避免并行测试相互干扰
fn test_config(tag: u8) -> DiscoverConfig {
    DiscoverConfig::new()
        .set_multicast_addr(Ipv4Addr::new(224, 0, 0, 200 + tag))
        .set_ports(vec![20000 + tag as u16])
}

async fn discover_with(
    server: DiscoverServer,
    client: DiscoverClient,
    timeout: Duration,
) -> Vec<DiscoveredDevice> {
    let handle = server.start().await.unwrap();
    let devices = client.discover(timeout).await.unwrap();
    server.stop();
    let _ = handle.await;
    devices
}

#[tokio::test]
async fn test_discover_default() {
    let devices = discover_with(
        DiscoverServer::new(),
        DiscoverClient::new(),
        Duration::from_secs(2),
    )
    .await;

    assert!(
        devices
            .iter()
            .any(|device| device.pid == Some(std::process::id()))
    );
}

#[tokio::test]
async fn test_discover_custom_data() {
    let config = test_config(1);
    let server = DiscoverServer::with_config(config.clone()).with_custom_data(0);
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    assert_eq!(devices.len(), 1);
    let device = &devices[0];
    assert_eq!(device.data.as_ref().unwrap().as_i64().unwrap(), 0);
    assert_eq!(device.pid, Some(std::process::id()));
}

#[derive(Serialize, Deserialize)]
pub struct CustomData {
    name: String,
    version: String,
}

#[tokio::test]
async fn test_discover_custom_struct() {
    let config = test_config(2);
    let server = DiscoverServer::with_config(config.clone()).with_custom_data(CustomData {
        name: "My Server".to_string(),
        version: "1.0.0".to_string(),
    });
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    assert_eq!(devices.len(), 1);
    let data = devices[0].data.as_ref().unwrap();
    assert_eq!(data.get("name").unwrap().as_str().unwrap(), "My Server");
    assert_eq!(data.get("version").unwrap().as_str().unwrap(), "1.0.0");
}

#[tokio::test]
async fn test_discover_large_data() {
    let payload = "x".repeat(1000);
    let config = test_config(3);
    let server = DiscoverServer::with_config(config.clone()).with_custom_data(payload.clone());
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].data.as_ref().unwrap().as_str().unwrap(), payload);
}

#[test]
#[should_panic(expected = "Custom data is too large")]
fn test_custom_data_too_large() {
    let _ = DiscoverServer::new().with_custom_data("x".repeat(MAX_RESPONSE_SIZE));
}

#[test]
fn test_try_with_custom_data_too_large() {
    let err = DiscoverServer::new()
        .try_with_custom_data("x".repeat(MAX_RESPONSE_SIZE))
        .err()
        .unwrap();
    assert!(matches!(err, DiscoverError::InvalidConfig(_)));
}

#[tokio::test]
async fn test_start_twice_fails() {
    let server = DiscoverServer::with_config(test_config(4));
    let handle = server.start().await.unwrap();

    let err = server.start().await.err().unwrap();
    assert!(matches!(err, DiscoverError::AlreadyStarted));

    server.stop();
    let _ = handle.await;
}

#[tokio::test]
async fn test_discover_loopback() {
    let config = test_config(5);
    let server = DiscoverServer::with_config(config.clone().set_listen_addr(Ipv4Addr::LOCALHOST))
        .with_custom_data("loopback");
    let client = DiscoverClient::with_config(config.set_include_loopback(true));

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].ip, Ipv4Addr::LOCALHOST);
    assert_eq!(
        devices[0].data.as_ref().unwrap().as_str().unwrap(),
        "loopback"
    );
}

#[tokio::test]
async fn test_discover_without_resend() {
    let config = test_config(6).set_resend_interval(Duration::ZERO);
    let server = DiscoverServer::with_config(config.clone());
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(1)).await;

    assert_eq!(devices.len(), 1);
}

#[tokio::test]
async fn test_discover_with_periodic_rejoin() {
    // 刷新间隔设为下限附近，让接收循环在发现窗口内至少执行多次 leave+join，
    // 验证定期刷新不会破坏正常应答（即自愈路径本身无副作用）
    let config = test_config(7).set_rejoin_interval(Duration::from_millis(100));
    let server = DiscoverServer::with_config(config.clone());
    let client = DiscoverClient::with_config(config);

    let handle = server.start().await.unwrap();
    // 跨过至少两个刷新周期再发起发现
    tokio::time::sleep(Duration::from_millis(250)).await;
    let devices = client.discover(Duration::from_secs(2)).await.unwrap();
    server.stop();
    let _ = handle.await;

    assert!(
        devices
            .iter()
            .any(|device| device.pid == Some(std::process::id()))
    );
}

// ===== 与 simple-discover-baseline（3.2.0）test_membership_loss_never_recovers_without_restart
// 成对的对比测试：注入完全相同的故障，验证 3.3.0 无需重启即可自愈 =====

#[tokio::test]
async fn test_membership_loss_self_heals_without_restart() {
    // tag 8 与基线工程成对；tag 不同端口/组播地址避免与 7 的测试互扰
    let mut config = test_config(8).set_rejoin_interval(Duration::from_millis(100));
    config.fault_skip_initial_join = true;

    let server = DiscoverServer::with_config(config.clone());
    let handle = server.start().await.unwrap();
    let client = DiscoverClient::with_config(config);

    // 等待若干个刷新周期（不做任何 stop/start/重启操作）
    tokio::time::sleep(Duration::from_millis(600)).await;

    let devices = client.discover(Duration::from_secs(2)).await.unwrap();
    assert!(
        devices
            .iter()
            .any(|device| device.pid == Some(std::process::id())),
        "修复失效：初始 join 失败后，定期刷新应在 ~100ms 内自动补上组播成员关系"
    );

    server.stop();
    let _ = handle.await;
}

#[tokio::test]
async fn test_discover_empty_ports_fails() {
    let config = DiscoverConfig::new().set_ports(Vec::<u16>::new());
    let client = DiscoverClient::with_config(config);

    let err = client
        .discover(Duration::from_millis(10))
        .await
        .err()
        .unwrap();
    assert!(matches!(err, DiscoverError::InvalidConfig(_)));
}

#[tokio::test]
async fn test_server_empty_ports_fails() {
    let config = DiscoverConfig::new().set_ports(Vec::<u16>::new());
    let server = DiscoverServer::with_config(config);

    let err = server.start().await.err().unwrap();
    assert!(matches!(err, DiscoverError::InvalidConfig(_)));
}

#[test]
fn test_decode_rejects_invalid_message_type() {
    let mut buf = encode_request();
    buf[4] = 99;
    assert!(decode_message(&buf).is_err());
}

#[test]
fn test_decode_rejects_oversized_length() {
    let mut buf = vec![0u8; PROTOCOL_HEADER_SIZE];
    buf[0..4].copy_from_slice(&PROTOCOL_MAGIC.to_le_bytes());
    buf[4] = MSG_TYPE_RESPONSE;
    buf[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(decode_message(&buf).is_err());
}

#[test]
fn test_decode_rejects_short_buffer() {
    assert!(decode_message(&[0u8; PROTOCOL_HEADER_SIZE - 1]).is_err());
}

#[test]
fn test_rate_limiter_per_source() {
    let start = Instant::now();
    let mut limiter = RateLimiter::new(2, 0, start);
    let source_a = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let source_b = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));

    assert!(limiter.allow(source_a, start));
    assert!(limiter.allow(source_a, start));
    assert!(!limiter.allow(source_a, start));
    // 其他来源不受影响
    assert!(limiter.allow(source_b, start));

    // 0.5 秒后按 2/s 补充 1 个令牌
    let later = start + Duration::from_millis(500);
    assert!(limiter.allow(source_a, later));
    assert!(!limiter.allow(source_a, later));
}

#[test]
fn test_rate_limiter_global() {
    let start = Instant::now();
    let mut limiter = RateLimiter::new(0, 2, start);
    let source_a = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let source_b = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
    let source_c = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3));

    assert!(limiter.allow(source_a, start));
    assert!(limiter.allow(source_b, start));
    assert!(!limiter.allow(source_c, start));

    let later = start + Duration::from_secs(1);
    assert!(limiter.allow(source_c, later));
}

#[test]
fn test_rate_limiter_disabled() {
    let start = Instant::now();
    let mut limiter = RateLimiter::new(0, 0, start);
    let source = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    for _ in 0..100 {
        assert!(limiter.allow(source, start));
    }
}

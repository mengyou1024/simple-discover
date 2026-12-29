use std::net::Ipv4Addr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::*;
use crate::protocol::MAX_RESPONSE_SIZE;

/// 为每个测试生成独立的组播地址和端口，避免并行测试相互干扰。
/// 组播地址取管理 scoped 239.1.1.x（避开 224.0.0.x 控制协议保留段，与默认组选址理由一致）
fn test_config(tag: u8) -> DiscoverConfig {
    DiscoverConfig::new()
        .multicast_addr(Ipv4Addr::new(239, 1, 1, 200 + tag))
        .ports(vec![20000 + tag as u16])
}

async fn discover_with(
    server: DiscoverServer,
    client: DiscoverClient,
    timeout: Duration,
) -> Vec<DiscoveredDevice> {
    let running = server.start().await.unwrap();
    let devices = client.discover(timeout).await.unwrap();
    running.stop().await;
    devices
}

/// 断言发现结果中"我们的实例"（按约定的 custom 数据识别）唯一呈现：
/// - 机器 UUID 存在时（常规环境）：跨网卡响应必须被去重合并为恰好一条；
/// - 机器 UUID 缺失时（WMI 受限的容器/CI 无法生成指纹）：去重退化为
///   (pid, ip, 源端口)，同实例允许多条，但必须全部来自本进程同一端口。
///
/// 测试专用组播组 + 专用端口下，命中预期数据的响应只可能来自本测试的实例。
fn assert_single_instance(devices: &[DiscoveredDevice], expect_data: serde_json::Value) {
    let ours: Vec<&DiscoveredDevice> = devices
        .iter()
        .filter(|d| d.data.as_ref() == Some(&expect_data))
        .collect();
    assert!(!ours.is_empty(), "未发现自己启动的服务: {devices:?}");
    if ours.iter().all(|d| d.machine_uuid.is_some()) {
        assert_eq!(ours.len(), 1, "UUID 存在时同一实例应被去重合并: {ours:?}");
    } else {
        assert!(
            ours.iter()
                .all(|d| d.pid == Some(std::process::id())
                    && d.source_port == ours[0].source_port),
            "UUID 缺失时多条记录必须同属本进程同一实例: {ours:?}"
        );
    }
}

#[tokio::test]
async fn test_discover_default() {
    // 唯一使用默认端口组（10001-11000）的用例：验证零配置端到端路径。
    // 若默认端口恰被 LAN 内其他 simple-discover 实例全部占用，属环境限制，跳过
    let running = match DiscoverServer::new().start().await {
        Ok(running) => running,
        Err(DiscoverError::NoAvailablePort) => {
            eprintln!("skipping test_discover_default: all default ports occupied");
            return;
        }
        Err(err) => panic!("start failed: {err}"),
    };
    let devices = DiscoverClient::new()
        .discover(Duration::from_secs(2))
        .await
        .unwrap();
    running.stop().await;

    assert!(
        devices
            .iter()
            .any(|device| device.pid == Some(std::process::id()))
    );
}

#[tokio::test]
async fn test_discover_custom_data() {
    let config = test_config(1);
    let server = DiscoverServer::with_config(config.clone())
        .with_custom_data(0)
        .unwrap();
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    assert_single_instance(&devices, json!(0));
    assert!(
        devices
            .iter()
            .any(|d| d.pid == Some(std::process::id()) && d.source_port == 20001)
    );
}

#[derive(Serialize, Deserialize)]
pub struct CustomData {
    name: String,
    version: String,
}

#[tokio::test]
async fn test_discover_custom_struct() {
    let config = test_config(2);
    let server = DiscoverServer::with_config(config.clone())
        .with_custom_data(CustomData {
            name: "My Server".to_string(),
            version: "1.0.0".to_string(),
        })
        .unwrap();
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    assert_single_instance(
        &devices,
        json!({"name": "My Server", "version": "1.0.0"}),
    );
}

#[tokio::test]
async fn test_discover_large_data() {
    let payload = "x".repeat(1000);
    let config = test_config(3);
    let server = DiscoverServer::with_config(config.clone())
        .with_custom_data(payload.clone())
        .unwrap();
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    assert_single_instance(&devices, json!(payload));
}

#[test]
fn test_custom_data_too_large() {
    let err = DiscoverServer::new()
        .with_custom_data("x".repeat(MAX_RESPONSE_SIZE))
        .err()
        .unwrap();
    assert!(matches!(err, DiscoverError::InvalidConfig(_)));
}

#[tokio::test]
async fn test_restart_with_new_builder() {
    // start() 消费构建器；停止后端口应被释放，可用同一配置重新构建并启动
    let config = test_config(13);
    let running = DiscoverServer::with_config(config.clone())
        .start()
        .await
        .unwrap();
    running.stop().await;

    let running = DiscoverServer::with_config(config.clone())
        .start()
        .await
        .unwrap();
    let devices = DiscoverClient::with_config(config)
        .discover(Duration::from_secs(2))
        .await
        .unwrap();
    running.stop().await;

    assert!(
        devices
            .iter()
            .any(|device| device.pid == Some(std::process::id()))
    );
}

#[tokio::test]
async fn test_discover_loopback() {
    // tag 5: 启用回环接口后，客户端可经 127.0.0.1 单播发现本机服务；
    // 同实例的网卡组播路径与回环单播路径经去重合并，仍只呈现一个设备
    let config = test_config(5).include_loopback(true);
    let server = DiscoverServer::with_config(config.clone())
        .with_custom_data("loopback")
        .unwrap();
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    assert_single_instance(&devices, json!("loopback"));
}

#[tokio::test]
async fn test_failed_initial_join_retries_before_full_period() {
    // tag 11: "启动时网络未就绪"的故障应由退避快速重试在 ~1s 内自愈，
    // 而不是等满一个完整刷新周期（内部固定 30s）才可被发现
    let mut config = test_config(11);
    config.faults.skip_initial_join = true;

    let server = DiscoverServer::with_config(config.clone());
    let running = server.start().await.unwrap();
    let client = DiscoverClient::with_config(config);

    // 远小于 30s 周期，但足够完成第一次退避重试（1s）
    tokio::time::sleep(Duration::from_millis(2000)).await;

    let devices = client.discover(Duration::from_secs(2)).await.unwrap();
    assert!(
        devices
            .iter()
            .any(|device| device.pid == Some(std::process::id())),
        "初始 join 失败后应在 ~1s 内退避重试自愈，而非等待完整刷新周期（30s）"
    );

    running.stop().await;
}

#[tokio::test]
async fn test_panic_in_receive_loop_auto_restarts() {
    // tag 12: 注入"接收循环收到首个数据报即 panic"，验证监督循环自动重建套接字、
    // 重新加入组播，无需调用方介入即可恢复可发现性
    let mut config = test_config(12);
    config.faults.panic_on_first_request = true;

    let server = DiscoverServer::with_config(config.clone());
    let running = server.start().await.unwrap();
    let client = DiscoverClient::with_config(config);

    // 第一轮：首个数据报触发 panic，不可能来得及应答
    let devices = client.discover(Duration::from_millis(400)).await.unwrap();
    assert!(
        devices
            .iter()
            .all(|device| device.pid != Some(std::process::id())),
        "第一轮应在应答前 panic"
    );

    // 冷却 + 重建 + 重新加组（各约 1s）之后，服务应自动恢复可发现
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let devices = client.discover(Duration::from_secs(2)).await.unwrap();
    assert!(
        devices
            .iter()
            .any(|device| device.pid == Some(std::process::id())),
        "自愈失败：接收循环 panic 后监督循环应自动重启并恢复可发现性"
    );

    running.stop().await;
}

#[tokio::test]
async fn test_two_servers_in_same_process_both_discovered() {
    // tag 14: 同一进程内两个服务实例（UUID/PID 相同、端口不同）都应被发现，
    // 去重不得合并
    let config = test_config(14).ports(vec![20014, 20114]);
    let server_a = DiscoverServer::with_config(config.clone())
        .with_custom_data("service-a")
        .unwrap();
    let server_b = DiscoverServer::with_config(config.clone())
        .with_custom_data("service-b")
        .unwrap();
    let running_a = server_a.start().await.unwrap();
    let running_b = server_b.start().await.unwrap();

    let devices = DiscoverClient::with_config(config)
        .discover(Duration::from_secs(2))
        .await
        .unwrap();

    running_a.stop().await;
    running_b.stop().await;

    let own: Vec<_> = devices
        .iter()
        .filter(|d| d.pid == Some(std::process::id()))
        .collect();
    assert_eq!(own.len(), 2, "同进程两个实例不应被去重合并: {:?}", own);
    assert!(
        own.iter()
            .any(|d| d.data.as_ref().unwrap().as_str() == Some("service-a"))
    );
    assert!(
        own.iter()
            .any(|d| d.data.as_ref().unwrap().as_str() == Some("service-b"))
    );
}

#[tokio::test]
async fn test_invalid_multicast_addr_fails() {
    // 非组播地址必须在启动/发现时报错，而非静默失效
    let config = DiscoverConfig::new().multicast_addr(Ipv4Addr::new(192, 168, 1, 1));

    let err = DiscoverServer::with_config(config.clone())
        .start()
        .await
        .err()
        .unwrap();
    assert!(matches!(err, DiscoverError::InvalidConfig(_)));

    let err = DiscoverClient::with_config(config)
        .discover(Duration::from_millis(10))
        .await
        .err()
        .unwrap();
    assert!(matches!(err, DiscoverError::InvalidConfig(_)));
}

#[tokio::test]
async fn test_port_zero_fails() {
    // 端口 0 会让服务端绑到随机临时端口而客户端无法探测，必须报错
    let config = DiscoverConfig::new().ports(vec![0]);

    let err = DiscoverServer::with_config(config.clone())
        .start()
        .await
        .err()
        .unwrap();
    assert!(matches!(err, DiscoverError::InvalidConfig(_)));

    let err = DiscoverClient::with_config(config)
        .discover(Duration::from_millis(10))
        .await
        .err()
        .unwrap();
    assert!(matches!(err, DiscoverError::InvalidConfig(_)));
}

#[tokio::test]
async fn test_discover_without_machine_id() {
    // tag 15: 关闭身份广播后，uuid 改为一次性随机实例 ID、pid 为 null，
    // 自定义数据仍正常携带；随机实例 ID 仍支持跨网卡去重，同一实例只呈现一个设备
    let config = test_config(15).broadcast_machine_id(false);
    let server = DiscoverServer::with_config(config.clone())
        .with_custom_data("anon")
        .unwrap();
    let client = DiscoverClient::with_config(config);

    let devices = discover_with(server, client, Duration::from_secs(2)).await;

    // opt-out 时 uuid 为随机实例 ID，恒存在 → 跨网卡合并有保障，可断言唯一
    let ours: Vec<_> = devices
        .iter()
        .filter(|d| d.data.as_ref() == Some(&json!("anon")))
        .collect();
    assert_eq!(
        ours.len(),
        1,
        "opt-out 后同一实例仍应跨网卡合并: {devices:?}"
    );
    let device = ours[0];
    assert!(device.machine_uuid.is_some(), "opt-out 应携带随机实例 ID");
    assert!(device.pid.is_none());
    assert_eq!(device.source_port, 20015);
}

#[tokio::test]
async fn test_rebuild_exit_restarts_socket() {
    // tag 16: 注入"首个数据报即判定 socket 卡死、请求重建"，验证监督循环的
    // Rebuild 分支（与 panic 分支互补）：冷却 → 重绑套接字 → 重新加组 → 恢复应答
    let mut config = test_config(16);
    config.faults.rebuild_on_first_request = true;

    let server = DiscoverServer::with_config(config.clone())
        .with_custom_data("rebuild")
        .unwrap();
    let running = server.start().await.unwrap();
    let client = DiscoverClient::with_config(config);

    // 第一轮：首个数据报触发 Rebuild，不可能来得及应答
    let devices = client.discover(Duration::from_millis(400)).await.unwrap();
    assert!(
        devices.iter().all(|d| d.data.as_ref() != Some(&json!("rebuild"))),
        "第一轮应在应答前触发 Rebuild"
    );

    // 冷却 + 重绑 + 重新加组（各约 1s）之后，重建轮正常应答
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let devices = client.discover(Duration::from_secs(2)).await.unwrap();
    assert!(
        devices
            .iter()
            .any(|d| d.data.as_ref() == Some(&json!("rebuild"))),
        "Rebuild 后监督循环应自动重建并恢复可发现性"
    );

    running.stop().await;
}

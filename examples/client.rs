use std::time::Duration;

use simple_discover::DiscoverClient;

#[tokio::main]
async fn main() {
    env_logger::init();

    // 使用默认配置（基于 UUID+PID 去重）
    let client = DiscoverClient::new();
    let devices = client.discover(Duration::from_secs(5)).await.unwrap();

    // 或者使用自定义配置
    // use std::net::Ipv4Addr;
    // use simple_discover::DiscoverConfig;

    // let config = DiscoverConfig::new()
    //     .multicast_addr(Ipv4Addr::new(239, 1, 1, 20))
    //     .ports(vec![20001, 20010, 20100])
    //     .include_loopback(true); // 同时通过回环接口发现本机服务
    // let client = DiscoverClient::with_config(config);
    // let devices = client.discover(Duration::from_secs(5)).await.unwrap();

    println!("Found {} device(s):\n", devices.len());

    for (i, device) in devices.iter().enumerate() {
        println!("Device {}:", i + 1);
        println!("  IP: {}", device.ip);
        println!("  Port: {}", device.source_port);
        println!("  Latency: {} ms", device.latency_ms);
        if let Some(uuid) = &device.machine_uuid {
            println!("  Machine UUID: {}", uuid);
        }
        if let Some(pid) = device.pid {
            println!("  PID: {}", pid);
        }
        if let Some(data) = &device.data {
            println!(
                "  Custom Data: {}",
                serde_json::to_string_pretty(data).unwrap()
            );
        } else {
            println!("  Custom Data: <none>");
        }
        println!();
    }
}

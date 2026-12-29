# Simple Discover

A lightweight service discovery library based on Rust, using UDP multicast to implement automatic device discovery within local area networks. Supports custom data transmission and reliable application-layer protocols.

## ✨ Features

- 🔍 **Automatic Discovery**: Zero configuration, automatically discovers devices in the LAN
- 📦 **Custom Data**: Servers can carry arbitrary JSON-formatted custom data in responses
- 🔄 **Multi-port Fault Tolerance**: Supports multiple ports (10001, 10010, 10100, 11000) to prevent port occupation issues
- ✅ **Data Validation**: Uses CRC32 checksums to ensure data integrity
- 📋 **Reliable Protocol**: Custom application-layer protocol with CRC32 integrity checks and request retries to mitigate UDP packet loss
- ⚙️ **Highly Configurable**: Supports custom multicast addresses, port lists, resend intervals, and metadata
- 🖥️ **Multi-NIC Support**: Automatically sends multicast requests on all network interfaces; falls back to loopback unicast when no non-loopback interface is available
- 🎯 **Smart Deduplication**: Automatically deduplicates based on machine UUID + process PID, avoiding duplicate discovery of local instances; falls back to IP + source port when UUID/PID is missing
- 🛡️ **Basic Protection**: Built-in per-source and global rate limiting on the server; multicast TTL is fixed at 1 to stay within the local link
- 🔁 **Reliable Discovery**: Periodically resends requests within the timeout window and collects all responses on every network interface
- 🩹 **Multicast Self-Healing**: The server periodically force-rejoins the multicast group (leave+join to re-trigger IGMP Report), automatically recovering discoverability after NIC resets, cable replugs, switch IGMP snooping pruning, or boot-before-network — no process restart needed; the receive task can also be re-`start()`ed after an abnormal exit

## 📦 Installation

Add dependencies to `Cargo.toml`:

```toml
[dependencies]
simple-discover = "*"
serde_json = "*"
tokio = { version = "*", features = ["full"] }
```

## 🚀 Quick Start

### Basic Examples

#### Server

The simplest server implementation:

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

#### Client

The simplest client implementation:

```rust
use simple_discover::DiscoverClient;
use std::time::Duration;

#[tokio::main]
async fn main() {
    env_logger::init();
    
    let client = DiscoverClient::new();
    let devices = client.discover(Duration::from_secs(5)).await.unwrap();
    
    println!("Discovered {} devices:\n", devices.len());
    for (i, device) in devices.iter().enumerate() {
        println!("Device {}: IP = {}", i + 1, device.ip);
    }
}
```

### Advanced Usage

#### Server with Custom Data

The server can carry custom metadata in responses (such as service name, version, capabilities, etc.):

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

#### Full Custom Configuration

Customize both network configuration and service data:

```rust
use std::net::Ipv4Addr;
use simple_discover::{DiscoverConfig, DiscoverServer};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    
    // Custom network configuration
    let config = DiscoverConfig::new()
        .set_multicast_addr(Ipv4Addr::new(224, 0, 0, 200))
        .set_ports(vec![20001, 20010, 20100])
        .set_listen_addr(Ipv4Addr::new(192, 168, 1, 100));
    
    // Create server with custom data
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

#### Client Receiving Custom Data

The client can retrieve custom data returned by the server, including machine UUID and process PID:

```rust
use simple_discover::DiscoverClient;
use std::time::Duration;

#[tokio::main]
async fn main() {
    env_logger::init();
    
    let client = DiscoverClient::new();
    let devices = client.discover(Duration::from_secs(5)).await.unwrap();
    
    println!("Discovered {} devices:\n", devices.len());
    
    for (i, device) in devices.iter().enumerate() {
        println!("Device {}:", i + 1);
        println!("  IP: {}", device.ip);
        println!("  Port: {}", device.source_port);
        
        if let Some(uuid) = &device.machine_uuid {
            println!("  Machine UUID: {}", uuid);
        }
        
        if let Some(pid) = device.pid {
            println!("  Process ID: {}", pid);
        }
        
        if let Some(data) = &device.data {
            println!("  Custom Data: {}", serde_json::to_string_pretty(data).unwrap());
        } else {
            println!("  Custom Data: <none>");
        }
        println!();
    }
}
```

Example output:
```
Discovered 2 devices:

Device 1:
  IP: 192.168.1.100
  Port: 10001
  Latency: 3 ms
  Machine UUID: f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9
  Process ID: 12345
  Custom Data: {
    "name": "My Service",
    "version": "1.0.0",
    "capabilities": ["http", "grpc"]
  }

Device 2:
  IP: 192.168.1.101
  Port: 10001
  Latency: 5 ms
  Machine UUID: a7e92c4d8f1b3a5e6c7d9f0a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c
  Process ID: 67890
  Custom Data: <none>
```

**Protocol Format**:
The server response payload uses a nested structure:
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
Where the `custom` field contains user-defined data and can be `null`.

**Smart Deduplication**:
- The client automatically deduplicates based on `machine_uuid` + `pid`, keeping the record with the lowest latency
- The same process instance on the same machine is discovered only once
- Supports running multiple different process instances on the same machine
- Falls back to `IP + response source port` when machine UUID or PID is missing, avoiding cross-machine merging
- Enabled by default, no configuration required

## 📖 API Reference

### Configuration Options

The `DiscoverConfig` struct contains the following configurable items:

| Field | Type | Default Value | Description |
|-------|------|---------------|-------------|
| `multicast_addr` | `Ipv4Addr` | `224.0.0.100` | Multicast address |
| `ports` | `Vec<u16>` | `[10001, 10010, 10100, 11000]` | List of listening ports |
| `listen_addr` | `Ipv4Addr` | `0.0.0.0` (UNSPECIFIED) | Custom listen address (automatically selected when set to UNSPECIFIED) |
| `include_loopback` | `bool` | `false` | Whether to also use the loopback interface to discover local services |
| `resend_interval` | `Duration` | `500ms` | Resend interval for discovery requests; set to 0 to disable resending |
| `rate_limit_per_source` | `u32` | `50` | Maximum responses per second per source IP on the server; 0 disables the limit |
| `rate_limit_global` | `u32` | `500` | Maximum global responses per second on the server; 0 disables the limit |
| `rejoin_interval` | `Duration` | `30s` | Server multicast membership refresh interval (self-healing); minimum effective value is 100ms |

Configure using builder pattern:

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

### Server API

#### Creating a Server

```rust
// Using default configuration
let server = DiscoverServer::new();

// Using custom configuration
let config = DiscoverConfig::new()
    .set_multicast_addr(Ipv4Addr::new(224, 0, 0, 200));
let server = DiscoverServer::with_config(config);
```

#### Setting Custom Data

```rust
let server = DiscoverServer::new()
    .with_custom_data(serde_json::json!({"key": "value"}));
```

Or combined with configuration:

```rust
let server = DiscoverServer::with_config(config)
    .with_custom_data(serde_json::json!({"service": "my-app"}));
```

Use `try_with_custom_data()` if you prefer handling serialization or size-limit errors yourself:

```rust
let server = DiscoverServer::new()
    .try_with_custom_data(serde_json::json!({"key": "value"}))?;
```

#### Starting and Stopping

```rust
// Start the server (each server instance can only be started once; a second call returns AlreadyStarted)
let handle = server.start().await?;

// Stop the server
server.stop();
let _ = handle.await;
```

### Client API

#### Creating a Client

```rust
// Using default configuration
let client = DiscoverClient::new();

// Using custom configuration
let config = DiscoverConfig::new()
    .set_multicast_addr(Ipv4Addr::new(224, 0, 0, 200));
let client = DiscoverClient::with_config(config);
```

#### Initiating Discovery Requests

```rust
let devices = client.discover(Duration::from_secs(5)).await?;
```

Within the `timeout` window, the client resends requests at `resend_interval` (500ms by default) and keeps collecting all responses on every network interface until timeout, then deduplicates and returns them.

If no non-loopback interface is available (for example in a loopback-only container/CI), the client automatically falls back to `127.0.0.1` unicast discovery for local services. You can also set `set_include_loopback(true)` to explicitly enable loopback discovery.

### Data Structures

#### `DiscoveredDevice`

The struct returned after the client discovers devices:

```rust
pub struct DiscoveredDevice {
    /// Device IP address
    pub ip: Ipv4Addr,
    /// Custom data (if provided by the server, i.e. the contents of the server's `custom` field)
    pub data: Option<serde_json::Value>,
    /// Response source port
    pub source_port: u16,
    /// Machine UUID (used to uniquely identify physical machines)
    pub machine_uuid: Option<String>,
    /// Process ID (used to distinguish different processes on the same machine)
    pub pid: Option<u32>,
    /// Response latency in milliseconds
    pub latency_ms: u32,
}
```

**Field Descriptions**:
- `ip`: Device IP address
- `data`: User-defined business data (the contents of the server's `custom` field)
- `source_port`: Server response source port number
- `machine_uuid`: Machine unique identifier (generated by `machineid-rs` library)
- `pid`: Server process ID
- `latency_ms`: Latency from sending request to receiving response (in milliseconds)

**Smart Deduplication Mechanism**:
- The client deduplicates by default using the `(machine_uuid, pid)` combination; when either is missing it falls back to `(ip, source_port)`
- For the same instance, keeps the record with the lowest latency
- Ensures the same process instance on the same machine appears only once
- Supports device discovery in multi-NIC environments

### Custom Data Format

Custom data can be any type that can be serialized to JSON:

```rust
use serde_json::json;

// Simple object
let data1 = json!({"name": "service-a"});

// Nested object
let data2 = json!({
    "service": "api-gateway",
    "config": {
        "port": 8080,
        "protocol": "https"
    },
    "tags": ["production", "v1"]
});

// Array
let data3 = json!(["feature1", "feature2", "feature3"]);

// Primitive types
let data4 = json!("just a string");
let data5 = json!(42);
```

**Notes**:
- The Payload is always a non-empty object containing three fields: `uuid`, `pid`, and `custom`
- The `custom` field contains user-defined data, which is `null` if not set
- Server responses always use a nested structure: `{"uuid": "...", "pid": ..., "custom": {...}}`

## 🔧 Protocol Design

To identify and validate UDP messages, simple-discover uses a custom application-layer protocol (UDP is message-oriented and has no packet-sticking issue; request retries are used to mitigate packet loss):

### Protocol Header Structure

```
+--------+------+--------+--------+----------+
| Magic  | Type | Length | CRC32  | Payload  |
| 4 bytes|1 byte|4 bytes |4 bytes | variable |
+--------+------+--------+--------+----------+
```

### Field Descriptions

- **Magic**: `0x53445343` ("SDSC:Simple Discover Service Code") - Protocol magic number for identifying valid packets
- **Type**: Message type (0=Request, 1=Response)
- **Length**: Payload length (in bytes)
- **CRC32**: CRC32 checksum of the Payload to ensure data integrity
- **Payload**: Actual data in JSON format (optional)

### Message Format

#### Request Message

- **Purpose**: Client initiates device discovery request
- **Payload**: Empty (length is 0)

```
Header: Magic + Type(0) + Length(0) + CRC32(empty)
Payload: (empty)
```

#### Response Message

- **Purpose**: Server responds to discovery request
- **Payload**: Nested structure containing machine UUID, process PID, and custom data

Response format (always a non-empty object):
```
{
  "uuid": "f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9",
  "pid": 12345,
  "custom": {
    "name": "My Service",
    "version": "1.0.0"
  }
}
```

Response without custom data:
```json
{
  "uuid": "f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9",
  "pid": 12345,
  "custom": null
}
```

**Field Descriptions**:
- `uuid`: Machine unique identifier (SHA256 hash, e.g., `f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9`, may be null if retrieval fails)
- `pid`: Server process ID (always present)
- `custom`: User-defined business data (can be null)

**Design Advantages**:
- Clear structure, easy to extend with new fields in the future
- `custom` field is independent, doesn't affect system metadata
- Payload is always a non-empty object, maintaining protocol consistency

### Design Principles

1. **Simplicity**: Removed redundant Version field to reduce protocol overhead
2. **Separation of Concerns**: Message type is managed by the Type field in the Header, Payload only carries business data
3. **Structured**: Uses a unified nested structure (uuid + pid + custom) for easy extension and parsing
4. **Reliability**: Ensures data integrity through CRC32 checksums

## 🧪 Running Examples

Open two terminals in the project root directory:

```bash
# Terminal 1: Start the server
cargo run --example server

# Terminal 2: Run the client (in another terminal)
cargo run --example client
```

## 📝 Use Cases

- **Microservice Discovery**: Automatic discovery and registration of microservices within LAN
- **P2P Networks**: Node discovery in peer-to-peer applications
- **IoT Device Management**: Automatic discovery and configuration of IoT devices
- **Distributed Systems**: Dynamic joining and leaving of cluster nodes
- **Development Tools**: Automatic service connection in local development environments

## ⚠️ Considerations

1. **LAN Limitation**: Only applicable to LAN environments, relies on UDP multicast support
2. **Firewall Configuration**: Ensure firewalls allow multicast traffic and configured ports
3. **Cross-subnet Limitation**: Multicast typically cannot cross different subnets
4. **Data Size**: A single response packet (including the 13-byte protocol header and the `uuid`/`pid`/`custom` wrapper) is limited to 1472 bytes (safe for MTU 1500, avoiding IP fragmentation), leaving about 1.3 KB for custom data; `with_custom_data()` panics when exceeded, or use `try_with_custom_data()` to handle the error
5. **Security**: No encryption or authentication mechanisms provided, only suitable for trusted network environments. The server includes built-in per-source IP and global token-bucket rate limiting (default 50/s and 500/s, configurable or disabled with 0), and client multicast TTL is fixed at 1 to stay within the local link; spoofed-source requests cannot be fully prevented
6. **Serialization Requirements**: `with_custom_data()` / `try_with_custom_data()` require data to be successfully serializable to JSON, avoid using special floating-point numbers (such as `NaN`, `Infinity`)
7. **Machine UUID**: Uses the `machineid-rs` library to obtain machine unique identifier, which may return the same value in some virtualized environments
8. **Multi-NIC Support**: The client automatically sends multicast requests on all available IPv4 network interfaces, skipping loopback addresses by default; it falls back to loopback unicast when no non-loopback interface is available, or you can enable loopback explicitly via `include_loopback`

## 📄 License

This project is licensed under the MIT License.

## 🤖 AI-Assisted Development

This project was developed with AI assistance, using Alibaba Cloud Tongyi Lingma for code generation, refactoring, and documentation writing.

## 🤝 Contributing

Issues and Pull Requests are welcome!

# Simple Discover

A lightweight service discovery library based on Rust, using UDP multicast to implement automatic device discovery within local area networks. Supports custom data transmission and reliable application-layer protocols.

## ✨ Features

- 🔍 **Automatic Discovery**: Zero configuration, automatically discovers devices in the LAN
- 📦 **Custom Data**: Servers can carry arbitrary JSON-formatted custom data in responses
- 🔄 **Multi-port Fault Tolerance**: Supports multiple ports (10001, 10010, 10100, 11000) to prevent port occupation issues
- ✅ **Data Validation**: Uses CRC32 checksums to ensure data integrity
- 📋 **Reliable Protocol**: Custom application-layer protocol with CRC32 integrity checks and request retries to mitigate UDP packet loss
- ⚙️ **Minimal Configuration**: Only four settings are exposed — multicast address, port list, loopback usage, and machine-identity broadcast; resend cadence, multicast refresh, and rate limiting are fixed to safe defaults for zero-friction out-of-box use
- 🖥️ **Multi-NIC Support**: Automatically sends multicast requests on all network interfaces, explicitly pinning each interface's multicast egress (IP_MULTICAST_IF); falls back to loopback unicast (local-only, with a warning) when no non-loopback interface is available or all of them fail to bind
- 🎯 **Smart Deduplication**: Automatically deduplicates based on machine UUID + process PID + source port, distinguishing multiple service instances within one process; falls back to PID + IP + source port when the UUID is missing
- 🛡️ **Basic Protection**: Built-in per-source and global rate limiting on the server; multicast TTL is fixed at 1 to stay within the local link; client response collection is capped and requests resend at a fixed safe interval; machine identity broadcast can be disabled (privacy opt-out)
- 🔁 **Reliable Discovery**: Periodically resends requests within the timeout window and collects all responses on every network interface
- 🧭 **Observability**: Structured events and lifecycle spans via tracing; automatically bridges to the `log` facade when no subscriber is installed, so classic backends like env_logger keep working
- 🩹 **Multicast Self-Healing**: The server periodically force-rejoins the multicast group (leave+join to re-trigger IGMP Report), automatically recovering discoverability after NIC resets, cable replugs, switch IGMP snooping pruning, or boot-before-network — no process restart needed; when membership is missing, retries back off exponentially starting at 1s before returning to the steady interval; if the receive task panics or hits persistent receive errors, a supervisor automatically rebuilds the socket and rejoins the group, with exponential cooldown backoff on repeated fast failures and no caller intervention required

## 📦 Installation

Add dependencies to `Cargo.toml`:

```toml
[dependencies]
simple-discover = "4"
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
    
    let running = DiscoverServer::new().start().await?;
    
    println!("Server is running. Press Ctrl+C to stop.");
    signal::ctrl_c().await?;
    
    running.stop().await;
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
        .with_custom_data(custom_data)?;
    
    let running = server.start().await?;
    println!("Server is running with custom data. Press Ctrl+C to stop.");
    
    signal::ctrl_c().await?;
    running.stop().await;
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
        .multicast_addr(Ipv4Addr::new(239, 1, 1, 20))
        .ports(vec![20001, 20010, 20100])
        .include_loopback(false);
    
    // Create server with custom data
    let server = DiscoverServer::with_config(config)
        .with_custom_data(json!({
            "service": "my-app",
            "port": 8080
        }))?;
    
    let running = server.start().await?;
    println!("Server running with custom configuration.");
    
    // ...the service keeps running until you need to stop it:
    running.stop().await;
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
        println!("  Latency: {} ms", device.latency_ms);
        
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
- The client automatically deduplicates based on `machine_uuid` + `pid` + `source_port`, keeping the record with the lowest latency
- The same service instance (same process, same port) is discovered only once; responses across NICs are merged automatically
- Supports multiple different processes on the same machine, and multiple service instances within one process (bound to different ports)
- Falls back to `IP + response source port` when machine UUID is missing
- Known limitation: cloned VMs/containers may produce identical UUIDs and PIDs, in which case different machines can be merged (see Consideration 7)
- Enabled by default, no configuration required

## 📖 API Reference

### Configuration Options

`DiscoverConfig` exposes only the four commonly used settings below; all other behaviors are fixed to safe defaults:

| Setter | Type | Default Value | Description |
|--------|------|---------------|-------------|
| `multicast_addr` | `Ipv4Addr` | `239.1.1.10` | Multicast address (must be a multicast address; validated at start/discover; defaults to administratively scoped 239.0.0.0/8, avoiding the reserved 224.0.0.x control range) |
| `ports` | `Vec<u16>` | `[10001, 10010, 10100, 11000]` | List of listening ports (must be non-empty and contain no 0; validated at start/discover); each server instance occupies one available port, so the number of server instances on a single machine cannot exceed the list length |
| `include_loopback` | `bool` | `false` | Whether the client also uses the loopback interface to discover local services (when no non-loopback interface exists it already falls back to loopback unicast automatically, so this is not required) |
| `broadcast_machine_id` | `bool` | `true` | Whether to broadcast machine identity; false is a privacy opt-out — no hardware query, uuid becomes a one-time random instance ID (no machine information) and pid is null; cross-NIC deduplication still works (see Considerations 7/10) |

Fixed internal behaviors (not configurable): discovery requests resend every 500ms; the server force-refreshes multicast membership (leave+join to re-trigger an IGMP Report) every 30s, with fast retries starting at 1s and backing off exponentially until the first successful join; server responses are rate-limited at 50/s per source and 500/s globally.

Configure using chained setters:

```rust
use std::net::Ipv4Addr;
use simple_discover::DiscoverConfig;

let config = DiscoverConfig::new()
    .multicast_addr(Ipv4Addr::new(239, 1, 1, 20))
    .ports(vec![20001, 20010, 20100, 21000])
    .include_loopback(false)
    .broadcast_machine_id(true);
```

All `DiscoverConfig` fields are private; construct it only via `DiscoverConfig::new()` (or `Default::default()`) plus setters. Adding new settings or adjusting the fixed internal values later will not break existing construction code.

`start()` / `discover()` validate the configuration: the port list must be non-empty and contain no 0, and `multicast_addr` must be a multicast address (224.0.0.0–239.255.255.255); otherwise they return `DiscoverError::InvalidConfig` instead of failing silently.

### Server API

#### Creating a Server

```rust
// Using default configuration
let server = DiscoverServer::new();

// Using custom configuration
let config = DiscoverConfig::new()
    .multicast_addr(Ipv4Addr::new(224, 0, 0, 200));
let server = DiscoverServer::with_config(config);
```

#### Setting Custom Data

`with_custom_data()` returns `Result<Self>`: it returns `DiscoverError::InvalidConfig` when the data cannot be serialized to JSON or the encoded full response exceeds the 1472-byte limit — it never panics.

The method is pure CPU work (serialization + length check) and **does not query hardware information synchronously**: the length check estimates the uuid with a fixed-length placeholder (SHA256 hex = 64 chars, an upper bound), so the actual response is never longer. The real machine fingerprint is fetched lazily inside `start()` on the blocking thread pool, so calling it from an async context is safe.

```rust
let server = DiscoverServer::new()
    .with_custom_data(serde_json::json!({"key": "value"}))?;
```

Or combined with configuration:

```rust
let server = DiscoverServer::with_config(config)
    .with_custom_data(serde_json::json!({"service": "my-app"}))?;
```

#### Starting and Stopping

`start()` consumes the builder and returns a `RunningServer` handle (double-start is prevented at compile time):

```rust
// Start the server and obtain the running handle
let running = server.start().await?;

// Graceful stop: signal the background task and wait for it to exit
running.stop().await;
```

`RunningServer` behavior:

- `stop().await`: graceful stop; waits for the background task (including multicast refresh/supervision loops) to fully exit, releasing the port
- Dropping directly (without calling `stop`): also signals the service to stop, but does not wait for the task to exit
- To "restart": stop, then build a new `DiscoverServer` from the same configuration and `start()` again

### Client API

#### Creating a Client

```rust
// Using default configuration
let client = DiscoverClient::new();

// Using custom configuration
let config = DiscoverConfig::new()
    .multicast_addr(Ipv4Addr::new(224, 0, 0, 200));
let client = DiscoverClient::with_config(config);
```

#### Initiating Discovery Requests

```rust
let devices = client.discover(Duration::from_secs(5)).await?;
```

Within the `timeout` window, the client resends requests at a fixed internal interval of 500ms and keeps collecting all responses on every network interface until timeout, then deduplicates and returns them.

If no non-loopback interface is available (for example in a loopback-only container/CI), or non-loopback interfaces exist but all their sockets fail to bind (logged as a warning), the client automatically falls back to `127.0.0.1` unicast discovery — local services only, remote devices will not be found. You can also set `include_loopback(true)` to explicitly enable the loopback path.

### Data Structures

#### `DiscoveredDevice`

The struct returned after the client discovers devices:

```rust
#[non_exhaustive]
pub struct DiscoveredDevice {
    /// Device IP address
    pub ip: Ipv4Addr,
    /// Custom data (if provided by the server, i.e. the contents of the server's `custom` field)
    pub data: Option<serde_json::Value>,
    /// Response source port
    pub source_port: u16,
    /// Machine identifier (by default a fingerprint of hardware/software components,
    /// changed by renaming the machine or upgrading the OS, so not stable across time;
    /// a one-time random instance ID when the server disables identity broadcast;
    /// None if retrieval fails)
    pub machine_uuid: Option<String>,
    /// Process ID (used to distinguish different processes on the same machine; None when
    /// the server disables identity broadcast)
    pub pid: Option<u32>,
    /// Response latency in milliseconds: time since the most recent probe was sent;
    /// with resending enabled, a lower-bound estimate of the actual latency
    pub latency_ms: u32,
}
```

**Field Descriptions**:
- `ip`: Device IP address
- `data`: User-defined business data (the contents of the server's `custom` field)
- `source_port`: Server response source port number
- `machine_uuid`: Machine identifier. By default a fingerprint generated by `machineid-rs` from hardware/software components (a configuration snapshot — renaming the machine, upgrading the OS, or changing hardware alters it, so it is not stable across time); when the server disables identity broadcast it becomes a one-time random instance ID; None if retrieval fails
- `pid`: Server process ID; None when the server disables identity broadcast
- `latency_ms`: Time from the most recent probe send to receiving the response (in milliseconds). With resending enabled, a response may correspond to an earlier request, so this is a lower-bound estimate of the actual latency

**Smart Deduplication Mechanism**:
- The client deduplicates by default using the `(machine_uuid, pid, source_port)` combination; when UUID is missing it falls back to `(ip, source_port)`
- For the same instance, keeps the record with the lowest latency
- Ensures each service instance appears only once; multiple service instances within one process (different ports) are kept separately
- Supports device discovery in multi-NIC environments (responses of one instance share the same source port across NICs and are merged)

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
- `uuid`: Machine unique identifier (SHA256 hash, e.g., `f1323b1f5db498fe67f48a6b93cdb1596061537af869f05c4397e0dab7c5d9c9`, may be null if retrieval fails; a one-time random instance ID when the server disables identity broadcast)
- `pid`: Server process ID (null when the server disables identity broadcast)
- `custom`: User-defined business data (can be null)

**Design Advantages**:
- Clear structure, easy to extend with new fields in the future
- `custom` field is independent, doesn't affect system metadata
- Payload is always a non-empty object, maintaining protocol consistency

### Design Principles

1. **Simplicity**: The header is only 13 bytes with no redundant fields, minimizing protocol overhead
2. **Separation of Concerns**: Message type is managed by the Type field in the Header, Payload only carries business data
3. **Structured**: Uses a unified nested structure (uuid + pid + custom) for easy extension and parsing
4. **Reliability**: Ensures Payload integrity through CRC32 checksums

### Protocol Limitations (frozen at the byte level)

The format is locked by golden-byte tests, so the following limitations cannot be fixed within the existing format — see Considerations 11/12:

- **CRC32 covers the Payload only**, not the header: bit flips in the Type/Length fields are undetectable
- **No version field**: implementations cannot negotiate; evolution requires new Type values or a new Magic
- **No request-response correlation** (requests carry no payload or transaction ID): responses can be forged and injected by any host on the LAN

## 🧭 Logging and Observability

The library emits diagnostics through [tracing](https://docs.rs/tracing):

- **Applications with a tracing subscriber installed** (e.g. `tracing_subscriber::fmt().init()`) get structured events and span context directly. Lifecycle spans (info level):
  - `server_start`: `multicast` / `ports` / `machine_id` / `bound` / `joined`
  - `server_stop`: `RunningServer::stop`
  - `discover`: `timeout_ms` / `multicast` / `ports` / `sockets` / `found`
- Hot-path events: `recv request` (`src` / `multicast` / `bytes`) and `found device` (`ip` / `port` / `uuid` / `pid` / `latency_ms`) are emitted at debug level; `response sent` is at trace level
- **Applications without a subscriber**: the `log` feature of tracing automatically downgrades events to the `log` facade, so traditional backends such as `env_logger` keep working out of the box (the bundled examples do exactly this); fields are appended after the message as `key=value` pairs
- Two caveats: (a) the bridge is either-or — once a subscriber is installed, the `log` facade no longer receives this library's events; (b) under the log bridge, spans additionally emit single log lines at their level (enter/exit records are trace-level with target `tracing::span*`), filterable by target
- The library never initializes any global subscriber or logger; when the host installs neither, logging call sites are statically gated and cost nearly nothing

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
4. **Data Size**: A single response packet (including the 13-byte protocol header and the `uuid`/`pid`/`custom` wrapper) is limited to 1472 bytes (safe for standard Ethernet MTU 1500; lower-MTU links such as PPPoE may still fragment), leaving about 1.3 KB for custom data; `with_custom_data()` returns `DiscoverError::InvalidConfig` when exceeded
5. **Security**: No encryption or authentication mechanisms provided, only suitable for trusted network environments. The server includes built-in per-source IP and global token-bucket rate limiting (fixed at 50/s and 500/s internally), and client multicast TTL is fixed at 1 to stay within the local link. Spoofed-source requests cannot be prevented; moreover, rate limiting runs before full decoding and the magic number is public, so anyone who knows the wire format can exhaust a source's token bucket with header-plausible garbage packets, denying the discovery service to legitimate clients (a denial of availability rather than data disclosure — an intentional trade-off of keeping pre-limit checks O(1) under the trusted-LAN premise)
6. **Serialization Requirements**: `with_custom_data()` requires data to be successfully serializable to JSON, avoid using special floating-point numbers (such as `NaN`, `Infinity`), otherwise it returns an error
7. **Machine UUID**: Uses the `machineid-rs` library to obtain machine unique identifier, which may return the same value in some virtualized environments; cloned VMs/containers may also share the same PID, in which case UUID+PID deduplication can merge different machines into one device. The identifier is derived from components such as username, machine name, MAC, and OS name, so renaming the machine, upgrading the OS, or changing hardware alters it — it is not stable across time. You can disable machine-fingerprint broadcast via `broadcast_machine_id(false)` (privacy opt-out): uuid then becomes a one-time random instance ID (no machine information, regenerated on each start) and pid is null, and the client can still merge the same instance across NICs via that instance ID
8. **Multi-NIC Support**: The client automatically sends multicast requests on all available IPv4 network interfaces, skipping loopback addresses by default; it falls back to loopback unicast — discovering only local services, with a warning when non-loopback interfaces exist but all fail to bind — or you can enable the loopback path explicitly via `include_loopback`
9. **Multicast Self-Healing Precondition**: The periodic leave+join re-triggers an IGMP Report only if this socket is the **sole member** of the multicast group on the interface — kernel multicast membership is reference-counted across sockets, so if another process on the machine (or another `DiscoverServer` instance in the same process) has joined the same group, neither the leave nor the join emits actual IGMP packets and self-healing silently becomes a no-op. This library's client does not join the multicast group (responses are unicast), so it does not trigger this limitation; typical device deployments (this program is the only group member) are unaffected; enabling an IGMP querier on the switch is the proper network-layer fix. Two further nuances: the periodic leave+join itself emits an IGMP Leave every cycle on querier-enabled networks, and if the immediately following Report is lost it can briefly trigger pruning (the "self-heal" occasionally causes the very failure it cures); the default group is now administratively scoped 239.1.1.10 (avoiding the reserved 224.0.0.x control range); 239.0.0.0/8 IS subject to IGMP snooping pruning, so the self-healing above genuinely applies to the default group (still under the sole-member precondition) — keep custom addresses within this administratively scoped range as well
10. **Privacy**: The machine UUID in responses is an HMAC-SHA256 over components such as username, machine name, and MAC address (with a publicly known constant key), broadcast in cleartext to the whole LAN. Low-entropy components can be recovered by offline guessing, and the identifier is stable and usable for cross-network device tracking; use only in trusted networks. Disable machine-fingerprint broadcast via `broadcast_machine_id(false)` as a mitigation: a one-time random instance ID replaces the fingerprint, preventing cross-session/cross-network tracking (see Consideration 7)
11. **Protocol Freeze and Wire-Format Limitations**: The packet format is locked byte-by-byte by golden tests and existing field semantics must not change. This cements three protocol-level limitations: (a) CRC32 covers the Payload only, not the 13-byte header — bit flips in Type/Length are undetectable; (b) there is no version field, so implementations cannot negotiate; (c) requests carry no payload and no transaction ID, so responses cannot be correlated with requests (`latency_ms` is therefore a lower-bound estimate; see Consideration 12). If the protocol ever needs to evolve, the compatible path is to activate new Type values (only 0/1 exist today; all others are rejected as invalid, so they are safe to enable) or a new Magic on new ports, letting old and new implementations silently ignore unknown packets and fall back naturally
12. **Responses Can Be Forged**: Because the protocol has no request-response correlation (Consideration 11), any host on the LAN that knows the multicast address and ports can craft "response" packets without ever receiving a request, and clients will accept them as real devices (`custom` content is entirely attacker-chosen). This library only validates the magic number and CRC — no source authentication. Never treat discovered `custom` data as trusted input; use only in trusted networks (see Consideration 5)

## 📄 License

This project is licensed under the MIT License.

## 🤖 AI-Assisted Development

This project was developed with AI assistance, using Alibaba Cloud Tongyi Lingma for code generation, refactoring, and documentation writing.

## 🤝 Contributing

Issues and Pull Requests are welcome!

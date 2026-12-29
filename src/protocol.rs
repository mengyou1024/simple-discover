//! 线协议：报文头编解码与响应 payload 结构。
//!
//! 报文格式（小端）：Magic(4) + Type(1) + Length(4) + CRC32(4) + Payload(JSON)。
//! 响应 payload 为 `{"uuid": ..., "pid": ..., "custom": ...}` 包装结构，
//! 由 [`ResponsePayload`] 统一维护，服务端编码、客户端解析共用，避免字段定义漂移。
//!
//! ## 冻结约束与已知协议局限
//!
//! 本格式由金样测试字节级锁定，**不得修改现有字段的语义或编码**。
//! 若未来需要演进协议（修复下述局限），唯一的兼容路径是启用新的
//! Type 值（当前仅 0/1，其余值已按非法拒绝，可安全启用）或新 Magic
//! 配合新端口，由新旧实现对各自的格式静默忽略、自然回退。
//!
//! 已知局限（详见 README 注意事项）：
//! - CRC32 仅覆盖 Payload，不覆盖 13 字节头部：Type/Length 位翻转无法检出；
//! - 头部无版本字段，新旧实现无法协商；
//! - 请求无 payload、无事务 ID：响应无法与请求关联，
//!   局域网内任何主机都可伪造响应报文注入 `custom` 数据，仅在可信网络使用。

use serde_json::{Map, Value};

use crate::{DiscoverError, Result};

/// 协议魔数 "SDSC" (Simple Discover Service Code)
pub(crate) const PROTOCOL_MAGIC: u32 = 0x53445343;
/// 消息类型：请求
pub(crate) const MSG_TYPE_REQUEST: u8 = 0;
/// 消息类型：响应
pub(crate) const MSG_TYPE_RESPONSE: u8 = 1;
/// 协议头部长度：Magic(4) + Type(1) + Length(4) + CRC32(4) = 13 bytes
pub(crate) const PROTOCOL_HEADER_SIZE: usize = 13;
/// 协议缓冲区大小（接收缓冲区，兼容读取较大报文）
pub(crate) const PROTOCOL_BUFFER_SIZE: usize = 4096;
/// 单个响应报文最大长度：适配以太网 MTU 1500（1500 - 20 IP - 8 UDP），避免 IP 分片
pub(crate) const MAX_RESPONSE_SIZE: usize = 1472;

/// 计算 CRC32 校验码
fn calculate_crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

/// 编码请求消息（payload 为空）
pub(crate) fn encode_request() -> Vec<u8> {
    encode_message(MSG_TYPE_REQUEST, &[])
}

/// 编码响应消息，payload 为 JSON 值；None 表示空 payload
pub(crate) fn encode_response(payload: Option<&Value>) -> Result<Vec<u8>> {
    let payload = match payload {
        Some(data) => serde_json::to_vec(data).map_err(|e| {
            DiscoverError::Other(format!("Failed to serialize custom data: {}", e))
        })?,
        None => vec![],
    };
    Ok(encode_message(MSG_TYPE_RESPONSE, &payload))
}

/// 按协议头格式编码一条消息
fn encode_message(msg_type: u8, payload: &[u8]) -> Vec<u8> {
    let crc = calculate_crc32(payload);

    let mut buffer = Vec::with_capacity(PROTOCOL_HEADER_SIZE + payload.len());

    // Magic (4 bytes, little-endian)
    buffer.extend_from_slice(&PROTOCOL_MAGIC.to_le_bytes());
    // Type (1 byte): 0 = Request, 1 = Response
    buffer.push(msg_type);
    // Length (4 bytes, little-endian)
    buffer.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    // CRC32 (4 bytes, little-endian)
    buffer.extend_from_slice(&crc.to_le_bytes());
    // Payload
    buffer.extend_from_slice(payload);

    buffer
}

/// 廉价预检：仅做头部字段自洽校验（Magic、Type 与期望一致、Length 不超过
/// 实际到达字节数），不做 CRC32 与 JSON 解析。服务端在限速前调用并传入
/// `MSG_TYPE_REQUEST`，让明显无关的垃圾报文（含响应型报文）不消耗限速令牌
/// （完整的 CRC/JSON 解码仍放在限速之后，避免限速前 CPU 放大）。
///
/// 注意：Magic 与头部格式是公开信息，攻击者仍可构造"头部自洽、载荷损坏"的
/// 请求型报文消耗令牌桶——这是可信 LAN 前提下"限速前只做 O(1) 校验"的有意取舍；
/// 限速被耗尽时拒绝的是应答而非连接，无状态可被污染。
pub(crate) fn is_plausible_frame(buffer: &[u8], expected_type: u8) -> bool {
    if buffer.len() < PROTOCOL_HEADER_SIZE {
        return false;
    }
    if u32::from_le_bytes(buffer[0..4].try_into().unwrap()) != PROTOCOL_MAGIC {
        return false;
    }
    if buffer[4] != expected_type {
        return false;
    }
    let length = u32::from_le_bytes(buffer[5..9].try_into().unwrap()) as usize;
    length <= buffer.len() - PROTOCOL_HEADER_SIZE
}

/// 解码消息
/// # Returns
/// (msg_type, payload_json) - 消息类型和payload的JSON值
/// 如果payload为空，返回None
pub(crate) fn decode_message(buffer: &[u8]) -> Result<(u8, Option<Value>)> {
    if buffer.len() < PROTOCOL_HEADER_SIZE {
        return Err(DiscoverError::Other(format!(
            "Buffer too short: {} bytes, expected at least {}",
            buffer.len(),
            PROTOCOL_HEADER_SIZE
        )));
    }

    // Parse header
    let magic = u32::from_le_bytes(buffer[0..4].try_into().unwrap());
    if magic != PROTOCOL_MAGIC {
        return Err(DiscoverError::Other(format!(
            "Invalid magic: 0x{:08X}",
            magic
        )));
    }

    let msg_type = buffer[4];
    if msg_type != MSG_TYPE_REQUEST && msg_type != MSG_TYPE_RESPONSE {
        return Err(DiscoverError::Other(format!(
            "Unknown message type: {}",
            msg_type
        )));
    }

    let length = u32::from_le_bytes(buffer[5..9].try_into().unwrap()) as usize;
    let expected_crc = u32::from_le_bytes(buffer[9..13].try_into().unwrap());

    let available = buffer.len() - PROTOCOL_HEADER_SIZE;
    if length > available {
        return Err(DiscoverError::Other(format!(
            "Incomplete message: buffer has {} bytes, payload needs {} bytes",
            available, length
        )));
    }

    let payload = &buffer[PROTOCOL_HEADER_SIZE..PROTOCOL_HEADER_SIZE + length];

    // Verify CRC32
    let actual_crc = calculate_crc32(payload);
    if actual_crc != expected_crc {
        return Err(DiscoverError::Other(format!(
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
                .map_err(|e| DiscoverError::Other(format!("Failed to parse JSON: {}", e)))?,
        )
    };

    Ok((msg_type, json))
}

/// 响应 payload 结构：`{"uuid": ..., "pid": ..., "custom": ...}`。
/// 服务端用 [`ResponsePayload::to_value`] 编码，客户端用
/// [`ResponsePayload::from_value`] 解析，字段定义只维护这一处。
#[derive(Debug, Clone)]
pub(crate) struct ResponsePayload {
    /// 机器 UUID（获取失败时为 None，线上表现为 null；
    /// 服务端关闭身份广播时为一次性随机实例 ID）
    pub uuid: Option<String>,
    /// 进程 ID（服务端开启身份广播时为 Some；关闭广播的 opt-out 模式为 None）
    pub pid: Option<u32>,
    /// 用户自定义数据（未设置时为 None，线上表现为 null）
    pub custom: Option<Value>,
}

impl ResponsePayload {
    /// 服务端构建响应 payload（pid 始终存在）
    pub fn new(uuid: Option<String>, pid: u32, custom: Option<Value>) -> Self {
        Self {
            uuid,
            pid: Some(pid),
            custom,
        }
    }

    /// 构建线上 JSON 值。使用 `serde_json::Map`，键按字母序输出
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "uuid".to_string(),
            self.uuid.clone().map(Value::String).unwrap_or(Value::Null),
        );
        map.insert(
            "pid".to_string(),
            self.pid
                .map(|pid| Value::Number(pid.into()))
                .unwrap_or(Value::Null),
        );
        map.insert(
            "custom".to_string(),
            self.custom.clone().unwrap_or(Value::Null),
        );
        Value::Object(map)
    }

    /// 从收到的 JSON 宽松解析：字段类型不符时忽略该字段而非拒绝整包；
    /// payload 非对象时视为全部字段缺失
    pub fn from_value(json: Option<&Value>) -> Self {
        let mut payload = Self {
            uuid: None,
            pid: None,
            custom: None,
        };
        let Some(obj) = json.and_then(|v| v.as_object()) else {
            return payload;
        };

        if let Some(uuid) = obj.get("uuid").and_then(|v| v.as_str()) {
            payload.uuid = Some(uuid.to_string());
        }
        if let Some(pid) = obj
            .get("pid")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
        {
            payload.pid = Some(pid);
        }
        if let Some(custom) = obj.get("custom").filter(|v| !v.is_null()) {
            payload.custom = Some(custom.clone());
        }
        payload
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 金样字节：锁定请求报文的线上格式
    #[test]
    fn golden_request_bytes() {
        assert_eq!(
            encode_request(),
            vec![
                0x43, 0x53, 0x44, 0x53, // magic "SDSC" (LE)
                0x00, // type = request
                0x00, 0x00, 0x00, 0x00, // length = 0
                0x00, 0x00, 0x00, 0x00, // CRC32(empty) = 0
            ]
        );
    }

    /// 金样字节：锁定响应报文的线上格式（含 JSON 键序与 CRC32）
    #[test]
    fn golden_response_bytes() {
        // uuid/pid/custom 全默认值
        let payload = ResponsePayload::new(None, 12345, None);
        assert_eq!(
            encode_response(Some(&payload.to_value())).unwrap(),
            vec![
                0x43, 0x53, 0x44, 0x53, 0x01, 0x27, 0x00, 0x00, 0x00, 0xC8, 0xAD, 0x02, 0x79, 0x7B,
                0x22, 0x63, 0x75, 0x73, 0x74, 0x6F, 0x6D, 0x22, 0x3A, 0x6E, 0x75, 0x6C, 0x6C, 0x2C,
                0x22, 0x70, 0x69, 0x64, 0x22, 0x3A, 0x31, 0x32, 0x33, 0x34, 0x35, 0x2C, 0x22, 0x75,
                0x75, 0x69, 0x64, 0x22, 0x3A, 0x6E, 0x75, 0x6C, 0x6C, 0x7D,
            ]
        );

        // 带 uuid 与自定义数据
        let payload = ResponsePayload::new(Some("abc".to_string()), 7, Some(json!({"name": "x"})));
        assert_eq!(
            encode_response(Some(&payload.to_value())).unwrap(),
            vec![
                0x43, 0x53, 0x44, 0x53, 0x01, 0x2C, 0x00, 0x00, 0x00, 0xAE, 0x97, 0x82, 0x4D, 0x7B,
                0x22, 0x63, 0x75, 0x73, 0x74, 0x6F, 0x6D, 0x22, 0x3A, 0x7B, 0x22, 0x6E, 0x61, 0x6D,
                0x65, 0x22, 0x3A, 0x22, 0x78, 0x22, 0x7D, 0x2C, 0x22, 0x70, 0x69, 0x64, 0x22, 0x3A,
                0x37, 0x2C, 0x22, 0x75, 0x75, 0x69, 0x64, 0x22, 0x3A, 0x22, 0x61, 0x62, 0x63, 0x22,
                0x7D,
            ]
        );
    }

    #[test]
    fn encode_decode_roundtrip() {
        let payload = ResponsePayload::new(
            Some("uuid-1".to_string()),
            42,
            Some(json!({"service": "demo", "tags": ["a", "b"]})),
        );
        let buf = encode_response(Some(&payload.to_value())).unwrap();
        let (msg_type, json) = decode_message(&buf).unwrap();
        assert_eq!(msg_type, MSG_TYPE_RESPONSE);
        assert_eq!(json.unwrap(), payload.to_value());

        let (msg_type, json) = decode_message(&encode_request()).unwrap();
        assert_eq!(msg_type, MSG_TYPE_REQUEST);
        assert!(json.is_none());
    }

    #[test]
    fn header_plausibility_precheck() {
        assert!(is_plausible_frame(&encode_request(), MSG_TYPE_REQUEST));
        let payload = ResponsePayload::new(Some("u".to_string()), 1, Some(json!({"k": 1})));
        let response = encode_response(Some(&payload.to_value())).unwrap();
        assert!(is_plausible_frame(&response, MSG_TYPE_RESPONSE));

        // 服务端场景：响应型报文不应消耗限速令牌
        assert!(!is_plausible_frame(&response, MSG_TYPE_REQUEST));

        // 长度不足 / 魔数错误
        assert!(!is_plausible_frame(&[0u8; 3], MSG_TYPE_REQUEST));
        assert!(!is_plausible_frame(&[0xFF; 13], MSG_TYPE_REQUEST));

        // Type 与期望不符（不消耗限速令牌）
        let mut buf = encode_request();
        buf[4] = 99;
        assert!(!is_plausible_frame(&buf, MSG_TYPE_REQUEST));

        // Length 超过实际到达字节数
        let mut buf = encode_request();
        buf[5..9].copy_from_slice(&100u32.to_le_bytes());
        assert!(!is_plausible_frame(&buf, MSG_TYPE_REQUEST));

        // 头部自洽但 CRC 损坏：预检通过（完整校验留给限速之后的 decode_message）
        let mut buf = encode_response(Some(&payload.to_value())).unwrap();
        let last = buf.len() - 1;
        buf[last] ^= 0xFF;
        assert!(is_plausible_frame(&buf, MSG_TYPE_RESPONSE));
        assert!(decode_message(&buf).is_err());
    }

    #[test]
    fn decode_rejects_invalid_message_type() {
        let mut buf = encode_request();
        buf[4] = 99;
        assert!(decode_message(&buf).is_err());
    }

    #[test]
    fn decode_rejects_oversized_length() {
        let mut buf = vec![0u8; PROTOCOL_HEADER_SIZE];
        buf[0..4].copy_from_slice(&PROTOCOL_MAGIC.to_le_bytes());
        buf[4] = MSG_TYPE_RESPONSE;
        buf[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_message(&buf).is_err());
    }

    #[test]
    fn decode_rejects_short_buffer() {
        assert!(decode_message(&[0u8; PROTOCOL_HEADER_SIZE - 1]).is_err());
    }

    #[test]
    fn decode_rejects_corrupted_payload() {
        let payload = ResponsePayload::new(None, 1, Some(json!("data")));
        let mut buf = encode_response(Some(&payload.to_value())).unwrap();
        let last = buf.len() - 1;
        buf[last] ^= 0xFF;
        assert!(decode_message(&buf).is_err());
    }

    #[test]
    fn payload_from_value_is_lenient() {
        // 字段类型不符时忽略该字段，不拒绝整包
        let json = json!({"uuid": 123, "pid": "not-a-number", "custom": null});
        let payload = ResponsePayload::from_value(Some(&json));
        assert!(payload.uuid.is_none());
        assert!(payload.pid.is_none());
        assert!(payload.custom.is_none());

        // 非对象 payload 视为全部缺失
        let payload = ResponsePayload::from_value(Some(&json!("str")));
        assert!(payload.uuid.is_none() && payload.pid.is_none() && payload.custom.is_none());

        // 正常解析
        let json = json!({"uuid": "u", "pid": 9, "custom": {"k": "v"}});
        let payload = ResponsePayload::from_value(Some(&json));
        assert_eq!(payload.uuid.as_deref(), Some("u"));
        assert_eq!(payload.pid, Some(9));
        assert_eq!(payload.custom.unwrap(), json!({"k": "v"}));
    }
}

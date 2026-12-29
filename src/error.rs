use std::fmt;
use std::io;

/// 自定义错误类型
#[derive(Debug)]
#[non_exhaustive]
pub enum DiscoverError {
    /// IO 错误
    Io(io::Error),
    /// 没有可用端口
    NoAvailablePort,
    /// 没有可用的网络接口
    NoAvailableInterface,
    /// 配置无效
    InvalidConfig(String),
    /// 其他错误（含协议编解码等内部错误）
    Other(String),
}

impl fmt::Display for DiscoverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiscoverError::Io(err) => write!(f, "{}", err),
            DiscoverError::NoAvailablePort => write!(f, "No available port"),
            DiscoverError::NoAvailableInterface => write!(f, "No available network interface"),
            DiscoverError::InvalidConfig(msg) => write!(f, "Invalid config: {}", msg),
            DiscoverError::Other(msg) => write!(f, "Error: {}", msg),
        }
    }
}

impl std::error::Error for DiscoverError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DiscoverError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for DiscoverError {
    fn from(err: io::Error) -> Self {
        DiscoverError::Io(err)
    }
}

/// 结果类型别名
pub type Result<T> = std::result::Result<T, DiscoverError>;

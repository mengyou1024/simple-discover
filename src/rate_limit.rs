//! 服务端请求限速：令牌桶实现，支持按来源 IP 与全局两个维度。

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// 限速状态定期清理间隔
const RATE_LIMIT_CLEANUP_INTERVAL: Duration = Duration::from_secs(10);
/// 来源 IP 桶闲置多久后清理
const RATE_LIMIT_SOURCE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 最多跟踪的来源 IP 数量，防止伪造源地址导致内存无限增长；
/// 表满时驱逐任意单个来源（而非清空全表）
const MAX_TRACKED_SOURCES: usize = 10_000;

/// 令牌桶
struct TokenBucket {
    tokens: f64,
    capacity: f64,
    rate: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(rate: u32, now: Instant) -> Self {
        let capacity = rate as f64;
        Self {
            tokens: capacity,
            capacity,
            rate: capacity,
            last_refill: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.rate).min(self.capacity);
            self.last_refill = now;
        }
    }

    fn available(&self) -> bool {
        self.tokens >= 1.0
    }

    fn consume(&mut self) {
        self.tokens = (self.tokens - 1.0).max(0.0);
    }
}

/// 服务端请求限速器：同时支持按来源 IP 限速和全局限速
pub(crate) struct RateLimiter {
    per_source_rate: u32,
    global: Option<TokenBucket>,
    sources: HashMap<IpAddr, TokenBucket>,
    last_cleanup: Instant,
}

impl RateLimiter {
    pub(crate) fn new(per_source_rate: u32, global_rate: u32, now: Instant) -> Self {
        let global = if global_rate > 0 {
            Some(TokenBucket::new(global_rate, now))
        } else {
            None
        };
        Self {
            per_source_rate,
            global,
            sources: HashMap::new(),
            last_cleanup: now,
        }
    }

    pub(crate) fn allow(&mut self, src: IpAddr, now: Instant) -> bool {
        if self.per_source_rate == 0 && self.global.is_none() {
            return true;
        }

        if now.saturating_duration_since(self.last_cleanup) >= RATE_LIMIT_CLEANUP_INTERVAL {
            self.sources.retain(|_, bucket| {
                now.saturating_duration_since(bucket.last_refill) < RATE_LIMIT_SOURCE_IDLE_TIMEOUT
            });
            self.last_cleanup = now;
        }

        let per_source_rate = self.per_source_rate;
        if per_source_rate > 0
            && !self.sources.contains_key(&src)
            && self.sources.len() >= MAX_TRACKED_SOURCES
        {
            // 表满时只驱逐一个来源而非清空全表：清空会重置所有来源的限速状态，
            // 伪造源洪泛可借此周期性绕过 per-source 限速
            if let Some(&victim) = self.sources.keys().next() {
                self.sources.remove(&victim);
            }
        }

        if let Some(global) = self.global.as_mut() {
            global.refill(now);
            if !global.available() {
                return false;
            }
        }

        if per_source_rate > 0 {
            let bucket = self
                .sources
                .entry(src)
                .or_insert_with(|| TokenBucket::new(per_source_rate, now));
            bucket.refill(now);
            if !bucket.available() {
                return false;
            }
        }

        if let Some(global) = self.global.as_mut() {
            global.consume();
        }
        if let Some(bucket) = self.sources.get_mut(&src) {
            bucket.consume();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn per_source() {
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
    fn global() {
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
    fn overflow_evicts_single_source_instead_of_resetting_all() {
        let start = Instant::now();
        let mut limiter = RateLimiter::new(1, 0, start);

        // 填满来源表：每个来源消耗掉唯一的令牌
        for i in 0..MAX_TRACKED_SOURCES {
            let ip = IpAddr::V4(Ipv4Addr::from(i as u32 + 1));
            assert!(limiter.allow(ip, start));
        }
        // 新来源触发驱逐，仍应被放行
        let newcomer = IpAddr::V4(Ipv4Addr::new(10, 99, 99, 99));
        assert!(limiter.allow(newcomer, start));

        // 绝大多数已有来源的限速状态必须保留（旧实现清空全表会全部重置）；
        // 驱逐只影响一个来源，抽查 1000 个中至少 900 个仍被限速
        let still_limited = (0..1000u32)
            .filter(|&i| !limiter.allow(IpAddr::V4(Ipv4Addr::from(i + 1)), start))
            .count();
        assert!(
            still_limited > 900,
            "eviction reset too many buckets: only {} still limited",
            still_limited
        );
    }

    #[test]
    fn disabled() {
        let start = Instant::now();
        let mut limiter = RateLimiter::new(0, 0, start);
        let source = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        for _ in 0..100 {
            assert!(limiter.allow(source, start));
        }
    }
}

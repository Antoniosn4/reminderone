//! Limitador de janela deslizante em memória (`server/middleware/rate_limit.py`).

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::clock::{system_clock, Clock};

#[derive(Debug, PartialEq, Eq)]
pub struct RateLimited {
    /// Segundos para o header `Retry-After` (no mínimo 1).
    pub retry_in: u64,
}

impl RateLimited {
    pub fn message(&self) -> String {
        format!("Muitas requisições. Tente novamente em {}s.", self.retry_in)
    }
}

pub struct SlidingWindowRateLimiter {
    limit: usize,
    window: f64,
    buckets: Mutex<HashMap<String, VecDeque<f64>>>,
    clock: Clock,
}

impl SlidingWindowRateLimiter {
    pub fn new(limit: usize, window_sec: u64) -> Self {
        Self::with_clock(limit, window_sec, system_clock())
    }

    pub fn with_clock(limit: usize, window_sec: u64, clock: Clock) -> Self {
        assert!(limit > 0 && window_sec > 0, "limit e window_sec devem ser positivos");
        Self { limit, window: window_sec as f64, buckets: Mutex::new(HashMap::new()), clock }
    }

    /// Recusa se o identificador já usou o limite na janela atual.
    pub fn check(&self, identifier: &str) -> Result<(), RateLimited> {
        let now = (self.clock)();
        let cutoff = now - self.window;
        let mut buckets = self.buckets.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let bucket = buckets.entry(identifier.to_string()).or_default();
        while bucket.front().is_some_and(|&oldest| oldest <= cutoff) {
            bucket.pop_front();
        }
        if bucket.len() >= self.limit {
            let oldest = *bucket.front().expect("bucket cheio não é vazio");
            // int() do Python trunca em direção a zero.
            let retry_in = (oldest + self.window - now).trunc().max(1.0) as u64;
            return Err(RateLimited { retry_in });
        }
        bucket.push_back(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    fn fake_clock() -> (Arc<AtomicU64>, Clock) {
        let now = Arc::new(AtomicU64::new(0));
        let reader = now.clone();
        (now, Arc::new(move || reader.load(Ordering::SeqCst) as f64))
    }

    #[test]
    fn aceita_ate_o_limite_e_recusa_alem() {
        let (_, clock) = fake_clock();
        let limiter = SlidingWindowRateLimiter::with_clock(2, 60, clock);
        assert!(limiter.check("a").is_ok());
        assert!(limiter.check("a").is_ok());
        assert_eq!(limiter.check("a"), Err(RateLimited { retry_in: 60 }));
    }

    #[test]
    fn libera_depois_da_janela() {
        let (now, clock) = fake_clock();
        let limiter = SlidingWindowRateLimiter::with_clock(1, 60, clock);
        limiter.check("a").unwrap();
        now.store(61, Ordering::SeqCst);
        limiter.check("a").unwrap();
    }

    #[test]
    fn identificadores_separados() {
        let (_, clock) = fake_clock();
        let limiter = SlidingWindowRateLimiter::with_clock(1, 60, clock);
        limiter.check("a").unwrap();
        limiter.check("b").unwrap();
    }

    #[test]
    fn retry_minimo_de_um_segundo() {
        let (now, clock) = fake_clock();
        let limiter = SlidingWindowRateLimiter::with_clock(1, 60, clock);
        limiter.check("a").unwrap();
        now.store(59, Ordering::SeqCst);
        assert_eq!(limiter.check("a"), Err(RateLimited { retry_in: 1 }));
    }

    #[test]
    #[should_panic]
    fn argumentos_invalidos() {
        SlidingWindowRateLimiter::new(0, 60);
    }
}

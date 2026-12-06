//! `time.monotonic()` do Python, em segundos.
//!
//! No Windows o Python usa `GetTickCount64()` (resolução de ~15,6 ms): os
//! limitadores de taxa e os prazos dos pedidos de entrada usam o mesmo relógio,
//! e o `createdAt` dos pedidos sai no mesmo formato (segundos desde o boot).

#[cfg(windows)]
pub fn monotonic() -> f64 {
    // SAFETY: função sem argumentos e sem efeitos colaterais.
    let ticks = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
    ticks as f64 * 1e-3
}

#[cfg(not(windows))]
pub fn monotonic() -> f64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Relógio injetável (os testes avançam o tempo à mão).
pub type Clock = std::sync::Arc<dyn Fn() -> f64 + Send + Sync>;

pub fn system_clock() -> Clock {
    std::sync::Arc::new(monotonic)
}

//! Ограничение скорости и очередь заданий.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Ограничитель скорости: не больше `limit` байт в секунду на всё задание (все потоки вместе).
/// Лимит можно менять на ходу; 0 — без ограничения.
#[derive(Default)]
pub struct Limiter {
    limit: AtomicU64,
    window: Mutex<Option<(Instant, u64)>>,
}

impl Limiter {
    pub fn new(limit: u64) -> Self {
        Self {
            limit: AtomicU64::new(limit),
            window: Mutex::new(None),
        }
    }

    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    pub fn set_limit(&self, bps: u64) {
        self.limit.store(bps, Ordering::Relaxed);
        *self.window.lock().unwrap() = None;
    }

    /// Учесть `n` байт; если идём быстрее лимита — подождать.
    /// Ждёт короткими шагами и выходит сразу, как только `stop` станет true.
    pub fn consume(&self, n: u64, stop: &AtomicBool) {
        let limit = self.limit();
        if limit == 0 {
            return;
        }
        let wait = {
            let mut w = self.window.lock().unwrap();
            let now = Instant::now();
            // Окно в 2 секунды: короткие паузы не дают «накопить» право на рывок.
            let (start, bytes) = match *w {
                Some((s, b)) if now.duration_since(s) < Duration::from_secs(2) => (s, b + n),
                _ => (now, n),
            };
            *w = Some((start, bytes));
            let should = Duration::from_secs_f64(bytes as f64 / limit as f64);
            should.saturating_sub(now.duration_since(start))
        };
        let until = Instant::now() + wait;
        while !stop.load(Ordering::Relaxed) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_millis(50)));
        }
    }
}

/// Очередь: тяжёлые задания (копирование, перемещение, удаление) идут по одному,
/// чтобы не грузить диск все сразу. Порядок в очереди — приоритет.
pub struct Scheduler {
    st: Mutex<SchedState>,
    cv: Condvar,
}

struct SchedState {
    waiting: Vec<u64>,
    paused: std::collections::HashSet<u64>,
    /// Идущие задания. Те, что на паузе, место в очереди не занимают.
    running: std::collections::HashSet<u64>,
    max_parallel: usize,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self {
            st: Mutex::new(SchedState {
                waiting: Vec::new(),
                paused: Default::default(),
                running: Default::default(),
                max_parallel: 1,
            }),
            cv: Condvar::new(),
        }
    }
}

impl Scheduler {
    pub fn enqueue(&self, id: u64) {
        self.st.lock().unwrap().waiting.push(id);
    }

    /// Ждёт своей очереди. `immediate` — сразу, вне очереди. Возвращает false, если задание отменили.
    /// Задания на паузе пропускают вперёд остальных.
    pub fn acquire(&self, id: u64, immediate: bool, cancel: &AtomicBool) -> bool {
        let mut st = self.st.lock().unwrap();
        loop {
            if cancel.load(Ordering::Relaxed) {
                st.waiting.retain(|&x| x != id);
                self.cv.notify_all();
                return false;
            }
            let next = st.waiting.iter().copied().find(|x| !st.paused.contains(x));
            let busy = st.running.iter().filter(|x| !st.paused.contains(x)).count();
            let my_turn = !st.paused.contains(&id) && (immediate || (busy < st.max_parallel && next == Some(id)));
            if my_turn {
                st.waiting.retain(|&x| x != id);
                st.running.insert(id);
                self.cv.notify_all();
                return true;
            }
            st = self.cv.wait_timeout(st, Duration::from_millis(150)).unwrap().0;
        }
    }

    /// Пауза задания в очереди: оно не начнётся, пока паузу не снимут.
    pub fn set_paused(&self, id: u64, paused: bool) {
        let mut st = self.st.lock().unwrap();
        if paused {
            st.paused.insert(id);
        } else {
            st.paused.remove(&id);
        }
        self.cv.notify_all();
    }

    pub fn release(&self, id: u64) {
        let mut st = self.st.lock().unwrap();
        st.running.remove(&id);
        st.paused.remove(&id);
        self.cv.notify_all();
    }

    /// Место в очереди (1 — следующее), если ждёт.
    pub fn position(&self, id: u64) -> Option<usize> {
        self.st
            .lock()
            .unwrap()
            .waiting
            .iter()
            .position(|&x| x == id)
            .map(|i| i + 1)
    }

    pub fn move_first(&self, id: u64) {
        let mut st = self.st.lock().unwrap();
        if let Some(i) = st.waiting.iter().position(|&x| x == id) {
            let v = st.waiting.remove(i);
            st.waiting.insert(0, v);
        }
        self.cv.notify_all();
    }

    pub fn move_up(&self, id: u64) {
        let mut st = self.st.lock().unwrap();
        if let Some(i) = st.waiting.iter().position(|&x| x == id) {
            if i > 0 {
                st.waiting.swap(i, i - 1);
            }
        }
        self.cv.notify_all();
    }

    pub fn set_max_parallel(&self, n: usize) {
        self.st.lock().unwrap().max_parallel = n.max(1);
        self.cv.notify_all();
    }

    pub fn max_parallel(&self) -> usize {
        self.st.lock().unwrap().max_parallel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn limiter_slows_down() {
        let l = Limiter::new(10_000_000); // 10 МБ/с
        let stop = AtomicBool::new(false);
        let t = Instant::now();
        for _ in 0..5 {
            l.consume(1_000_000, &stop);
        }
        // 5 МБ при 10 МБ/с — не меньше ~0,5 с.
        assert!(t.elapsed() >= Duration::from_millis(450), "{:?}", t.elapsed());
        l.set_limit(0);
        let t = Instant::now();
        l.consume(100_000_000, &stop);
        assert!(t.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn limiter_stops_on_cancel() {
        let l = Limiter::new(1000);
        let stop = AtomicBool::new(true);
        let t = Instant::now();
        l.consume(1_000_000, &stop);
        assert!(t.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn queue_runs_one_at_a_time_in_order() {
        let s = Arc::new(Scheduler::default());
        let order = Arc::new(Mutex::new(Vec::new()));
        let no = Arc::new(AtomicBool::new(false));
        for id in 1..=3 {
            s.enqueue(id);
        }
        s.move_first(3);
        let mut hs = Vec::new();
        for id in 1..=3u64 {
            let (s, order, no) = (s.clone(), order.clone(), no.clone());
            hs.push(std::thread::spawn(move || {
                assert!(s.acquire(id, false, &no));
                order.lock().unwrap().push(id);
                std::thread::sleep(Duration::from_millis(30));
                s.release(id);
            }));
        }
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(*order.lock().unwrap(), vec![3, 1, 2]);
    }

    #[test]
    fn paused_running_job_frees_its_slot() {
        let s = Scheduler::default();
        let no = AtomicBool::new(false);
        s.enqueue(1);
        s.enqueue(2);
        assert!(s.acquire(1, false, &no));
        s.set_paused(1, true);
        // Первое задание на паузе — второе не ждёт его.
        assert!(s.acquire(2, false, &no));
        s.release(2);
        s.release(1);
    }
}

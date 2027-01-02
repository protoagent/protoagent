# Async Programming in Rust (`crates/ui` & `crates/daemon` `server/` Edge)

> **Scope (`ARCH-02`):** In `protoagent`, `tokio` is permitted only in `crates/ui` and narrowly at
> the `crates/daemon` network/transport edge (`server/`, excluding `process`, `signal`, `fs`, and
> `full`).
> - `crates/sys`, `crates/protocol`, `crates/core`, and `crates/cli` are synchronous (zero `tokio`).
> - `crates/daemon` keeps blocking disk/git/SQLite/PTY work, `reaper` (`waitpid(-1)`), and
>   `signal-hook` off Tokio workers (`worker_pool.rs` and dedicated `std::thread` pools).
> - Never hold `std::sync` or `lock_order::Ranked` guards (nor `ScreenGuard`) across `.await`
>   (`await_holding_lock = "deny"`, `await_holding_invalid_type = "deny"`).
> - `./scripts/arch-check.sh` and Clippy enforce these rules.

## Basic Async/Await (`crates/ui`)

```rust
use tokio::time::{sleep, Duration};

async fn delayed_label(label: &str) -> String {
    sleep(Duration::from_millis(50)).await;
    label.to_string()
}

// Run blocking or CPU-bound work off Tokio worker threads and off the iced UI thread.
async fn read_file_bytes(path: std::path::PathBuf) -> anyhow::Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || std::fs::read(&path))
        .await
        .map_err(|e| anyhow::anyhow!("join blocking read task: {e}"))?
        .map_err(Into::into)
}
```

## Concurrent Execution

```rust
use tokio::time::{sleep, Duration};

async fn sequential() -> (u32, u32) {
    let a = step_one().await;
    let b = step_two().await; // waits for step_one
    (a, b)
}

async fn concurrent() -> (u32, u32) {
    tokio::join!(step_one(), step_two())
}

// Stops on the first Err.
async fn concurrent_fallible() -> anyhow::Result<(u32, u32)> {
    tokio::try_join!(fallible_one(), fallible_two())
}

async fn spawn_tasks() -> anyhow::Result<(u32, u32)> {
    let handle1 = tokio::spawn(step_one());
    let handle2 = tokio::spawn(step_two());

    let r1 = handle1.await.map_err(|e| anyhow::anyhow!("task 1 failed: {e}"))?;
    let r2 = handle2.await.map_err(|e| anyhow::anyhow!("task 2 failed: {e}"))?;
    Ok((r1, r2))
}

async fn step_one() -> u32 {
    sleep(Duration::from_millis(10)).await;
    1
}

async fn step_two() -> u32 {
    sleep(Duration::from_millis(10)).await;
    2
}

async fn fallible_one() -> anyhow::Result<u32> {
    Ok(step_one().await)
}

async fn fallible_two() -> anyhow::Result<u32> {
    Ok(step_two().await)
}
```

## Select, Timeouts, and Cancellation

```rust
use tokio::time::{sleep, Duration};

async fn with_timeout<T>(
    dur: Duration,
    fut: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        value = fut => Some(value),
        _ = sleep(dur) => None,
    }
}

async fn cancellable_loop(mut cancel_rx: tokio::sync::watch::Receiver<bool>) {
    loop {
        tokio::select! {
            _ = sleep(Duration::from_secs(1)) => {
                // Periodic UI task work
            }
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    break;
                }
            }
        }
    }
}
```

## Channels for Communication

```rust
use tokio::sync::{broadcast, mpsc, oneshot, watch};

// mpsc: bounded multiple-producer, single-consumer (avoid unbounded queues per ARCHITECTURE.md §3.2)
async fn mpsc_example() {
    let (tx, mut rx) = mpsc::channel(32);

    tokio::spawn(async move {
        let _ = tx.send("hello").await;
        let _ = tx.send("world").await;
    });

    while let Some(msg) = rx.recv().await {
        println!("{msg}");
    }
}

// oneshot: single value, one-time reply
async fn oneshot_example() -> anyhow::Result<&'static str> {
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let _ = tx.send("ready");
    });
    rx.await.map_err(|_| anyhow::anyhow!("sender dropped"))
}

// broadcast: multiple consumers (lagging receivers get RecvError::Lagged)
async fn broadcast_example() {
    let (tx, mut rx) = broadcast::channel(16);
    let _ = tx.send(1u32);
    if let Ok(v) = rx.recv().await {
        println!("{v}");
    }
}

// watch: latest value only
async fn watch_example() {
    let (tx, mut rx) = watch::channel("initial");
    let _ = tx.send("updated");
    if rx.changed().await.is_ok() {
        println!("{}", *rx.borrow());
    }
}
```

## Shared State: `std::sync` vs `tokio::sync`

- Prefer **`std::sync::Mutex` / `std::sync::RwLock`** (with `.lock().unwrap()`, per
  `ARCHITECTURE.md` §5.1) when the lock is **not** held across an `.await` point. It is faster
  and avoids unnecessary async overhead.
- Use **`tokio::sync::Mutex` / `tokio::sync::RwLock`** only when you must hold the guard across
  `.await`.

```rust
use std::sync::{Arc, Mutex};

// Short critical section, never held across `.await`: std::sync::Mutex + lock().unwrap().
async fn bump_sync(counter: Arc<Mutex<u64>>) -> u64 {
    let mut guard = counter.lock().unwrap();
    *guard += 1;
    *guard
}

// Held across `.await`: tokio::sync::Mutex.
async fn update_async(state: Arc<tokio::sync::Mutex<u64>>) -> u64 {
    let mut guard = state.lock().await;
    tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
    *guard += 1;
    *guard
}
```

## Async Methods in Traits (Native, Rust 1.89)

`protoagent` requires Rust 1.89+, where native `async fn` in traits (stabilized in Rust 1.75) is
available — no external async trait macro crate is needed for static dispatch.

```rust
trait AsyncFetcher {
    async fn fetch(&self, key: &str) -> anyhow::Result<Vec<u8>>;
}
```

If object safety (`&dyn Trait`) is required, prefer returning a boxed future explicitly or keeping
the boundary synchronous behind a worker thread (`crates/ui/src/termworker.rs` pattern).

## Pin and Manual Futures

```rust
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

struct DelayedValue {
    value: i32,
    delay: Pin<Box<tokio::time::Sleep>>,
}

impl Future for DelayedValue {
    type Output = i32;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.delay.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(self.value),
            Poll::Pending => Poll::Pending,
        }
    }
}
```

## Graceful Shutdown

```rust
use tokio::time::{sleep, Duration};

async fn background_worker(mut shutdown: tokio::sync::watch::Receiver<bool>) {
    loop {
        tokio::select! {
            _ = sleep(Duration::from_secs(1)) => {
                // Periodic work
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }
    }
}
```

## Error Handling in Async

```rust
use thiserror::Error;
use tokio::time::{timeout, Duration};

#[derive(Error, Debug)]
enum UiTaskError {
    #[error("operation timed out")]
    Timeout,
    #[error("task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
}

async fn run_with_timeout<T>(
    limit: Duration,
    fut: impl std::future::Future<Output = T>,
) -> Result<T, UiTaskError> {
    timeout(limit, fut).await.map_err(|_| UiTaskError::Timeout)
}
```

## Best Practices

- Keep `tokio` in `crates/ui` and the `crates/daemon` `server/` network edge only (without `process`/`signal`/`fs`/`full` in `daemon`, per `ARCH-02`); never introduce `tokio` in `sys`/`protocol`/`core`/`cli`
- Use `tokio::task::spawn_blocking` (or a dedicated worker thread) for CPU-bound or blocking work;
  never block Tokio worker threads or the iced UI thread
- Use `std::sync::Mutex` (with `.lock().unwrap()`) when the lock is not held across `.await`; use
  `tokio::sync` locks only when holding across `.await`
- Bound all channels (`mpsc::channel(cap)`) and task spawning (`ARCHITECTURE.md` §3.2)
- Handle `JoinHandle` results explicitly (tasks can panic or be cancelled)
- Use `tokio::select!` and `watch` channels for cancellation and graceful shutdown
- Wrap external I/O with explicit timeouts
- Prefer native `async fn` in traits (MSRV 1.89) over extra macro dependencies
- Test UI async logic with `#[tokio::test]`

# Error Handling in Rust

> **`protoagent` Rule (`ARCHITECTURE.md` §5.1, §5.3):**
> - Use **`thiserror`** when the caller matches error variants (`protocol`, daemon error codes).
> - Use **`anyhow::Result`** with `.context(...)` everywhere else (`core`, `cli`).
> - **`lock().unwrap()`** (and `RwLock`/`Condvar` waits) stay — a poisoned mutex is a bug and the
>   daemon is crash-only.
> - Any other `unwrap()` in non-test code must become `?`, a default value, or
>   `expect("why it cannot fail")`.

## `Result` and `Option` Basics

```rust
fn divide(a: f64, b: f64) -> Option<f64> {
    (b != 0.0).then_some(a / b)
}

fn find_user(id: u64) -> Option<&'static str> {
    (id == 1).then_some("Alice")
}

// Propagate with `?`
fn calculate(a: f64, b: f64, c: f64) -> Option<f64> {
    let x = divide(a, b)?;
    divide(x, c)
}
```

## Using `thiserror` (Structured Errors)

```rust
use thiserror::Error;

#[derive(Error, Debug)]
pub enum DataError {
    #[error("data not found: {0}")]
    NotFound(String),

    #[error("invalid id {id}: {reason}")]
    InvalidId { id: u64, reason: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("parse integer error: {0}")]
    ParseInt(#[from] std::num::ParseIntError),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

fn read_port(path: &std::path::Path) -> Result<u16, DataError> {
    let content = std::fs::read_to_string(path)?;
    let port: u16 = content.trim().parse()?;
    Ok(port)
}
```

## Using `anyhow` (Context-Rich Propagation)

```rust
use anyhow::{bail, ensure, Context, Result};

fn process_file(path: &std::path::Path) -> Result<String> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("read file {}", path.display()))?;

    ensure!(!content.is_empty(), "file {} is empty", path.display());

    if content.len() > 1_000_000 {
        bail!("file {} exceeds size limit", path.display());
    }

    Ok(content)
}
```

## `Option` and `Result` Combinators

```rust
fn option_examples() {
    let num: Option<i32> = Some(5);
    let _doubled = num.map(|n| n * 2);
    let _chained = num.filter(|&n| n > 0).map(|n| n + 1);
    let _fallback = None::<i32>.unwrap_or(42);
    let _lazy = None::<i32>.unwrap_or_else(|| 21 * 2);
}

fn result_examples(raw: &str) -> Result<i32, std::num::ParseIntError> {
    let parsed = raw.trim().parse::<i32>()?;
    Ok(parsed * 2)
}

fn expect_with_invariant() -> u16 {
    let raw = "8080";
    // Acceptable only when the invariant is provably guaranteed here.
    raw.parse().expect("hardcoded port literal is valid u16")
}
```

## Error Conversion (`From` / `ok_or`)

```rust
use std::io;
use std::num::ParseIntError;

#[derive(Debug)]
enum MyError {
    Io(io::Error),
    Parse(ParseIntError),
}

impl From<io::Error> for MyError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<ParseIntError> for MyError {
    fn from(err: ParseIntError) -> Self {
        Self::Parse(err)
    }
}

fn read_and_parse(path: &std::path::Path) -> Result<i32, MyError> {
    let content = std::fs::read_to_string(path)?;
    let number = content.trim().parse()?;
    Ok(number)
}
```

## Backtrace (Stable Since Rust 1.65)

```rust
use std::backtrace::Backtrace;

#[derive(Debug)]
struct DetailedError {
    message: String,
    backtrace: Backtrace,
}

impl DetailedError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            backtrace: Backtrace::capture(),
        }
    }
}
```

## Error Context Pattern

```rust
use std::error::Error;
use thiserror::Error;

#[derive(Error, Debug)]
#[error("{message}")]
struct ContextError {
    message: String,
    #[source]
    source: Option<Box<dyn Error + Send + Sync>>,
}

impl ContextError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }
}
```

## Best Practices

- Use `Result` for recoverable errors, `panic!` only for unrecoverable bugs
- Keep `lock().unwrap()` (and `RwLock`/`Condvar` waits) in `protoagent` (crash-only daemon)
- Avoid non-lock `unwrap()` in non-test code: use `?`, a default, or `expect("why it cannot fail")`
- Use `thiserror` when callers match variants; use `anyhow::Result` + `.with_context(...)` otherwise
- Avoid `String` and `Box<dyn Error>` as public error types in `protoagent` crates
- Use `Option::ok_or` / `ok_or_else` to convert `Option` to `Result`
- Use `ensure!` and `bail!` from `anyhow` for concise invariant checks
- Document error conditions on public functions returning `Result`
- Log errors at boundaries (server/CLI/UI edge), return them from library code

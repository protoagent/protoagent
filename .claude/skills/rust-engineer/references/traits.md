# Traits, Generics, and Type System

## Basic Trait Definition

```rust
trait Drawable {
    fn draw(&self);
}

trait Describable {
    fn describe(&self) -> String {
        String::from("No description available")
    }
}

struct Circle {
    radius: f64,
}

impl Drawable for Circle {
    fn draw(&self) {
        println!("Drawing circle with radius {}", self.radius);
    }
}

impl Describable for Circle {
    fn describe(&self) -> String {
        format!("A circle with radius {}", self.radius)
    }
}
```

## Associated Types

```rust
trait Container {
    type Item;

    fn add(&mut self, item: Self::Item);
    fn get(&self, index: usize) -> Option<&Self::Item>;
}

impl Container for Vec<i32> {
    type Item = i32;

    fn add(&mut self, item: i32) {
        self.push(item);
    }

    fn get(&self, index: usize) -> Option<&i32> {
        self.get(index)
    }
}
```

## Generic Traits and Bounds

```rust
fn print_info<T>(item: &T)
where
    T: std::fmt::Display + std::fmt::Debug,
{
    println!("Display: {item}");
    println!("Debug: {item:?}");
}

struct Pair<T: PartialOrd> {
    first: T,
    second: T,
}

impl<T: PartialOrd> Pair<T> {
    fn new(first: T, second: T) -> Self {
        Self { first, second }
    }

    fn larger(&self) -> &T {
        if self.first > self.second {
            &self.first
        } else {
            &self.second
        }
    }
}
```

## Trait Objects (Dynamic Dispatch)

```rust
fn static_dispatch<T: Drawable>(item: &T) {
    item.draw();
}

fn dynamic_dispatch(item: &dyn Drawable) {
    item.draw();
}

// Dyn-compatible traits take &self / &mut self and avoid generic methods or by-value `self`.
trait DynCompatible {
    fn method(&self);
}

trait NotDynCompatible {
    fn generic<T>(&self);
    fn by_value(self);
}
```

### `protoagent` Static Facade Pattern (`&'static dyn AgentBackend`)

In `crates/core/src/backend/`, per-agent implementations are zero-sized static values exposed
as `&'static dyn AgentBackend` with focused sub-traits (`CliAdapter`, `ConversationStore`,
`MoveBundle`, `TranscriptAdapter`, `HeadlessProtocol`, `HookAdapter`). This keeps dispatch simple,
allocation-free, and decoupled from agent-specific branches in `core`, `daemon`, and `ui`.

```rust
pub trait BackendInfo: Sync {
    fn name(&self) -> &'static str;
}

struct ExampleBackend;

impl BackendInfo for ExampleBackend {
    fn name(&self) -> &'static str {
        "example"
    }
}

pub fn lookup(id: &str) -> &'static dyn BackendInfo {
    static EXAMPLE: ExampleBackend = ExampleBackend;
    match id {
        "example" => &EXAMPLE,
        _ => &EXAMPLE,
    }
}
```

## Derive Macros

```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct User {
    id: u64,
    name: String,
}

// Frozen v1 formats (docs/PLAN.md §5): always add #[serde(default)] on newly added fields.
#[derive(Debug, Serialize, Deserialize)]
struct Config {
    host: String,
    #[serde(default = "default_port")]
    port: u16,
}

fn default_port() -> u16 {
    8080
}
```

## Extension Traits, Sealed Traits, and Supertraits

```rust
// UTF-8-safe truncation (never slice &self[..max_len] on arbitrary strings).
trait StringExt {
    fn truncate_to(&self, max_chars: usize) -> String;
}

impl StringExt for str {
    fn truncate_to(&self, max_chars: usize) -> String {
        let mut chars = self.chars();
        let head: String = chars.by_ref().take(max_chars).collect();
        if chars.next().is_some() {
            format!("{head}...")
        } else {
            head
        }
    }
}

// Sealed trait pattern
mod sealed {
    pub trait Sealed {}
}

pub trait MySealed: sealed::Sealed {
    fn method(&self);
}

// Supertraits
trait Printable {
    fn print(&self);
}

trait Loggable: Printable {
    fn log(&self) {
        self.print();
    }
}
```

## Associated Constants and GATs

```rust
trait Limits {
    const MAX_SIZE: usize;
}

trait LendingIterator {
    type Item<'a>
    where
        Self: 'a;

    fn next<'a>(&'a mut self) -> Option<Self::Item<'a>>;
}
```

## Conversion Traits (`From` / `Into` / `TryFrom`)

```rust
struct UserId(u64);

impl From<u64> for UserId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

impl TryFrom<i64> for UserId {
    type Error = &'static str;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        u64::try_from(value)
            .map(Self)
            .map_err(|_| "user id cannot be negative")
    }
}
```

## Best Practices

- Prefer associated types when there is one clear type per implementation
- Keep traits small and focused; compose via sub-traits (see `crates/core/src/backend/`)
- Never slice `&str` by raw byte indices derived from character counts — iterate `.chars()` or
  check `is_char_boundary`
- Prefer static dispatch in hot paths; `&'static dyn` facades when unifying finite backends
- Always add `#[serde(default)]` when extending frozen v1 JSON/TOML structs
- Use `#[derive]` whenever standard semantics suffice

# Ownership, Borrowing, and Lifetimes

## Ownership Patterns

```rust
// Move semantics (ownership transfer)
fn take_ownership(s: String) {
    println!("{s}");
} // s dropped here

// Borrowing (prefer &str over &String)
fn borrow(s: &str) {
    println!("{s}");
} // s NOT dropped, caller still owns

// Mutable borrowing
fn borrow_mut(s: &mut String) {
    s.push_str(" world");
}

fn demo() {
    let s = String::from("hello");
    borrow(&s); // Deref coercion: &String -> &str
    let mut s2 = s; // Move: s is no longer valid
    borrow_mut(&mut s2);
    take_ownership(s2);
}
```

## Lifetime Annotations

```rust
// Explicit lifetime: returned reference lives as long as both inputs
fn longest<'a>(x: &'a str, y: &'a str) -> &'a str {
    if x.len() > y.len() { x } else { y }
}

// Multiple lifetimes
fn first_word<'a, 'b>(s: &'a str, _other: &'b str) -> &'a str {
    s.split_whitespace().next().unwrap_or("")
}

// Lifetime in structs
struct Excerpt<'a> {
    part: &'a str,
}

impl<'a> Excerpt<'a> {
    fn announce_and_return(&self, announcement: &str) -> &'a str {
        println!("Attention: {announcement}");
        self.part
    }
}

const GREETING: &'static str = "Hello, world!";
```

## Smart Pointers

```rust
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

// Box: heap allocation, single owner
let b = Box::new(5);

// Rc: reference counting (single-threaded)
let rc1 = Rc::new(vec![1, 2, 3]);
let rc2 = Rc::clone(&rc1);
assert_eq!(Rc::strong_count(&rc1), 2);
drop((b, rc2));

// Arc: atomic reference counting (thread-safe)
let arc1 = Arc::new(vec![1, 2, 3]);
let arc2 = Arc::clone(&arc1);
std::thread::spawn(move || {
    println!("{arc2:?}");
});

// RefCell: interior mutability (runtime borrow checking)
let data = RefCell::new(5);
*data.borrow_mut() += 1;

// Combining Arc + Mutex (lock().unwrap() stays in protoagent: crash-only)
let counter = Arc::new(Mutex::new(0));
let counter_clone = Arc::clone(&counter);
std::thread::spawn(move || {
    let mut num = counter_clone.lock().unwrap();
    *num += 1;
});
```

## Interior Mutability

```rust
use std::cell::{Cell, RefCell};

// Cell: Copy types only
let c = Cell::new(5);
c.set(10);
let _val = c.get();

// RefCell: runtime borrow checking (single-threaded)
struct MockLogger {
    messages: RefCell<Vec<String>>,
}

impl MockLogger {
    fn new() -> Self {
        Self {
            messages: RefCell::new(Vec::new()),
        }
    }

    fn log(&self, msg: &str) {
        self.messages.borrow_mut().push(msg.to_string());
    }

    fn get_messages(&self) -> Vec<String> {
        self.messages.borrow().clone()
    }
}
```

## `Pin` and Self-Referential Types

```rust
use std::marker::PhantomPinned;
use std::pin::Pin;

struct SelfReferential {
    data: String,
    pointer: *const String,
    _pin: PhantomPinned,
}

impl SelfReferential {
    fn new(data: String) -> Pin<Box<Self>> {
        let mut boxed = Box::pin(Self {
            data,
            pointer: std::ptr::null(),
            _pin: PhantomPinned,
        });

        let ptr = &boxed.data as *const String;
        // SAFETY: `boxed` is pinned on the heap and contains `PhantomPinned`, so `data`
        // will not be moved before `Self` is dropped. We only update `pointer` to point
        // at `self.data`, keeping the struct pinned.
        unsafe {
            let mut_ref = Pin::as_mut(&mut boxed);
            Pin::get_unchecked_mut(mut_ref).pointer = ptr;
        }

        boxed
    }
}
```

> Always write a `// SAFETY:` comment (enforced by `[workspace.lints.clippy]
> undocumented_unsafe_blocks = "deny"` and `missing_safety_doc = "deny"`). Prefer safe `std` /
> `nix` APIs whenever available.

## `Cow` (Clone on Write)

```rust
use std::borrow::Cow;

fn process_text(input: &str) -> Cow<'_, str> {
    if input.contains("bad") {
        Cow::Owned(input.replace("bad", "good"))
    } else {
        Cow::Borrowed(input)
    }
}

let _borrowed = process_text("hello world");
let _owned = process_text("bad word");
```

## `Drop` Trait and RAII

```rust
struct FileGuard {
    name: String,
}

impl FileGuard {
    fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        println!("Opening {name}");
        Self { name }
    }
}

impl Drop for FileGuard {
    fn drop(&mut self) {
        println!("Closing {}", self.name);
    }
}
```

## Builder Pattern with Ownership

```rust
struct Config {
    host: String,
    port: u16,
}

impl Config {
    fn builder() -> ConfigBuilder {
        ConfigBuilder::default()
    }
}

#[derive(Default)]
struct ConfigBuilder {
    host: Option<String>,
    port: Option<u16>,
}

impl ConfigBuilder {
    fn host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }

    fn port(mut self, port: u16) -> Self {
        self.port = Some(port);
        self
    }

    fn build(self) -> Result<Config, &'static str> {
        Ok(Config {
            host: self.host.ok_or("host required")?,
            port: self.port.unwrap_or(8080),
        })
    }
}

let _config = Config::builder()
    .host("localhost")
    .port(3000)
    .build();
```

## Best Practices

- Prefer borrowing (`&T`, `&str`, `&[T]`) over owned types (`String`, `Vec<T>`) or `&String`/`&Vec<T>`
- Clone only when ownership is genuinely needed (profile first)
- Use `Cow<'_, T>` for conditional cloning with explicit elided lifetime `'_`
- Document non-trivial lifetime relationships and lock ordering
- Keep `lock().unwrap()` for poisoned-mutex fail-fast semantics in `protoagent`
- Implement `Drop` for RAII guards (busy flags, temp files, lock cleanup)
- Use `PhantomData` to constrain variance and `// SAFETY:` for every `unsafe` block

# Rust Code Review Guide

> Rust code review guide. The compiler catches memory-safety problems; the reviewer must focus on what the compiler cannot detect: business logic, API design, performance, cancellation safety and maintainability.

## Contents

- [Ownership and Borrowing](#ownership-and-borrowing)
- [Unsafe Code Review](#unsafe-code-review-most-critical)
- [Async Code](#async-code)
- [Cancellation Safety](#cancellation-safety)
- [spawn vs await](#spawn-vs-await)
- [Error Handling](#error-handling)
- [Performance](#performance)
- [Trait Design](#trait-design)
- [Review Checklist](#rust-review-checklist)

---

## Ownership and Borrowing

### Avoid unnecessary clone()

```rust
// ❌ clone() is "Rust's duct tape", used to get around the borrow checker
fn bad_process(data: &Data) -> Result<()> {
    let owned = data.clone();  // why is a clone needed?
    expensive_operation(owned)
}

// ✅ Ask during review: is the clone necessary? Can a borrow be used?
fn good_process(data: &Data) -> Result<()> {
    expensive_operation(data)  // pass a reference
}

// ✅ If a clone really is needed, add a comment explaining why
fn justified_clone(data: &Data) -> Result<()> {
    // Clone needed: data will be moved to spawned task
    let owned = data.clone();
    tokio::spawn(async move {
        process(owned).await
    });
    Ok(())
}
```

### Using Arc<Mutex<T>>

```rust
// ❌ Arc<Mutex<T>> can hide unnecessary shared state
struct BadService {
    cache: Arc<Mutex<HashMap<String, Data>>>,  // does it really need to be shared?
}

// ✅ Consider whether sharing is needed, or whether the design can avoid it
struct GoodService {
    cache: HashMap<String, Data>,  // single owner
}

// ✅ If concurrent access really is needed, consider a better data structure
use dashmap::DashMap;

struct ConcurrentService {
    cache: DashMap<String, Data>,  // finer-grained locking
}
```

### The Cow (copy-on-write) pattern

```rust
use std::borrow::Cow;

// ❌ Always allocates a new string
fn bad_process_name(name: &str) -> String {
    if name.is_empty() {
        "Unknown".to_string()  // allocates
    } else {
        name.to_string()  // unnecessary allocation
    }
}

// ✅ Use Cow to avoid unnecessary allocation
fn good_process_name(name: &str) -> Cow<'_, str> {
    if name.is_empty() {
        Cow::Borrowed("Unknown")  // static string, no allocation
    } else {
        Cow::Borrowed(name)  // borrow the original data
    }
}

// ✅ Allocate only when modification is needed
fn normalize_name(name: &str) -> Cow<'_, str> {
    if name.chars().any(|c| c.is_uppercase()) {
        Cow::Owned(name.to_lowercase())  // modified, so allocate
    } else {
        Cow::Borrowed(name)  // unchanged, so borrow
    }
}
```

---

## Unsafe Code Review (Most Critical!)

### Basic requirements

```rust
// ❌ unsafe without safety documentation is a red flag
unsafe fn bad_transmute<T, U>(t: T) -> U {
    std::mem::transmute(t)
}

// ✅ Every unsafe must explain: why is it safe? Which invariants hold?
/// Transmutes `T` to `U`.
///
/// # Safety
///
/// - `T` and `U` must have the same size and alignment
/// - `T` must be a valid bit pattern for `U`
/// - The caller ensures no references to `t` exist after this call
unsafe fn documented_transmute<T, U>(t: T) -> U {
    // SAFETY: Caller guarantees size/alignment match and bit validity
    std::mem::transmute(t)
}
```

### Comments on unsafe blocks

```rust
// ❌ An unsafe block with no explanation
fn bad_get_unchecked(slice: &[u8], index: usize) -> u8 {
    unsafe { *slice.get_unchecked(index) }
}

// ✅ Every unsafe block must have a SAFETY comment
fn good_get_unchecked(slice: &[u8], index: usize) -> u8 {
    debug_assert!(index < slice.len(), "index out of bounds");
    // SAFETY: We verified index < slice.len() via debug_assert.
    // In release builds, callers must ensure valid index.
    unsafe { *slice.get_unchecked(index) }
}

// ✅ Wrap unsafe in a safe API
pub fn checked_get(slice: &[u8], index: usize) -> Option<u8> {
    if index < slice.len() {
        // SAFETY: bounds check performed above
        Some(unsafe { *slice.get_unchecked(index) })
    } else {
        None
    }
}
```

### Common unsafe patterns

```rust
// ✅ FFI boundary
extern "C" {
    fn external_function(ptr: *const u8, len: usize) -> i32;
}

pub fn safe_wrapper(data: &[u8]) -> Result<i32, Error> {
    // SAFETY: data.as_ptr() is valid for data.len() bytes,
    // and external_function only reads from the buffer.
    let result = unsafe {
        external_function(data.as_ptr(), data.len())
    };
    if result < 0 {
        Err(Error::from_code(result))
    } else {
        Ok(result)
    }
}

// ✅ unsafe on a performance-critical path
pub fn fast_copy(src: &[u8], dst: &mut [u8]) {
    assert_eq!(src.len(), dst.len(), "slices must be equal length");
    // SAFETY: src and dst are valid slices of equal length,
    // and dst is mutable so no aliasing.
    unsafe {
        std::ptr::copy_nonoverlapping(
            src.as_ptr(),
            dst.as_mut_ptr(),
            src.len()
        );
    }
}
```

---

## Async Code

> 📖 For general concurrency patterns and cross-language examples, see the [async & concurrency cross-language guide](cross-cutting/async-concurrency-patterns.md)

### Avoid blocking operations

```rust
// ❌ Blocking inside an async context starves other tasks
async fn bad_async() {
    let data = std::fs::read_to_string("file.txt").unwrap();  // blocks!
    std::thread::sleep(Duration::from_secs(1));  // blocks!
}

// ✅ Use async APIs
async fn good_async() -> Result<String> {
    let data = tokio::fs::read_to_string("file.txt").await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    Ok(data)
}

// ✅ If a blocking operation is unavoidable, use spawn_blocking
async fn with_blocking() -> Result<Data> {
    let result = tokio::task::spawn_blocking(|| {
        // blocking work is safe here
        expensive_cpu_computation()
    }).await?;
    Ok(result)
}
```

### Mutex and .await

```rust
// ❌ Holding a std::sync::Mutex across .await can deadlock
async fn bad_lock(mutex: &std::sync::Mutex<Data>) {
    let guard = mutex.lock().unwrap();
    async_operation().await;  // waiting while holding the lock!
    process(&guard);
}

// ✅ Option 1: keep the lock scope minimal
async fn good_lock_scoped(mutex: &std::sync::Mutex<Data>) {
    let data = {
        let guard = mutex.lock().unwrap();
        guard.clone()  // release the lock immediately
    };
    async_operation().await;
    process(&data);
}

// ✅ Option 2: use tokio::sync::Mutex (can be held across await)
async fn good_lock_tokio(mutex: &tokio::sync::Mutex<Data>) {
    let guard = mutex.lock().await;
    async_operation().await;  // OK: the tokio Mutex is designed to be held across await
    process(&guard);
}

// 💡 How to choose:
// - std::sync::Mutex: low contention, short critical sections, not held across await
// - tokio::sync::Mutex: must be held across await, high contention
```

### Async trait methods

```rust
// ❌ Pitfalls of async trait methods (older versions)
#[async_trait]
trait BadRepository {
    async fn find(&self, id: i64) -> Option<Entity>;  // implicit Box
}

// ✅ Rust 1.75+: native async trait methods
trait Repository {
    async fn find(&self, id: i64) -> Option<Entity>;

    // return a concrete Future type to avoid an allocation
    fn find_many(&self, ids: &[i64]) -> impl Future<Output = Vec<Entity>> + Send;
}

// ✅ When dyn is required
trait DynRepository: Send + Sync {
    fn find(&self, id: i64) -> Pin<Box<dyn Future<Output = Option<Entity>> + Send + '_>>;
}
```

---

## Cancellation Safety

### What cancellation safety means

```rust
// When a Future is dropped at an .await point, what state is it in?
// A cancellation-safe Future can be cancelled safely at any await point
// A cancellation-unsafe Future may lose data or leave inconsistent state when cancelled

// ❌ Cancellation-unsafe example
async fn cancel_unsafe(conn: &mut Connection) -> Result<()> {
    let data = receive_data().await;  // if cancelled here...
    conn.send_ack().await;  // ...the ack is never sent and data may be lost
    Ok(())
}

// ✅ Cancellation-safe version
async fn cancel_safe(conn: &mut Connection) -> Result<()> {
    // use a transaction or atomic operation to keep things consistent
    let transaction = conn.begin_transaction().await?;
    let data = receive_data().await;
    transaction.commit_with_ack(data).await?;  // atomic operation
    Ok(())
}
```

### Cancellation safety in select!

```rust
use tokio::select;

// ❌ Using a cancellation-unsafe Future in select!
async fn bad_select(stream: &mut TcpStream) {
    let mut buffer = vec![0u8; 1024];
    loop {
        select! {
            // read_exact is not cancellation safe: if the timeout fires first,
            // the bytes already read into the buffer are dropped with the Future
            result = stream.read_exact(&mut buffer) => {
                result?;
                handle_data(&buffer);
            }
            _ = tokio::time::sleep(Duration::from_secs(5)) => {
                println!("Timeout");
            }
        }
    }
}

// ✅ Use a cancellation-safe API
async fn good_select(stream: &mut TcpStream) {
    let mut buffer = vec![0u8; 1024];
    loop {
        select! {
            // read is cancellation safe: unread data stays in the stream when cancelled
            // if a fixed-length read is really needed, run read_exact in a separate task
            // and select! on its JoinHandle here, so cancellation never loses bytes
            result = stream.read(&mut buffer) => {
                match result {
                    Ok(0) => break,  // EOF
                    Ok(n) => handle_data(&buffer[..n]),
                    Err(e) => return Err(e),
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(5)) => {
                println!("Timeout, retrying...");
            }
        }
    }
}

// ✅ Use tokio::pin! so the Future can be reused safely
async fn pinned_select() {
    let sleep = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(sleep);

    loop {
        select! {
            _ = &mut sleep => {
                println!("Timer elapsed");
                break;
            }
            data = receive_data() => {
                process(data).await;
                // the sleep keeps counting down and is not reset
            }
        }
    }
}
```

### Documenting cancellation safety

```rust
/// Reads a complete message from the stream.
///
/// # Cancel Safety
///
/// This method is **not** cancel safe. If cancelled while reading,
/// partial data may be lost and the stream state becomes undefined.
/// Use `read_message_cancel_safe` if cancellation is expected.
async fn read_message(stream: &mut TcpStream) -> Result<Message> {
    let len = stream.read_u32().await?;
    let mut buffer = vec![0u8; len as usize];
    stream.read_exact(&mut buffer).await?;
    Ok(Message::from_bytes(&buffer))
}

/// Reads a message with cancel safety.
///
/// # Cancel Safety
///
/// This method is cancel safe. If cancelled, any partial data
/// is preserved in the internal buffer for the next call.
async fn read_message_cancel_safe(reader: &mut BufferedReader) -> Result<Message> {
    reader.read_message_buffered().await
}
```

---

## spawn vs await

### When to use spawn

```rust
// ❌ Unnecessary spawn: adds overhead and loses structured concurrency
async fn bad_unnecessary_spawn() {
    let handle = tokio::spawn(async {
        simple_operation().await
    });
    handle.await.unwrap();  // why not await directly?
}

// ✅ Await simple operations directly
async fn good_direct_await() {
    simple_operation().await;
}

// ✅ spawn for genuinely parallel execution
async fn good_parallel_spawn() {
    let task1 = tokio::spawn(fetch_from_service_a());
    let task2 = tokio::spawn(fetch_from_service_b());

    // the two requests run in parallel
    let (result1, result2) = tokio::try_join!(task1, task2)?;
}

// ✅ spawn for background tasks (fire-and-forget)
async fn good_background_spawn() {
    // start a background task without waiting for it
    tokio::spawn(async {
        cleanup_old_sessions().await;
        log_metrics().await;
    });

    // carry on with other work
    handle_request().await;
}
```

### The 'static requirement of spawn

```rust
// ❌ A spawned Future must be 'static
async fn bad_spawn_borrow(data: &Data) {
    tokio::spawn(async {
        process(data).await;  // Error: `data` is not 'static
    });
}

// ✅ Option 1: clone the data
async fn good_spawn_clone(data: &Data) {
    let owned = data.clone();
    tokio::spawn(async move {
        process(&owned).await;
    });
}

// ✅ Option 2: share with Arc
async fn good_spawn_arc(data: Arc<Data>) {
    let data = Arc::clone(&data);
    tokio::spawn(async move {
        process(&data).await;
    });
}

// ✅ Option 3: scoped tasks (tokio-scoped or async-scoped)
async fn good_scoped_spawn(data: &Data) {
    // assuming the async-scoped crate
    async_scoped::scope(|s| async {
        s.spawn(async {
            process(data).await;  // borrowing is allowed
        });
    }).await;
}
```

### Handling JoinHandle errors

```rust
// ❌ Ignoring errors from spawn
async fn bad_ignore_spawn_error() {
    let handle = tokio::spawn(async {
        risky_operation().await
    });
    let _ = handle.await;  // panics and errors are ignored
}

// ✅ Handle the JoinHandle result properly
async fn good_handle_spawn_error() -> Result<()> {
    let handle = tokio::spawn(async {
        risky_operation().await
    });

    match handle.await {
        Ok(Ok(result)) => {
            // the task completed successfully
            process_result(result);
            Ok(())
        }
        Ok(Err(e)) => {
            // the task returned an error
            Err(e.into())
        }
        Err(join_err) => {
            // the task panicked or was cancelled
            if join_err.is_panic() {
                error!("Task panicked: {:?}", join_err);
            }
            Err(anyhow!("Task failed: {}", join_err))
        }
    }
}
```

### Structured concurrency vs spawn

```rust
// ✅ Prefer join! (structured concurrency)
async fn structured_concurrency() -> Result<(A, B, C)> {
    // all tasks live in the same scope
    // if any of them fails, the others are cancelled
    tokio::try_join!(
        fetch_a(),
        fetch_b(),
        fetch_c()
    )
}

// ✅ When using spawn, think about task lifetimes
struct TaskManager {
    handles: Vec<JoinHandle<()>>,
}

impl TaskManager {
    async fn shutdown(self) {
        // graceful shutdown: wait for all tasks to finish
        for handle in self.handles {
            if let Err(e) = handle.await {
                error!("Task failed during shutdown: {}", e);
            }
        }
    }

    async fn abort_all(self) {
        // forced shutdown: cancel all tasks
        for handle in self.handles {
            handle.abort();
        }
    }
}
```

---

## Error Handling

> 📖 For general principles and cross-language examples, see the [error handling cross-language guide](cross-cutting/error-handling-principles.md)

### Error types for libraries vs applications

```rust
// ❌ Library code using anyhow: callers cannot match on the error
pub fn parse_config(s: &str) -> anyhow::Result<Config> { ... }

// ✅ thiserror for libraries, anyhow for applications
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid syntax at line {line}: {message}")]
    Syntax { line: usize, message: String },
    #[error("missing required field: {0}")]
    MissingField(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub fn parse_config(s: &str) -> Result<Config, ConfigError> { ... }
```

### Preserve error context

```rust
// ❌ Swallowing the error context
fn bad_error() -> Result<()> {
    operation().map_err(|_| anyhow!("failed"))?;  // the original error is lost
    Ok(())
}

// ✅ Use context to keep the error chain
fn good_error() -> Result<()> {
    operation().context("failed to perform operation")?;
    Ok(())
}

// ✅ Use with_context for lazy evaluation
fn good_error_lazy() -> Result<()> {
    operation()
        .with_context(|| format!("failed to process file: {}", filename))?;
    Ok(())
}
```

### Designing error types

```rust
// ✅ Use #[source] to keep the error chain
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("database error")]
    Database(#[source] sqlx::Error),

    #[error("network error: {message}")]
    Network {
        message: String,
        #[source]
        source: reqwest::Error,
    },

    #[error("validation failed: {0}")]
    Validation(String),
}

// ✅ Implement From for common conversions
impl From<sqlx::Error> for ServiceError {
    fn from(err: sqlx::Error) -> Self {
        ServiceError::Database(err)
    }
}
```

---

## Performance

### Avoid unnecessary collect()

```rust
// ❌ Unnecessary collect: an intermediate allocation
fn bad_sum(items: &[i32]) -> i32 {
    items.iter()
        .filter(|x| **x > 0)
        .collect::<Vec<_>>()  // not needed!
        .iter()
        .sum()
}

// ✅ Lazy iteration
fn good_sum(items: &[i32]) -> i32 {
    items.iter().filter(|x| **x > 0).copied().sum()
}
```

### String concatenation

```rust
// ❌ Concatenating strings in a loop reallocates repeatedly
fn bad_concat(items: &[&str]) -> String {
    let mut s = String::new();
    for item in items {
        s = s + item;  // reallocates every time!
    }
    s
}

// ✅ Preallocate or use join
fn good_concat(items: &[&str]) -> String {
    items.join("")
}

// ✅ Preallocate with with_capacity
fn good_concat_capacity(items: &[&str]) -> String {
    let total_len: usize = items.iter().map(|s| s.len()).sum();
    let mut result = String::with_capacity(total_len);
    for item in items {
        result.push_str(item);
    }
    result
}

// ✅ Use the write! macro
use std::fmt::Write;

fn good_concat_write(items: &[&str]) -> String {
    let mut result = String::new();
    for item in items {
        write!(result, "{}", item).unwrap();
    }
    result
}
```

### Avoid unnecessary allocations

```rust
// ❌ Unnecessary Vec allocation
fn bad_check_any(items: &[Item]) -> bool {
    let filtered: Vec<_> = items.iter()
        .filter(|i| i.is_valid())
        .collect();
    !filtered.is_empty()
}

// ✅ Use iterator methods
fn good_check_any(items: &[Item]) -> bool {
    items.iter().any(|i| i.is_valid())
}

// ❌ String::from for a static string
fn bad_static() -> String {
    String::from("error message")  // allocates at runtime
}

// ✅ Return &'static str
fn good_static() -> &'static str {
    "error message"  // no allocation
}
```

---

## Trait Design

### Avoid over-abstraction

```rust
// ❌ Over-abstraction: this is not Java, not everything needs an interface
trait Processor { fn process(&self); }
trait Handler { fn handle(&self); }
trait Manager { fn manage(&self); }  // too many traits

// ✅ Create a trait only when polymorphism is needed
// concrete types are usually simpler and faster
struct DataProcessor {
    config: Config,
}

impl DataProcessor {
    fn process(&self, data: &Data) -> Result<Output> {
        // implement directly
    }
}
```

### Trait objects vs generics

```rust
// ❌ Unnecessary trait object (dynamic dispatch)
fn bad_process(handler: &dyn Handler) {
    handler.handle();  // vtable call
}

// ✅ Use generics (static dispatch, can be inlined)
fn good_process<H: Handler>(handler: &H) {
    handler.handle();  // may be inlined
}

// ✅ Trait objects fit heterogeneous collections
fn store_handlers(handlers: Vec<Box<dyn Handler>>) {
    // handlers of different types must be stored together
}

// ✅ Use impl Trait as a return type
fn create_handler() -> impl Handler {
    ConcreteHandler::new()
}
```

---

## Rust Review Checklist

### Problems the compiler cannot catch

**Business logic correctness**
- [ ] Edge cases handled correctly
- [ ] State machine transitions complete
- [ ] Race conditions under concurrency

**API design**
- [ ] Public API is hard to misuse
- [ ] Type signatures express intent clearly
- [ ] Error types have the right granularity

### Ownership and borrowing

- [ ] clone() is intentional and the reason is documented
- [ ] Does Arc<Mutex<T>> really need shared state?
- [ ] RefCell use is justified
- [ ] Lifetimes are not overly complex
- [ ] Cow considered to avoid unnecessary allocation

### Unsafe code (most important)

- [ ] Every unsafe block has a SAFETY comment
- [ ] unsafe fn has a # Safety doc section
- [ ] Explains why it is safe, not just what it does
- [ ] Lists the invariants that must be upheld
- [ ] The unsafe boundary is as small as possible
- [ ] A safe alternative has been considered

### Async / concurrency

- [ ] No blocking inside async (std::fs, thread::sleep)
- [ ] No std::sync lock held across .await
- [ ] Spawned tasks satisfy 'static
- [ ] Locks are acquired in a consistent order
- [ ] Channel buffer sizes are reasonable

### Cancellation safety

- [ ] Futures in select! are cancellation safe
- [ ] Cancellation safety of async functions is documented
- [ ] Cancellation cannot cause data loss or inconsistent state
- [ ] tokio::pin! used correctly for Futures that are reused

### spawn vs await

- [ ] spawn is used only where parallelism is really needed
- [ ] Simple operations are awaited directly, not spawned
- [ ] JoinHandle results from spawn are handled
- [ ] Task lifetimes and shutdown strategy are considered
- [ ] join!/try_join! preferred for structured concurrency

### Error handling

- [ ] Libraries: structured errors defined with thiserror
- [ ] Applications: anyhow + context
- [ ] No unwrap/expect in production code
- [ ] Error messages help debugging
- [ ] must_use return values are handled
- [ ] #[source] used to keep the error chain

### Performance

- [ ] No unnecessary collect()
- [ ] Large data passed by reference
- [ ] Strings built with with_capacity or write!
- [ ] impl Trait vs Box<dyn Trait> chosen sensibly
- [ ] No allocations on hot paths
- [ ] Cow considered to reduce cloning

### Code quality

- [ ] cargo clippy with zero warnings
- [ ] cargo fmt applied
- [ ] Doc comments complete
- [ ] Tests cover edge cases
- [ ] Public API has documentation examples

# Error Handling Principles: Cross-Language Guide

> This document covers the core principles of error handling, common anti-patterns, error hierarchy design and logging best practices. Each principle comes with cross-language code examples.

## Contents

- [Core Principles](#core-principles)
- [Anti-Patterns](#anti-patterns)
- [Designing Error Hierarchies](#designing-error-hierarchies)
- [Logging Best Practices](#logging-best-practices)
- [Cross-Language Code Examples](#cross-language-code-examples)
- [Review Checklist](#review-checklist)

---

## Core Principles

### Principle 1: Never swallow errors

Every error must be handled: propagated upward, logged, or converted into a more meaningful error. **Never** ignore it silently.

```
// pseudocode
result = risky_operation()
if error:
    // must do one of the following:
    //   1. return error to caller (propagate)
    //   2. log + return fallback (degrade)
    //   3. panic/crash (when unrecoverable)
```

### Principle 2: Add context

Error messages should include **what operation failed** and the **key parameters**, so the person debugging can locate the problem without reading the call chain.

```
// ❌ No context
"failed"

// ✅ With context
"failed to process order #12345: payment gateway timeout after 30s"
```

### Principle 3: Use specific types

Use error types to distinguish failure causes, so callers can handle each failure precisely.

```
// ❌ Generic error
throw new Error("something went wrong")

// ✅ Specific type
throw new OrderNotFoundError(orderId)
throw new PaymentTimeoutException(gatewayName, timeoutMs)
```

### Principle 4: Fail fast

Validate preconditions before the operation starts and fail early. This avoids inconsistent state from discovering an error halfway through.

```
// ❌ Invalid argument discovered halfway through
def process(data, config):
    result = expensive_computation(data)  # 5 seconds already spent
    if not config.valid:
        raise ValueError("invalid config")  # those 5 seconds were wasted

// ✅ Validate first
def process(data, config):
    if not config.valid:
        raise ValueError("invalid config")
    result = expensive_computation(data)
```

### Principle 5: Handle an error only once

Do not handle the same error at every level (log and return and wrap). Pick one and let the caller decide what to do.

```
// ❌ Both log and return (handled twice)
if err:
    log.error("failed: %s", err)
    return err

// ✅ Only wrap and return; let the top level handle it
if err:
    return wrap_error("operation failed", err)
```

---

## Anti-Patterns

### Anti-pattern 1: Empty catch blocks

```python
# ❌ Python: a bare except swallows every exception (including KeyboardInterrupt)
try:
    result = risky()
except:
    pass

# ❌ Java: an empty catch swallows the exception
try {
    result = risky();
} catch (Exception e) {
    // does nothing
}

# ❌ Go: ignoring the error
result, _ := risky()

# ❌ Rust: unwrap() in production code
let result = risky().unwrap();  // panic on error
```

### Anti-pattern 2: Catching too broadly

```python
# ❌ Catching every exception makes failure types indistinguishable
try:
    result = risky()
except Exception as e:
    logger.error(f"failed: {e}")

# ✅ Catch specific exceptions
try:
    result = risky()
except ConnectionError as e:
    logger.warning(f"network issue, retrying: {e}")
    result = retry(risky)
except ValueError as e:
    logger.error(f"bad input: {e}")
    raise
```

### Anti-pattern 3: Losing the original exception

```python
# ❌ The original exception's stack and message are lost
try:
    result = external_api.call()
except APIError as e:
    raise RuntimeError("API failed")  # the cause is lost

# ✅ Keep the exception chain
try:
    result = external_api.call()
except APIError as e:
    raise RuntimeError("API failed") from e
```

```java
// ❌ Original exception lost
catch (IOException e) {
    throw new ServiceException("IO failed");
}

// ✅ Keep the cause
catch (IOException e) {
    throw new ServiceException("IO failed", e);
}
```

### Anti-pattern 4: Exceptions as control flow

```python
# ❌ Exceptions used for normal control flow (slow and unclear)
try:
    user = users[name]
except KeyError:
    user = create_default_user(name)

# ✅ Check explicitly
user = users.get(name) or create_default_user(name)
```

```go
// ❌ Go: panic used for control flow
func getUser(id int) User {
    if id <= 0 {
        panic("invalid id")
    }
}

// ✅ Go: return an error
func getUser(id int) (User, error) {
    if id <= 0 {
        return User{}, fmt.Errorf("invalid user id: %d", id)
    }
}
```

### Anti-pattern 5: Ignoring return values

```csharp
// ❌ Ignoring the returned bool/Result
dict.TryGetValue("key", out var value);
// value may be a default, yet the code continues as if it succeeded

// ✅ Check the return value
if (!dict.TryGetValue("key", out var value))
{
    throw new KeyNotFoundException("key not found");
}
```

---

## Designing Error Hierarchies

### A three-layer error architecture

```
┌───────────────────────────────────────────────────────────────────┐
│ Application Errors (application level)                            │
│   - AppError / ServiceError                                       │
│   - Caught by a global handler, returns a user-friendly response  │
├───────────────────────────────────────────────────────────────────┤
│ Module Errors (module level)                                      │
│   - PaymentError, AuthError, ValidationError                      │
│   - Each business module defines its own error types              │
├───────────────────────────────────────────────────────────────────┤
│ Infrastructure Errors (infrastructure level)                      │
│   - IOError, NetworkError, DatabaseError                          │
│   - Low-level errors from the OS, network and database            │
└───────────────────────────────────────────────────────────────────┘
```

### Design rules

1. **Module errors derive from an application-level base class**, so they can be caught globally
2. **Infrastructure errors are converted to module errors at the module boundary** and never exposed upward
3. **Every error type carries enough context** for debugging (ID, timestamp, operation name)

### Example hierarchy (Python)

```python
class AppError(Exception):
    """Base application exception"""
    pass

class PaymentError(AppError):
    """Payment module error"""
    def __init__(self, order_id: str, reason: str):
        self.order_id = order_id
        super().__init__(f"payment failed for order {order_id}: {reason}")

class PaymentGatewayTimeout(PaymentError):
    """Payment gateway timeout"""
    def __init__(self, order_id: str, gateway: str, timeout_ms: int):
        self.gateway = gateway
        self.timeout_ms = timeout_ms
        super().__init__(order_id, f"gateway {gateway} timed out after {timeout_ms}ms")
```

### Example hierarchy (Java)

```java
public class AppException extends RuntimeException {
    private final String errorCode;
    public AppException(String errorCode, String message, Throwable cause) {
        super(message, cause);
        this.errorCode = errorCode;
    }
}

public class OrderNotFoundException extends AppException {
    public OrderNotFoundException(Long orderId) {
        super("ORDER_NOT_FOUND", "Order " + orderId + " not found", null);
    }
}
```

---

## Logging Best Practices

### Choosing a log level

| Level | When to use | Example |
|------|---------|------|
| **ERROR** | Failures that need human intervention | Payment failed, inconsistent data |
| **WARN** | Anomalies that recover automatically | Retry succeeded, degraded mode |
| **INFO** | Normal business events | Order created, user logged in |
| **DEBUG** | Debugging information | Function arguments, intermediate state |

### Log format

```
// ❌ No structured information
log.error("failed to process")

// ✅ Structured information + context
log.error("payment_failed", {
    "order_id": "12345",
    "gateway": "stripe",
    "error_code": "card_declined",
    "amount": 99.99,
    "duration_ms": 2340
})
```

### Log security

- **Never log sensitive information**: passwords, tokens, PII, full card numbers
- **Mask values**: `email: a***@example.com`
- **Prevent log injection**: escape user input so it cannot forge log lines

---

## Cross-Language Code Examples

### Python

```python
# ✅ Specific exception + context + exception chain
try:
    response = http_client.post(url, data=payload)
    response.raise_for_status()
except requests.ConnectionError as e:
    raise PaymentGatewayError(f"cannot reach {gateway_name}") from e
except requests.HTTPError as e:
    if response.status_code == 429:
        raise RateLimitError(f"rate limited by {gateway_name}") from e
    raise PaymentGatewayError(f"HTTP {response.status_code} from {gateway_name}") from e
```

### Java

```java
// ✅ Specific exception + context + cause chain
try {
    var response = httpClient.send(request, BodyHandlers.ofString());
    if (response.statusCode() == 404) {
        throw new OrderNotFoundException(orderId);
    }
} catch (IOException e) {
    throw new PaymentGatewayException(
        "gateway unreachable: " + gatewayUrl, e);
}
```

### Go

```go
// ✅ Error wrapping + context + %w keeps the chain
result, err := client.Do(req)
if err != nil {
    return fmt.Errorf("payment gateway %s request failed: %w", gatewayName, err)
}
defer result.Body.Close()

if result.StatusCode == http.StatusNotFound {
    return fmt.Errorf("order %d not found: %w", orderID, ErrNotFound)
}
```

### Rust

```rust
// ✅ Error types defined with thiserror + context
#[derive(Debug, thiserror::Error)]
enum PaymentError {
    #[error("gateway {gateway} unreachable")]
    GatewayUnreachable {
        gateway: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("order {order_id} not found")]
    OrderNotFound { order_id: u64 },
}

async fn process_payment(gateway: &str, order_id: u64) -> Result<(), PaymentError> {
    let response = client.post(url)
        .send()
        .await
        .map_err(|e| PaymentError::GatewayUnreachable {
            gateway: gateway.into(),
            source: e,
        })?;
    Ok(())
}
```

### C#

```csharp
// ✅ Specific exception + context
try
{
    var response = await httpClient.PostAsync(url, content);
    response.EnsureSuccessStatusCode();
}
catch (HttpRequestException ex) when (ex.StatusCode == HttpStatusCode.NotFound)
{
    throw new OrderNotFoundException(orderId, ex);
}
catch (HttpRequestException ex)
{
    throw new PaymentGatewayException($"gateway unreachable: {url}", ex);
}
```

### Swift

```swift
// ✅ Error enum + context
enum PaymentError: Error {
    case gatewayUnreachable(name: String, underlying: Error)
    case orderNotFound(id: Int)
    case declined(reason: String)
}

func processPayment(orderId: Int) throws -> Receipt {
    guard orderId > 0 else {
        throw PaymentError.orderNotFound(id: orderId)
    }
    do {
        let response = try networkClient.post(url, body: payload)
        return try Receipt(from: response)
    } catch let error as NetworkError {
        throw PaymentError.gatewayUnreachable(name: gateway, underlying: error)
    }
}
```

### TypeScript

```typescript
// ✅ Custom error class + context
class PaymentError extends Error {
    constructor(
        message: string,
        public readonly orderId: string,
        public readonly gateway: string,
        public readonly cause?: Error,
    ) {
        super(message);
        this.name = 'PaymentError';
    }
}

async function processPayment(orderId: string): Promise<Receipt> {
    try {
        const response = await fetch(url, { method: 'POST', body: payload });
        if (!response.ok) {
            throw new PaymentError(
                `gateway returned ${response.status}`,
                orderId,
                gatewayName,
            );
        }
        return await response.json();
    } catch (err) {
        if (err instanceof TypeError) {
            throw new PaymentError('gateway unreachable', orderId, gatewayName, err);
        }
        throw err;
    }
}
```

---

## Review Checklist

### Core checks
- [ ] No empty catch blocks or silently ignored errors
- [ ] Error messages include the operation and key parameters
- [ ] Specific error types used (not a generic Error/Exception)
- [ ] Exception chain kept (from / cause / %w)
- [ ] Preconditions validated before the operation starts (fail fast)

### Architecture
- [ ] A clear error hierarchy is defined (application/module/infrastructure)
- [ ] A global handler catches unhandled errors
- [ ] API boundaries convert internal errors to appropriate HTTP status codes

### Logging
- [ ] Error logs include structured context
- [ ] No sensitive information logged (passwords, tokens, PII)
- [ ] Log levels used correctly (ERROR vs WARN vs INFO)

### Language-specific
- [ ] Go: errors never ignored, wrapped with `%w`
- [ ] Python: catch specific exceptions, keep the chain with `from`
- [ ] Java: exceptions have a cause, specific types used
- [ ] Rust: propagate with `?`, custom Error types
- [ ] C#: when filters, specific exception types
- [ ] Swift: do-catch, Result for deferred handling

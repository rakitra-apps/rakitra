# Universal Code Quality Anti-Patterns

> A language-agnostic guide to code quality anti-patterns, covering code reuse, leaky abstractions, parameter sprawl, nested conditionals, stringly-typed code, TOCTOU, no-op updates and other core topics. Applies to PR reviews in any language.

## Contents

- [Code Reuse Review](#code-reuse-review)
- [Parameter Sprawl](#parameter-sprawl)
- [Leaky Abstractions](#leaky-abstractions)
- [Stringly-Typed Code](#stringly-typed-code)
- [Nested Conditional Expressions](#nested-conditional-expressions)
- [Copy-Paste Variants](#copy-paste-variants)
- [No-Op Updates](#no-op-updates)
- [TOCTOU Race Conditions](#toctou-race-conditions)
- [Overly Broad Operations](#overly-broad-operations)
- [Redundant State](#redundant-state)
- [Universal Quality Checklist](#universal-quality-checklist)

---

## Code Reuse Review

Before accepting new code, search the existing codebase for reusable utilities.

### Search for existing utilities

```python
# ❌ New path-joining logic, although the project already has PathBuilder
def get_config_path(name):
    base = os.environ.get("APP_ROOT", ".")
    return os.path.join(base, "config", name + ".json")

# ✅ Use the existing PathBuilder
def get_config_path(name):
    return PathBuilder.config(f"{name}.json")
```

```javascript
// ❌ Hand-written debounce, although the project already has lodash or utils/debounce.ts
function debounce(fn, ms) {
  let timer;
  return (...args) => {
    clearTimeout(timer);
    timer = setTimeout(() => fn(...args), ms);
  };
}

// ✅ Use the existing utility
import { debounce } from "@/utils/debounce";
```

**What to check:**
- Does a new function duplicate the name or behaviour of an existing utility?
- Can inline logic be replaced with a call to an existing module?
- Check neighbouring files and shared/utils directories

---

## Parameter Sprawl

### Function parameters keep growing

```python
# ❌ One more parameter for every new requirement
def create_user(name, email, role, team, active, avatar_url, timezone):
    ...

# ✅ Use a config object / dataclass
@dataclass
class CreateUserParams:
    name: str
    email: str
    role: Role = Role.MEMBER
    team: str | None = None
    active: bool = True
    avatar_url: str | None = None
    timezone: str = "UTC"

def create_user(params: CreateUserParams) -> User:
    ...
```

```typescript
// ❌ 6+ positional parameters
function renderWidget(
  title: string, width: number, height: number,
  theme: string, collapsible: boolean, icon: string
) { ... }

// ✅ Options object pattern
interface WidgetOptions {
  title: string;
  width?: number;
  height?: number;
  theme?: "light" | "dark";
  collapsible?: boolean;
  icon?: string;
}
function renderWidget(options: WidgetOptions) { ... }
```

**What to check:**
- Does the function have ≥ 4 parameters? Consider an options object / dataclass
- Is the new parameter just a boolean flag? Consider an enum or the strategy pattern
- Are there mutually exclusive parameters such as `enable_x`, `disable_y`?

---

## Leaky Abstractions

### Exposing internal implementation details

```python
# ❌ Returning an internal ORM object forces callers to know SQLAlchemy
def get_users():
    return session.query(User).filter(User.active == True).all()

# ✅ Return a domain object and hide the persistence layer
def get_active_users() -> list[UserDTO]:
    rows = user_repo.find_active()
    return [UserDTO.from_row(r) for r in rows]
```

```typescript
// ❌ Component receives the raw API response structure
<UserCard user={apiResponse.data.results[0]} />

// ✅ Component receives a domain type; an adapter does the mapping
interface UserSummary {
  displayName: string;
  avatarUrl: string;
}
<UserCard user={adaptUser(apiResponse)} />
```

**What to check:**
- Does the return type leak the underlying implementation (ORM, HTTP client, file format)?
- Does a component/function depend on an external system's data structures?
- Does it break an existing abstraction boundary?

---

## Stringly-Typed Code

### Raw strings instead of constants/enums

```python
# ❌ Magic strings scattered everywhere
if status == "active":
    ...
if role == "admin":
    ...

# ✅ Use an enum
class Status(StrEnum):
    ACTIVE = "active"
    SUSPENDED = "suspended"
    ARCHIVED = "archived"

if user.status == Status.ACTIVE:
    ...
```

```typescript
// ❌ Raw string event names: typos are not reported
emitter.emit("userCreated", data);
emitter.on("usercreated", handler); // bug: typo

// ✅ Constants or a branded type
const Events = {
  USER_CREATED: "userCreated",
  USER_SUSPENDED: "userSuspended",
} as const;
emitter.emit(Events.USER_CREATED, data);
```

**What to check:**
- Are strings used instead of an existing enum/union type?
- Are event names, action types and status values scattered across files?
- Are string comparisons case-sensitive without validation?

---

## Nested Conditional Expressions

### Ternary chains and nested if/else

```python
# ❌ Ternary chains are hard to read
label = (
    "Admin" if role == "admin" else
    "Manager" if role == "manager" else
    "Viewer" if role == "viewer" else
    "Unknown"
)

# ✅ Lookup table or match
ROLE_LABELS = {
    "admin": "Admin",
    "manager": "Manager",
    "viewer": "Viewer",
}
label = ROLE_LABELS.get(role, "Unknown")
```

```typescript
// ❌ Nested ternaries
const bg = isHovered
  ? isSelected ? "blue" : "gray"
  : isSelected ? "navy" : "white";

// ✅ Lookup table (lookup map)
const bgMap: Record<string, string> = {
  "true-true": "blue",
  "true-false": "gray",
  "false-true": "navy",
  "false-false": "white",
};
const bg = bgMap[`${isHovered}-${isSelected}`];
```

```python
# ❌ if nested 3+ levels deep
def process(order):
    if order is not None:
        if order.items:
            for item in order.items:
                if item.price > 0:
                    ...

# ✅ Early return + guard clauses
def process(order):
    if not order or not order.items:
        return
    for item in order.items:
        if item.price <= 0:
            continue
        ...
```

**What to check:**
- Are ternaries nested ≥ 2 levels?
- Are if/else blocks nested ≥ 3 levels?
- Can a lookup table, early return or match replace them?

---

## Copy-Paste Variants

### Nearly duplicate code blocks

```python
# ❌ Two almost identical functions that differ only in field names
def format_user(user):
    return f"{user.first_name} {user.last_name} ({user.email})"

def format_employee(emp):
    return f"{emp.first_name} {emp.last_name} ({emp.work_email})"

# ✅ One shared abstraction
def format_person(first: str, last: str, email: str) -> str:
    return f"{first} {last} ({email})"
```

```typescript
// ❌ Copy-pasted handler with only the URL changed
async function deletePost(id: string) {
  await fetch(`/api/posts/${id}`, { method: "DELETE" });
  router.push("/posts");
}
async function deleteComment(id: string) {
  await fetch(`/api/comments/${id}`, { method: "DELETE" });
  router.push("/comments");
}

// ✅ Parameterise it
async function deleteResource(resource: string, id: string) {
  await fetch(`/api/${resource}/${id}`, { method: "DELETE" });
  router.push(`/${resource}`);
}
```

**What to check:**
- Are there ≥ 2 code blocks that differ only in variable names/URLs/strings?
- Can a parameterised shared function be extracted?
- Can a template method or strategy remove the variants?

---

## No-Op Updates

### State updates triggered unconditionally

```typescript
// ❌ Every poll triggers an update, even when the data has not changed
useEffect(() => {
  const interval = setInterval(() => {
    fetch("/api/status").then(r => r.json()).then(setStatus);
  }, 5000);
  return () => clearInterval(interval);
}, []);

// ✅ Update only when the value changes
useEffect(() => {
  const interval = setInterval(() => {
    fetch("/api/status")
      .then(r => r.json())
      .then(data => {
        setStatus(prev => isEqual(prev, data) ? prev : data);
      });
  }, 5000);
  return () => clearInterval(interval);
}, []);
```

```python
# ❌ Every loop iteration writes to the DB, even when the value has not changed
for item in items:
    item.status = compute_status(item)
    session.commit()

# ✅ Write only on change
for item in items:
    new_status = compute_status(item)
    if item.status != new_status:
        item.status = new_status
        session.commit()
```

**What to check:**
- Do polling / interval / event handlers update unconditionally?
- Do wrapper functions respect same-reference returns?
- Do DB writes check that something actually changed?

---

## TOCTOU Race Conditions

### Time-of-Check-to-Time-of-Use

```python
# ❌ Check then act: the file may be deleted/created in between
if os.path.exists(path):
    with open(path) as f:
        data = f.read()

# ✅ Act directly + handle the exception
try:
    with open(path) as f:
        data = f.read()
except FileNotFoundError:
    data = None
```

```python
# ❌ Check balance → debit is two steps and not atomic
if account.balance >= amount:
    account.balance -= amount

# ✅ Atomic operation or a lock
with account.lock:
    if account.balance < amount:
        raise InsufficientFundsError()
    account.balance -= amount
```

```typescript
// ❌ Check-then-act is unsafe in async code
if (!fileExists(path)) {
  await writeFile(path, content);
}

// ✅ Act directly + catch
try {
  await writeFile(path, content, { flag: "wx" });
} catch (e) {
  if (e.code === "EEXIST") { /* handle */ }
  else throw e;
}
```

**What to check:**
- Can an `if exists → operate` pattern be replaced with `try operate → catch`?
- Are multi-step state changes inside a transaction/lock?
- In async code, is there an await between the check and the act?

---

## Overly Broad Operations

### Reading too much data

```python
# ❌ Reading the whole file to take the first line
content = Path("log.txt").read_text()
first_line = content.split("\n")[0]

# ✅ Read only the first line without loading the whole file
with open("log.txt") as f:
    first_line = f.readline()
```

```typescript
// ❌ Loading all items and then filtering
const allItems = await db.query("SELECT * FROM orders");
const pending = allItems.filter(o => o.status === "pending");

// ✅ Filter in the database
const pending = await db.query(
  "SELECT * FROM orders WHERE status = ?", ["pending"]
);
```

```python
# ❌ Reading the whole list to find one record
users = list(User.objects.all())
user = next(u for u in users if u.id == user_id)

# ✅ Precise query
user = User.objects.get(id=user_id)
```

**What to check:**
- Is a whole collection/file read when only a small part is used?
- Can filtering be pushed down to the database/storage layer?
- Does the API call support pagination/limit parameters?

---

## Redundant State

### State that can be derived

```typescript
// ❌ Storing fullName as well as firstName + lastName
interface User {
  firstName: string;
  lastName: string;
  fullName: string;  // redundant
}

// ✅ fullName is a derived value
interface User {
  firstName: string;
  lastName: string;
}
const fullName = `${user.firstName} ${user.lastName}`;
```

```python
# ❌ A cached value can go stale when the source data changes
class Order:
    total: float
    item_count: int       # redundant if len(items) gives the same
    items: list[Item]

# ✅ Derive it or use a property
class Order:
    items: list[Item]

    @property
    def total(self) -> float:
        return sum(item.price for item in self.items)

    @property
    def item_count(self) -> int:
        return len(self.items)
```

**What to check:**
- Can a field be derived from other fields?
- Do cached values have an invalidation mechanism?
- Can an observer/effect be replaced with a direct call?

---

## Universal Quality Checklist

- [ ] **Reuse**: searched for an existing utility/helper instead of reinventing it?
- [ ] **Parameter count**: ≤ 3 function parameters? Otherwise an options object / dataclass?
- [ ] **Abstraction boundary**: return types do not expose implementation details (ORM, HTTP client, file format)?
- [ ] **Type safety**: no magic strings in place of an existing enum/constant/union type?
- [ ] **Conditional depth**: ternaries nested ≤ 1 level? if/else nested ≤ 2 levels?
- [ ] **DRY**: no copy-paste-with-variation (≥ 2 near-identical blocks)?
- [ ] **No-op guard**: polling / interval / event handlers have a change-detection guard?
- [ ] **TOCTOU**: `if exists → operate` replaced with `try operate → catch`?
- [ ] **Data precision**: no reading a whole collection/file just to take a subset?
- [ ] **Redundant state**: no stored fields that can be derived from other fields?

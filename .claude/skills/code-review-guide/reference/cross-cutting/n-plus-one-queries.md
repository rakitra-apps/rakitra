# The N+1 Query Problem: Cross-Language Guide

> N+1 queries are the most common performance anti-pattern in ORMs and data access layers. This document covers the definition, detection, general solutions and cross-language code examples.

## Contents

- [Problem Definition](#problem-definition)
- [Performance Impact](#performance-impact)
- [Detection](#detection)
- [General Solutions](#general-solutions)
- [Language-Specific Implementations](#language-specific-implementations)
- [Review Checklist](#review-checklist)

---

## Problem Definition

An N+1 query means: **one query fetches N records, and then N additional queries are triggered in a loop** to fetch related data.

```
Request flow:
  1 query   → fetch N main records
  N queries → one related-data query per main record
  ─────────
  Total: 1 + N queries
```

### Why it hurts

| Problem | Impact |
|------|------|
| **Query count grows linearly** | 100 records = 101 SQL statements, 1000 = 1001 |
| **Network latency adds up** | Every query has a round trip (RTT); N round trips >> 1 batch query |
| **Connection pool exhaustion** | Many queries occupy database connections and slow the whole application |
| **Hard to spot in development** | Development data is small so N+1 is not obvious; performance collapses with production data volumes |

---

## Performance Impact

### Comparison: fetching 100 users and their orders

| Approach | SQL statements | Latency (assuming RTT=1ms) | When to use |
|------|----------|---------------------|---------|
| N+1 lazy loading | 101 | ~101ms | Very small data sets |
| Eager loading (JOIN) | 1 | ~1ms | One-to-many, moderate data |
| Eager loading (IN) | 2 | ~2ms | Many-to-many, large data sets |
| DataLoader / batch | 2 | ~2ms | GraphQL / complex graph queries |

### SQL count comparison

```sql
-- ❌ N+1: 1 + 100 = 101 queries
SELECT * FROM users;                          -- 1 query
SELECT * FROM orders WHERE user_id = 1;       -- query 2
SELECT * FROM orders WHERE user_id = 2;       -- query 3
...
SELECT * FROM orders WHERE user_id = 100;     -- query 101

-- ✅ Batch: 2 queries
SELECT * FROM users;
SELECT * FROM orders WHERE user_id IN (1,2,...,100);
```

---

## Detection

### 1. ORM SQL logging

Enable SQL logging and watch the query count in test or development environments:

```python
# Django
import logging
logging.getLogger('django.db.backends').setLevel(logging.DEBUG)

# SQLAlchemy
import logging
logging.getLogger('sqlalchemy.engine').setLevel(logging.INFO)
```

```java
// Spring Boot application.yml
spring:
  jpa:
    show-sql: true
    properties:
      hibernate.format_sql: true
```

```csharp
// EF Core
optionsBuilder.LogTo(Console.WriteLine, LogLevel.Information);
```

### 2. Query count assertions

Assert the number of SQL queries in tests:

```python
# Django: django-assert-num-queries
from django.test.utils import CaptureQueriesContext
from django.db import connection

with CaptureQueriesContext(connection) as ctx:
    list(User.objects.select_related("profile").all())
assert len(ctx) <= 2  # expect at most 2 queries
```

```java
// Hibernate: p6spy or datasource-proxy
// count SQL executions in tests
assertThat(sqlCount).isLessThanOrEqualTo(2);
```

### 3. APM / database monitoring tools

- **Django Debug Toolbar**: shows SQL count and timing live
- **p6spy** (Java): intercepts at the JDBC layer and records all SQL
- **MiniProfiler** (.NET): in-page SQL statistics
- **DataDog / New Relic**: slow-query alerts in production

---

## General Solutions

### Solution 1: Eager loading (JOIN)

One JOIN query fetches the main and related records. Suited to one-to-one and one-to-many.

### Solution 2: Batch fetching (IN clause)

Two queries: the main records + `WHERE id IN (...)` to fetch related records in bulk. Suited to many-to-many and large data sets.

### Solution 3: DataLoader pattern

For GraphQL or complex graph queries, collect all required IDs and merge them into a single batch query.

```
// DataLoader pseudocode
class DataLoader<K, V> {
    load(K key) → V         // register the need; do not query yet
    loadAll([K]) → [V]      // merge into one batch query
}
```

### Solution 4: Projection

Query only the fields you need to reduce data transfer:

```sql
-- ❌ Fetch all columns
SELECT * FROM users JOIN profiles ON ...

-- ✅ Project only the needed fields
SELECT u.name, p.avatar_url FROM users u JOIN profiles p ON ...
```

---

## Language-Specific Implementations

### Python / Django

> The upstream skill has a Django guide for this (not included in Rakitra's selection).

```python
# ForeignKey / OneToOne → select_related (SQL JOIN)
books = Book.objects.select_related("publisher")

# M2M / reverse FK → prefetch_related (2 queries + Python merge)
authors = Author.objects.prefetch_related("books")

# Nested prefetching
authors = Author.objects.prefetch_related("books__publisher")

# Fine-grained control with Prefetch objects
from django.db.models import Prefetch
authors = Author.objects.prefetch_related(
    Prefetch("books", queryset=Book.objects.filter(published=True), to_attr="published_books")
)
```

### Python / SQLAlchemy (FastAPI)

> The upstream skill has a FastAPI guide for this (not included in Rakitra's selection).

```python
from sqlalchemy.orm import selectinload

# selectinload: batch loading with an IN clause (recommended for async)
stmt = select(Order).options(selectinload(Order.customer))

# joinedload: loading with a JOIN
stmt = select(Order).options(joinedload(Order.customer))
```

### Java / JPA (Spring Boot)

> The upstream skill has a Java guide for this (not included in Rakitra's selection).

```java
// ❌ FetchType.EAGER or lazy loading triggered inside a loop
@OneToMany(fetch = FetchType.EAGER)  // dangerous!

// ✅ JOIN FETCH
@Query("SELECT u FROM User u JOIN FETCH u.orders")
List<User> findAllWithOrders();

// ✅ @EntityGraph (declarative)
@EntityGraph(attributePaths = {"orders", "profile"})
List<User> findAll();

// ✅ @BatchSize (reduces N+1 to N/batchSize + 1)
@OneToMany
@BatchSize(size = 50)
private List<Order> orders;
```

### C# / EF Core

> The upstream skill has a C# guide for this (not included in Rakitra's selection).

```csharp
// ❌ N+1: foreach triggers lazy loading
foreach (var blog in await context.Blogs.ToListAsync())
    foreach (var post in blog.Posts)  // queries on every iteration!

// ✅ Include + ThenInclude
var blogs = await context.Blogs
    .Include(b => b.Posts)
    .ToListAsync();

// ✅ Projection (safest, avoids over-fetching)
var data = await context.Blogs
    .Select(b => new { b.Url, PostTitles = b.Posts.Select(p => p.Title) })
    .ToListAsync();
```

### PHP / Laravel / Doctrine

> The upstream skill has a PHP guide for this (not included in Rakitra's selection).

```php
// ❌ Query inside a loop
foreach ($orders as $order) {
    $customer = $customerRepo->find($order->customerId);
    render($order, $customer);
}

// ✅ Batch eager loading
$customerIds = array_unique(array_map(fn($o) => $o->customerId, $orders));
$customers = $customerRepo->findByIds($customerIds);

foreach ($orders as $order) {
    render($order, $customers[$order->customerId] ?? null);
}

// Laravel Eloquent: with()
$orders = Order::with('customer')->get();

// Doctrine: JOIN FETCH
$dql = 'SELECT o, c FROM Order o JOIN o.customer c';
```

### TypeScript / Prisma

```typescript
// ❌ N+1
const users = await prisma.user.findMany();
for (const user of users) {
    user.posts = await prisma.post.findMany({ where: { userId: user.id } });
}

// ✅ include (Prisma generates a JOIN or batch query automatically)
const users = await prisma.user.findMany({
    include: { posts: true },
});

// ✅ Nested include
const users = await prisma.user.findMany({
    include: {
        posts: {
            include: { comments: true },
        },
    },
});
```

---

## Review Checklist

### Detection
- [ ] SQL logging or query count monitoring enabled
- [ ] Tests assert the number of queries
- [ ] APM tool configured to alert on N+1

### Fixes
- [ ] ForeignKey / OneToOne relations use JOIN eager loading
- [ ] M2M / reverse relations use IN batch prefetching
- [ ] No database queries triggered inside loops
- [ ] Projection used to fetch only needed fields

### Architecture
- [ ] List APIs paginate to avoid loading too many records at once
- [ ] DataLoader used for GraphQL
- [ ] Caching (Redis) for frequently read related data

# Architecture Review Guide

> A guide to architecture and design review: assess whether the code's architecture is sound and its design appropriate.

## SOLID Principles Checklist

### S - Single Responsibility Principle (SRP)

**What to check:**
- Does this class/module have only one reason to change?
- Do all methods in the class serve the same purpose?
- Could you describe this class to a non-technical person in one sentence?

**Signals during code review:**
```
⚠️ Class name contains generic words such as "And", "Manager", "Handler", "Processor"
⚠️ A class longer than 200-300 lines
⚠️ A class with more than 5-7 public methods
⚠️ Different methods operate on completely different data
```

**Review questions:**
- "What is this class responsible for? Can it be split?"
- "If requirement X changes, which methods change? And if requirement Y changes?"

### O - Open/Closed Principle (OCP)

**What to check:**
- Does adding a feature require modifying existing code?
- Can new behaviour be added through extension (inheritance, composition)?
- Are there many if/else or switch statements handling different types?

**Signals during code review:**
```
⚠️ switch/if-else chains handling different types
⚠️ Adding a feature requires changing core classes
⚠️ Type checks (instanceof, typeof) scattered through the code
```

**Review questions:**
- "To add a new type X, which files must change?"
- "Will this switch statement keep growing as new types are added?"

### L - Liskov Substitution Principle (LSP)

**What to check:**
- Can a subclass fully replace its parent class?
- Does a subclass change the expected behaviour of the parent's methods?
- Does a subclass throw exceptions the parent does not declare?

**Signals during code review:**
```
⚠️ Explicit type casts
⚠️ Subclass methods throwing NotImplementedException
⚠️ Subclass methods with empty bodies or a bare return
⚠️ Code using the base class has to check the concrete type
```

**Review questions:**
- "If the parent is replaced by the subclass, does the calling code need to change?"
- "Does this method's behaviour in the subclass honour the parent's contract?"

### I - Interface Segregation Principle (ISP)

**What to check:**
- Is the interface small and focused?
- Are implementers forced to implement methods they do not need?
- Does a client depend on methods it does not use?

**Signals during code review:**
```
⚠️ Interfaces with more than 5-7 methods
⚠️ Implementations with empty methods or NotImplementedException
⚠️ Overly broad interface names (IManager, IService)
⚠️ Different clients use only part of the interface
```

**Review questions:**
- "Is every method of this interface used by every implementation?"
- "Can this large interface be split into smaller, focused ones?"

### D - Dependency Inversion Principle (DIP)

**What to check:**
- Do high-level modules depend on abstractions rather than concrete implementations?
- Is dependency injection used instead of creating objects directly with new?
- Are abstractions defined by the high-level module rather than the low-level one?

**Signals during code review:**
```
⚠️ High-level modules directly instantiate concrete low-level classes
⚠️ Importing concrete implementations instead of interfaces/abstract classes
⚠️ Configuration and connection strings hard-coded in business logic
⚠️ A class is hard to unit test
```

**Review questions:**
- "Can this class's dependencies be replaced with mocks in tests?"
- "How many places change if the database/API implementation is swapped?"

---

## Recognising Architecture Anti-Patterns

### Critical anti-patterns

| Anti-pattern | Signals | Impact |
|--------|----------|------|
| **Big Ball of Mud** | No clear module boundaries; any code may call any other code | Hard to understand, change and test |
| **God Object** | One class takes on too many responsibilities, knows too much, does too much | High coupling, hard to reuse and test |
| **Spaghetti code** | Tangled control flow, goto or deep nesting, execution path hard to follow | Hard to understand and maintain |
| **Lava Flow** | Old code nobody dares to touch, without documentation or tests | Technical debt piles up |

### Design anti-patterns

| Anti-pattern | Signals | Recommendation |
|--------|----------|------|
| **Golden Hammer** | Using the same technique/pattern for every problem | Choose the solution that fits the problem |
| **Over-engineering (Gas Factory)** | Complex solutions to simple problems, design patterns overused | YAGNI: start simple, add complexity later |
| **Boat Anchor** | Unused code written because "we might need it later" | Delete unused code; write it when needed |
| **Copy-paste programming** | The same logic appears in several places | Extract a shared function or module |

### Review questions

```markdown
🔴 [blocking] "This class has 2000 lines; consider splitting it into several focused classes"
🟡 [important] "This logic is duplicated in 3 places; extract it into a shared function?"
💡 [suggestion] "This switch statement could be replaced with the strategy pattern, which is easier to extend"
```

---

## Assessing Coupling and Cohesion

### Coupling types (best to worst)

| Type | Description | Example |
|------|------|------|
| **Message coupling** ✅ | Data passed through parameters | `calculate(price, quantity)` |
| **Data coupling** ✅ | Simple data structures shared | `processOrder(orderDTO)` |
| **Stamp coupling** ⚠️ | A complex structure shared but only partly used | Passing a whole User object but using only name |
| **Control coupling** ⚠️ | A control flag passed to change behaviour | `process(data, isAdmin=true)` |
| **Common coupling** ❌ | Global variables shared | Several modules read and write the same global state |
| **Content coupling** ❌ | Direct access to another module's internals | Directly manipulating another class's private fields |

### Cohesion types (best to worst)

| Type | Description | Quality |
|------|------|------|
| **Functional cohesion** | All elements perform a single task | ✅ Best |
| **Sequential cohesion** | Output of one step is input to the next | ✅ Good |
| **Communicational cohesion** | Operations on the same data | ⚠️ Acceptable |
| **Temporal cohesion** | Tasks executed at the same time | ⚠️ Weak |
| **Logical cohesion** | Logically related but functionally different | ❌ Poor |
| **Coincidental cohesion** | No obvious relationship | ❌ Worst |

### Metrics for reference

```yaml
Coupling metrics:
  CBO (coupling between objects):
    good: < 5
    warning: 5-10
    danger: > 10

  Ce (efferent coupling):
    description: how many external classes it depends on
    good: < 7

  Ca (afferent coupling):
    description: how many classes depend on it
    high value means: changes have wide impact; must stay stable

Cohesion metrics:
  LCOM4 (lack of cohesion of methods):
    1: single responsibility ✅
    2-3: may need splitting ⚠️
    >3: should be split ❌
```

### Review questions

- "How many other modules does this module depend on? Can that be reduced?"
- "How many other places are affected by changing this class?"
- "Do all methods of this class operate on the same data?"

---

## Reviewing Layered Architecture

### Clean Architecture layer check

```
┌─────────────────────────────────────┐
│         Frameworks & Drivers        │ ← outermost: Web, DB, UI
├─────────────────────────────────────┤
│         Interface Adapters          │ ← Controllers, Gateways, Presenters
├─────────────────────────────────────┤
│          Application Layer          │ ← Use Cases, Application Services
├─────────────────────────────────────┤
│            Domain Layer             │ ← Entities, Domain Services
└─────────────────────────────────────┘
          ↑ dependencies may only point inward ↑
```

### Dependency rule check

**Core rule: source code dependencies may only point to inner layers**

```typescript
// ❌ Violates the dependency rule: the Domain layer depends on Infrastructure
// domain/User.ts
import { MySQLConnection } from '../infrastructure/database';

// ✅ Correct: the Domain layer defines the interface, Infrastructure implements it
// domain/UserRepository.ts (interface)
interface UserRepository {
  findById(id: string): Promise<User>;
}

// infrastructure/MySQLUserRepository.ts (implementation)
class MySQLUserRepository implements UserRepository {
  findById(id: string): Promise<User> { /* ... */ }
}
```

### Review checklist

**Layer boundaries:**
- [ ] Does the Domain layer have external dependencies (database, HTTP, file system)?
- [ ] Does the Application layer access the database or call external APIs directly?
- [ ] Does the Controller contain business logic?
- [ ] Are there cross-layer calls (UI calling the Repository directly)?

**Separation of concerns:**
- [ ] Is business logic separated from presentation logic?
- [ ] Is data access encapsulated in a dedicated layer?
- [ ] Is configuration and environment-specific code managed in one place?

### Review questions

```markdown
🔴 [blocking] "The Domain entity imports the database connection directly, violating the dependency rule"
🟡 [important] "The Controller contains business calculations; move them to the Service layer"
💡 [suggestion] "Consider dependency injection to decouple these components"
```

---

## Evaluating Design Pattern Use

### When to use a design pattern

| Pattern | Good fit | Poor fit |
|------|----------|------------|
| **Factory** | Objects of different types must be created, type decided at runtime | Only one type, or the type never changes |
| **Strategy** | The algorithm must switch at runtime; several interchangeable behaviours | Only one algorithm, or it never changes |
| **Observer** | One-to-many dependency; state changes must notify several objects | A simple direct call is enough |
| **Singleton** | A single global instance is truly required, e.g. configuration | Objects that can be passed through dependency injection |
| **Decorator** | Responsibilities must be added dynamically, avoiding an inheritance explosion | Fixed responsibilities, no dynamic composition needed |

### Warning signs of over-design

```
⚠️ Signs of "patternitis":

1. A simple if/else replaced with strategy pattern + factory + registry
2. Interfaces with only one implementation
3. Abstraction layers added because "we might need it later"
4. Line count grows sharply because of applied patterns
5. Newcomers need a long time to understand the code structure
```

### Review principles

```markdown
✅ Patterns used well:
- Solve a real extensibility problem
- Make the code easier to understand and test
- Make adding features simpler

❌ Patterns overused:
- Used for their own sake
- Add unnecessary complexity
- Violate YAGNI
```

### Review questions

- "What concrete problem does this pattern solve?"
- "What would go wrong without this pattern?"
- "Is the value of this abstraction layer greater than its complexity?"

---

## Assessing Extensibility

### Extensibility checklist

**Feature extensibility:**
- [ ] Does adding a feature require changing core code?
- [ ] Are extension points provided (hooks, plugins, events)?
- [ ] Is configuration externalised (config files, environment variables)?

**Data extensibility:**
- [ ] Does the data model support adding fields?
- [ ] Has data volume growth been considered?
- [ ] Do queries have suitable indexes?

**Load scalability:**
- [ ] Can it scale horizontally (more instances)?
- [ ] Is there state that pins requests (session, local cache)?
- [ ] Does the database connection use a pool?

### Checking extension point design

```typescript
// ✅ Good extension design: events/hooks
class OrderService {
  private hooks: OrderHooks;

  async createOrder(order: Order) {
    await this.hooks.beforeCreate?.(order);
    const result = await this.save(order);
    await this.hooks.afterCreate?.(result);
    return result;
  }
}

// ❌ Poor extension design: all behaviour hard-coded
class OrderService {
  async createOrder(order: Order) {
    await this.sendEmail(order);        // hard-coded
    await this.updateInventory(order);  // hard-coded
    await this.notifyWarehouse(order);  // hard-coded
    return await this.save(order);
  }
}
```

### Review questions

```markdown
💡 [suggestion] "If we need to support a new payment method later, is this design easy to extend?"
🟡 [important] "This logic is hard-coded; consider configuration or the strategy pattern?"
📚 [learning] "An event-driven architecture would make this feature easier to extend"
```

---

## Code Structure Best Practices

### Directory organisation

**Organise by feature/domain (recommended):**
```
src/
├── user/
│   ├── User.ts           (entity)
│   ├── UserService.ts    (service)
│   ├── UserRepository.ts (data access)
│   └── UserController.ts (API)
├── order/
│   ├── Order.ts
│   ├── OrderService.ts
│   └── ...
└── shared/
    ├── utils/
    └── types/
```

**Organise by technical layer (not recommended):**
```
src/
├── controllers/     ← different domains mixed together
│   ├── UserController.ts
│   └── OrderController.ts
├── services/
├── repositories/
└── models/
```

### Naming conventions

| Kind | Convention | Example |
|------|------|------|
| Class | PascalCase, noun | `UserService`, `OrderRepository` |
| Method | camelCase, verb | `createUser`, `findOrderById` |
| Interface | I prefix or none | `IUserService` or `UserService` |
| Constant | UPPER_SNAKE_CASE | `MAX_RETRY_COUNT` |
| Private field | underscore prefix or none | `_cache` or `#cache` |

### File size guidelines

```yaml
Suggested limits:
  file: < 300 lines
  function: < 50 lines
  class: < 200 lines
  function parameters: < 4
  nesting depth: < 4 levels

When a limit is exceeded:
  - split into smaller units
  - prefer composition over inheritance
  - extract helper functions or classes
```

### Review questions

```markdown
🟢 [nit] "This 500-line file could be split by responsibility"
🟡 [important] "Organise directories by feature domain rather than technical layer"
💡 [suggestion] "The function name `process` is vague; rename it to `calculateOrderTotal`?"
```

---

## Quick Reference Checklist

### 5-minute architecture review

```markdown
□ Do dependencies point the right way? (outer layers depend on inner ones)
□ Are there circular dependencies?
□ Is core business logic decoupled from framework/UI/database?
□ Are the SOLID principles followed?
□ Are there obvious anti-patterns?
```

### Red flags (must fix)

```markdown
🔴 God Object - a single class over 1000 lines
🔴 Circular dependency - A → B → C → A
🔴 Domain layer contains framework dependencies
🔴 Hard-coded configuration and secrets
🔴 External service calls without an interface
```

### Yellow flags (should fix)

```markdown
🟡 Coupling between objects (CBO) > 10
🟡 More than 5 method parameters
🟡 Nesting deeper than 4 levels
🟡 Duplicated blocks > 10 lines
🟡 Interfaces with only one implementation
```

---

## Recommended Tools

| Tool | Purpose | Languages |
|------|------|----------|
| **SonarQube** | Code quality, coupling analysis | Many |
| **NDepend** | Dependency analysis, architecture rules | .NET |
| **JDepend** | Package dependency analysis | Java |
| **Madge** | Module dependency graph | JavaScript/TypeScript |
| **ESLint** | Code style, complexity checks | JavaScript/TypeScript |
| **CodeScene** | Technical debt, hotspot analysis | Many |

---

## References

- [Clean Architecture - Uncle Bob](https://blog.cleancoder.com/uncle-bob/2012/08/13/the-clean-architecture.html)
- [SOLID Principles in Code Review - JetBrains](https://blog.jetbrains.com/upsource/2015/08/31/what-to-look-for-in-a-code-review-solid-principles-2/)
- [Software Architecture Anti-Patterns](https://medium.com/@christophnissle/anti-patterns-in-software-architecture-3c8970c9c4f5)
- [Coupling and Cohesion in System Design](https://www.geeksforgeeks.org/system-design/coupling-and-cohesion-in-system-design/)
- [Design Patterns - Refactoring Guru](https://refactoring.guru/design-patterns)

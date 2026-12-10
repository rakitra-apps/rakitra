# Svelte / SvelteKit Code Review Guide

Svelte 5 / SvelteKit review focus: the runes reactivity system, the server/client boundary, form actions, store migration, and security.

## Contents

- [Runes: $state / $derived / $effect](#runes-state--derived--effect)
- [Load Functions (Server vs Client)](#load-functions-server-vs-client)
- [Form Actions](#form-actions)
- [Store Migration (→ $state)](#store-migration--state)
- [SSR vs CSR Boundaries](#ssr-vs-csr-boundaries)
- [Migrating Reactive Statements ($: → Runes)](#migrating-reactive-statements)
- [Performance Optimisation](#performance-optimisation)
- [Security Review](#security-review)
- [Review Checklist](#review-checklist)

---

## Runes: $state / $derived / $effect

### $state basics

```svelte
<!-- ❌ $state used for values that never change -->
<script lang="ts">
  let config = $state({ timeout: 5000 });  // does not need reactivity
  const API_URL = $state('/api');           // constants do not need $state
</script>

<!-- ✅ Declare constants directly -->
<script lang="ts">
  const config = { timeout: 5000 };
  const API_URL = '/api';

  // use $state only for values that change
  let count = $state(0);
  let user = $state<User | null>(null);
</script>
```

### $state.raw and large objects

```svelte
<!-- ❌ Deep reactivity on large immutable data -->
<script lang="ts">
  // largeData is deeply proxied, which is expensive
  let data = $state(hugeApiResponse);
</script>

<!-- ✅ $state.raw avoids deep proxying -->
<script lang="ts">
  let data = $state.raw(hugeApiResponse);

  // updates fire only when the whole value is replaced
  async function refresh() {
    data = await fetchLatestData();  // ✅ triggers reactivity
  }

  // ❌ mutating a nested property does not trigger an update
  // data.items[0].name = 'new';  // will NOT re-render
</script>
```

### $state.snapshot for external libraries

```svelte
<!-- ❌ Passing a $state object directly to an external library -->
<script lang="ts">
  let state = $state({ x: 0, y: 0 });

  onMount(() => {
    // the external library may not handle Proxy objects correctly
    chartLibrary.update(state);  // state is a Proxy!
  });
</script>

<!-- ✅ $state.snapshot returns a plain object copy -->
<script lang="ts">
  let state = $state({ x: 0, y: 0 });

  onMount(() => {
    // $state.snapshot produces a plain object (Svelte 5)
    chartLibrary.update($state.snapshot(state));
  });
</script>
```

### Destructuring $state loses reactivity

```svelte
<!-- ❌ Destructuring a $state object loses reactivity -->
<script lang="ts">
  let state = $state({ count: 0, name: 'Svelte' });
  let { count, name } = state;  // count and name are plain values!
</script>
<p>{count}</p>  <!-- ❌ will NOT update when state.count changes -->

<!-- ✅ Access $state properties directly -->
<script lang="ts">
  let state = $state({ count: 0, name: 'Svelte' });
</script>
<p>{state.count}</p>  <!-- ✅ stays reactive -->

<!-- ✅ Or declare each $state separately -->
<script lang="ts">
  let count = $state(0);
  let name = $state('Svelte');
</script>
```

---

### Using $derived correctly

```svelte
<!-- ❌ Anti-pattern #1: using $effect to sync state -->
<script lang="ts">
  let firstName = $state('John');
  let lastName = $state('Doe');
  let fullName = $state('');

  // do not use $effect to sync derived state!
  $effect(() => {
    fullName = `${firstName} ${lastName}`;  // unnecessary effect
  });
</script>

<!-- ✅ Use $derived to compute derived values -->
<script lang="ts">
  let firstName = $state('John');
  let lastName = $state('Doe');
  let fullName = $derived(`${firstName} ${lastName}`);
</script>
```

### No side effects in $derived

```svelte
<!-- ❌ Side effects inside $derived -->
<script lang="ts">
  let items = $state<Item[]>([]);
  let count = $derived(() => {
    console.log('recalculating');  // side effect!
    analytics.track('count', items.length);  // side effect!
    return items.length;
  });
</script>

<!-- ✅ Use $derived only for pure computation -->
<script lang="ts">
  let items = $state<Item[]>([]);
  let count = $derived(items.length);

  // side effects go in $effect
  $effect(() => {
    analytics.track('count', count);
  });
</script>
```

---

### Using $effect correctly

#### $effect vs $derived

```svelte
<!-- ❌ $effect used to sync state (the number one anti-pattern) -->
<script lang="ts">
  let searchQuery = $state('');
  let results = $state([]);

  $effect(() => {
    results = searchQuery ? items.filter(i => i.name.includes(searchQuery)) : items;
  });
</script>

<!-- ✅ Use $derived -->
<script lang="ts">
  let searchQuery = $state('');
  let results = $derived(
    searchQuery ? items.filter(i => i.name.includes(searchQuery)) : items
  );
</script>
```

#### Infinite loops

```svelte
<!-- ❌ $effect updates its own dependency → infinite loop -->
<script lang="ts">
  let count = $state(0);

  $effect(() => {
    console.log(count);
    count++;  // modifying dependency inside effect → infinite loop!
  });
</script>

<!-- ✅ Do not modify tracked state inside $effect -->
<script lang="ts">
  let count = $state(0);
  let log = $state<string[]>([]);

  $effect(() => {
    // read count, write to a different state
    log = [...log, `count is ${count}`];
  });
</script>
```

#### Cleanup functions

```svelte
<!-- ❌ Missing cleanup function → memory leak -->
<script lang="ts">
  let roomId = $state('');

  $effect(() => {
    const ws = new WebSocket(`ws://example.com/${roomId}`);
    ws.onmessage = (e) => {
      messages = [...messages, JSON.parse(e.data)];
    };
    // no cleanup! WebSocket leaks when roomId changes
  });
</script>

<!-- ✅ Return a cleanup function -->
<script lang="ts">
  let roomId = $state('');

  $effect(() => {
    const ws = new WebSocket(`ws://example.com/${roomId}`);
    ws.onmessage = (e) => {
      messages = [...messages, JSON.parse(e.data)];
    };
    return () => ws.close();  // cleanup on re-run
  });
</script>

<!-- ✅ Clear timers -->
<script lang="ts">
  $effect(() => {
    const id = setInterval(() => {
      console.log('tick');
    }, 1000);
    return () => clearInterval(id);
  });
</script>
```

#### Tracking pitfalls in async $effect

```svelte
<!-- ❌ State read after await is not tracked -->
<script lang="ts">
  let userId = $state('1');
  let preference = $state('dark');

  $effect(async () => {
    const user = await fetchUser(userId);   // userId IS tracked
    const theme = preference;               // NOT tracked (read after await)!
    applyTheme(user, theme);
  });
</script>

<!-- ✅ Read all dependencies before await -->
<script lang="ts">
  let userId = $state('1');
  let preference = $state('dark');

  $effect(async () => {
    const currentPref = preference;  // read before await
    const user = await fetchUser(userId);
    applyTheme(user, currentPref);
  });
</script>
```

#### Excluding dependencies with untrack

```svelte
<!-- ❌ Accidentally tracking an unnecessary dependency -->
<script lang="ts">
  let data = $state<Data | null>(null);
  let debugMode = $state(false);

  $effect(() => {
    if (debugMode) {  // debugMode becomes a dependency!
      console.log('data changed', data);
    }
  });
</script>

<!-- ✅ untrack excludes unrelated dependencies -->
<script lang="ts">
  import { untrack } from 'svelte';

  let data = $state<Data | null>(null);
  let debugMode = $state(false);

  $effect(() => {
    if (untrack(() => debugMode)) {  // debugMode is NOT tracked
      console.log('data changed', data);
    }
  });
</script>
```

---

## Load Functions (Server vs Client)

### +page.server.js vs +page.js

```typescript
// ❌ Accessing the database or secrets in +page.js
// src/routes/admin/+page.js
export async function load({ fetch }) {
  // universal load runs on both server and client
  const data = await db.query('SELECT * FROM users');  // db not available in browser!
  return { users: data };
}

// ✅ Put server logic in +page.server.js
// src/routes/admin/+page.server.js
import { db } from '$lib/server/db';

export async function load() {
  const users = await db.query('SELECT * FROM users');
  return { users };
}
```

```typescript
// ✅ Use +page.js for data that is also available on the client (e.g. fetch aggregation)
// src/routes/dashboard/+page.js
export async function load({ fetch, parent }) {
  const [analytics, notifications] = await Promise.all([
    fetch('/api/analytics').then(r => r.json()),
    fetch('/api/notifications').then(r => r.json())
  ]);
  return { analytics, notifications };
}
```

### await parent() waterfalls

```typescript
// ❌ Sequential await parent → waterfall
// src/routes/blog/[slug]/+page.js
export async function load({ parent, fetch }) {
  const parentData = await parent();  // wait for parent
  const post = await fetch(`/api/posts/${parentData.blogId}`);
  return { post };
}

// ✅ Parallelise where possible; avoid unnecessary parent awaits
// src/routes/blog/[slug]/+page.js
export async function load({ parent, fetch }) {
  // only await parent if you truly need its data
  const post = await fetch('/api/posts/slug');
  return { post };
}

// ✅ If parent data really is needed, the waterfall is unavoidable, but comment it clearly
// src/routes/blog/[slug]/+page.js
export async function load({ parent, fetch }) {
  const { blogId } = await parent();  // required: need blogId for post URL
  const post = await fetch(`/api/posts/${blogId}`);
  return { post };
}
```

### Non-serialisable return values

```typescript
// ❌ Returning non-serialisable values from a server load
// src/routes/api/+page.server.js
export async function load() {
  return {
    stream: fs.createReadStream('data.csv'),  // not serializable!
    callback: () => console.log('hi'),        // functions not serializable!
    date: new Date(),                         // OK — devalue serializes Date/Map/Set fine
  };
}

// ✅ Return only serialisable data
// src/routes/api/+page.server.js
export async function load() {
  return {
    data: await readFile('data.csv', 'utf-8'),
    timestamp: Date.now(),
  };
}
```

---

## Form Actions

### Use POST for side effects

```svelte
<!-- ❌ Handling side effects in GET/load functions -->
<script lang="ts">
  import { goto } from '$app/navigation';

  async function deleteUser(id: string) {
    await fetch(`/api/users/${id}`, { method: 'DELETE' });
    goto('/users');  // side effect via client navigation
  }
</script>
<button onclick={() => deleteUser(user.id)}>Delete</button>

<!-- ✅ Use form actions -->
```

```typescript
// src/routes/users/+page.server.js
import { fail, redirect } from '@sveltejs/kit';

export const actions = {
  delete: async ({ request, locals }) => {
    const formData = await request.formData();
    const id = formData.get('id');

    if (!id) return fail(400, { message: 'Missing id' });

    await locals.db.users.delete(id);
    throw redirect(303, '/users');
  }
};
```

```svelte
<!-- form with progressive enhancement -->
<script lang="ts">
  import { enhance } from '$app/forms';
</script>

<form method="POST" action="?/delete" use:enhance>
  <input type="hidden" name="id" value={user.id} />
  <button type="submit">Delete</button>
</form>
```

### Do not expose sensitive data in fail()

```typescript
// ❌ Returning sensitive information from fail()
// src/routes/login/+page.server.js
export const actions = {
  default: async ({ request, locals }) => {
    const formData = await request.formData();
    const user = await locals.db.users.findByEmail(formData.get('email'));

    return fail(401, {
      password: formData.get('password'),  // ❌ exposes password in page data!
      hint: user.passwordHint,             // ❌ leaks internal data!
    });
  }
};

// ✅ Return only safe error information
export const actions = {
  default: async ({ request }) => {
    const formData = await request.formData();
    const email = formData.get('email');

    return fail(401, {
      email,                    // ✅ safe to echo back
      incorrect: true,          // ✅ generic error flag
    });
  }
};
```

### Progressive enhancement with use:enhance

```svelte
<!-- ❌ Form without use:enhance → only native behaviour -->
<form method="POST" action="?/create">
  <input name="title" />
  <button type="submit">Create</button>
</form>

<!-- ✅ use:enhance gives an SPA experience + progressive enhancement -->
<script lang="ts">
  import { enhance } from '$app/forms';
</script>

<form method="POST" action="?/create" use:enhance={() => {
  return ({ update }) => {
    update({ reset: false });  // customize behavior
  };
}}>
  <input name="title" />
  <button type="submit">Create</button>
</form>

<!-- ✅ With a loading state -->
<form
  method="POST"
  action="?/create"
  use:enhance={() => {
    submitting = true;
    return ({ update }) => {
      update();
      submitting = false;
    };
  }}
>
  <button type="submit" disabled={submitting}>
    {submitting ? 'Creating...' : 'Create'}
  </button>
</form>
```

---

## Store Migration (→ $state)

### writable/readable → $state

```typescript
// ❌ Legacy store pattern (Svelte 4)
// src/lib/stores/user.js
import { writable, derived } from 'svelte/store';

export const user = writable(null);
export const isLoggedIn = derived(user, $user => !!$user);

// usage with $ prefix
// $user = { name: 'John' };

// ✅ Svelte 5: shared state in .svelte.js files
// src/lib/stores/user.svelte.js
let currentUser = $state<User | null>(null);

export function getUser() {
  return currentUser;
}

export function setUser(user: User | null) {
  currentUser = user;
}

export function isLoggedIn() {
  return currentUser !== null;
}
```

### The $-prefixed store syntax is legacy

```svelte
<!-- ❌ $-prefixed automatic store subscription is a legacy pattern -->
<script lang="ts">
  import { count } from '$lib/stores/count';
  // $count is legacy syntax in Svelte 5
</script>
<p>{$count}</p>

<!-- ✅ Svelte 5 runes style -->
<script lang="ts">
  import { getCount } from '$lib/stores/count.svelte';

  let count = $derived(getCount());
</script>
<p>{count}</p>

<!-- ✅ Or use a reactive getter over an exported $state -->
<script lang="ts">
  // count.svelte.js exports a reactive reference
  import { counter } from '$lib/stores/count.svelte';
</script>
<p>{counter.value}</p>
```

### .svelte.js / .svelte.ts extensions

```typescript
// ❌ Using runes in a plain .js file → compile error
// src/lib/utils.js
let state = $state(0);  // runes only work in .svelte.js files!

// ✅ Use the .svelte.js extension
// src/lib/utils.svelte.js
let state = $state(0);

export function getState() {
  return state;
}

export function setState(val: number) {
  state = val;
}
```

---

## SSR vs CSR Boundaries

### ssr=false SPA mode

```typescript
// ❌ Disabling SSR in the root layout → everything becomes CSR
// src/routes/+layout.js
export const ssr = false;  // entire app becomes SPA

// ✅ Disable SSR only on the pages that need it
// src/routes/admin/dashboard/+page.js
export const ssr = false;  // only this page skips SSR

// ✅ Better: configure it per route
// src/routes/editor/+page.js
export const ssr = false;  // editor needs browser APIs, skip SSR
```

### Browser globals during SSR

```svelte
<!-- ❌ Accessing browser APIs at module top level -->
<script lang="ts">
  const height = window.innerHeight;        // ReferenceError during SSR!
  const prefersDark = matchMedia('(prefers-color-scheme: dark)');  // crash!
</script>

<!-- ✅ Access them in onMount or behind a browser guard -->
<script lang="ts">
  import { onMount } from 'svelte';
  import { browser } from '$app/environment';

  let height = $state(0);

  onMount(() => {
    height = window.innerHeight;
  });

  // or conditional check
  const prefersDark = browser
    ? matchMedia('(prefers-color-scheme: dark)').matches
    : false;
</script>
```

### prerender conflicts with actions

```typescript
// ❌ Defining actions on a prerendered page → compile error
// src/routes/contact/+page.server.js
export const prerender = true;

export const actions = {
  // Error: prerendered pages cannot have server-side form actions
  default: async ({ request }) => { /* ... */ }
};

// ✅ Prerendered pages do not use server actions
// src/routes/about/+page.server.js
export const prerender = true;
// no actions — static page

// ✅ Pages that need actions are not prerendered
// src/routes/contact/+page.server.js
export const actions = {
  default: async ({ request }) => {
    // handle form submission
  }
};
```

---

## Migrating Reactive Statements

### $: → $derived / $effect

```svelte
<!-- ❌ Svelte 4 reactive statements -->
<script lang="ts">
  let count = 0;
  let doubled = 0;

  $: doubled = count * 2;              // reactive assignment
  $: if (count > 10) console.log('big');
</script>

<!-- ✅ Svelte 5 runes -->
<script lang="ts">
  let count = $state(0);
  let doubled = $derived(count * 2);   // derived value

  $effect(() => {
    if (count > 10) console.log('big');
  });
</script>
```

### export let → $props()

```svelte
<!-- ❌ Svelte 4 props -->
<script lang="ts">
  export let title: string;
  export let count = 0;
</script>

<!-- ✅ Svelte 5 $props() -->
<script lang="ts">
  let { title, count = 0 }: { title: string; count?: number } = $props();
</script>
```

### on:click → onclick

```svelte
<!-- ❌ Svelte 4 directive-style events -->
<button on:click={handleClick}>Click</button>
<button on:click={() => count++}>Increment</button>

<!-- ✅ Svelte 5 HTML attribute-style events -->
<button onclick={handleClick}>Click</button>
<button onclick={() => count++}>Increment</button>
```

### createEventDispatcher → callback props

```svelte
<!-- ❌ Svelte 4 event dispatch -->
<script lang="ts">
  import { createEventDispatcher } from 'svelte';
  const dispatch = createEventDispatcher();

  function handleDelete() {
    dispatch('delete', { id: 42 });
  }
</script>

<!-- ✅ Svelte 5 callback props -->
<script lang="ts">
  let { ondelete }: { ondelete?: (e: { id: number }) => void } = $props();

  function handleDelete() {
    ondelete?.({ id: 42 });
  }
</script>

<!-- parent usage -->
<Child ondelete={(e) => removeItem(e.id)} />
```

### slot → @render children()

```svelte
<!-- ❌ Svelte 4 slot -->
<!-- Card.svelte -->
<div class="card">
  <slot />
</div>

<!-- ✅ Svelte 5 snippets -->
<!-- Card.svelte -->
<script lang="ts">
  let { children } = $props();
</script>
<div class="card">
  {@render children()}
</div>

<!-- with named slots → named snippets -->
<!-- Layout.svelte -->
<script lang="ts">
  let { header, children, footer } = $props();
</script>
<div>
  <header>{@render header?.()}</header>
  <main>{@render children()}</main>
  <footer>{@render footer?.()}</footer>
</div>

<!-- parent usage -->
<Layout>
  {#snippet header()}<h1>Title</h1>{/snippet}
  <p>Body content</p>
  {#snippet footer()}<p>Footer</p>{/snippet}
</Layout>
```

### beforeUpdate / afterUpdate → $effect.pre

```svelte
<!-- ❌ Svelte 4 lifecycle hooks -->
<script lang="ts">
  import { beforeUpdate, afterUpdate } from 'svelte';

  let count = 0;

  beforeUpdate(() => {
    console.log('about to update', count);
  });

  afterUpdate(() => {
    console.log('updated', count);
    document.title = `Count: ${count}`;
  });
</script>

<!-- ✅ Svelte 5 $effect and $effect.pre -->
<script lang="ts">
  let count = $state(0);

  // $effect.pre runs before DOM updates (like beforeUpdate)
  $effect.pre(() => {
    console.log('about to update', count);
  });

  // $effect runs after DOM updates (like afterUpdate)
  $effect(() => {
    console.log('updated', count);
    document.title = `Count: ${count}`;
  });
</script>
```

---

## Performance Optimisation

### $state.raw for large immutable data

```svelte
<!-- ❌ Deeply proxying large immutable data -->
<script lang="ts">
  let searchResults = $state(largeResultArray);  // deep proxy on every item
</script>

<!-- ✅ $state.raw avoids deep proxying -->
<script lang="ts">
  let searchResults = $state.raw<SearchResult[]>([]);

  async function search(query: string) {
    searchResults = await fetchResults(query);  // whole-array replacement
  }
</script>
```

### Keyed {#each}

```svelte
<!-- ❌ each without a key → inefficient DOM diffing -->
{#each items as item}
  <div>{item.name}</div>
{/each}

<!-- ✅ each with a unique key -->
{#each items as item (item.id)}
  <div>{item.name}</div>
{/each}

<!-- ✅ Composite key -->
{#each items as item (`${item.category}-${item.id}`)}
  <div>{item.name}</div>
{/each}
```

### Streaming and Promises in load

```typescript
// ❌ Waiting for all data sequentially → page blocks
// src/routes/+page.server.js
export async function load({ params }) {
  const posts = await getPosts();       // slow
  const comments = await getComments(); // slow
  const tags = await getTags();         // slow
  return { posts, comments, tags };
}

// ✅ Load independent data in parallel
export async function load({ params }) {
  return {
    posts: getPosts(),       // return promises directly for streaming
    comments: getComments(),
    tags: getTags(),
  };
}
```

```svelte
<!-- streaming in template with {#await} -->
{#await data.posts}
  <p>Loading posts...</p>
{:then posts}
  <ul>
    {#each posts as post (post.id)}
      <li>{post.title}</li>
    {/each}
  </ul>
{:catch error}
  <p>Failed to load posts: {error.message}</p>
{/await}
```

---

## Security Review

Svelte/SvelteKit escapes template expressions by default. Review focus: use of `{@html}`, leaking `$env/static/private`, and the built-in CSRF protection.

> **For cross-framework XSS protection, see the [XSS Prevention Guide](cross-cutting/xss-prevention.md)**, with React/Vue/Angular/Svelte examples and CSP configuration.

### Do not expose private environment variables

```typescript
// ❌ Exposing server secrets in a universal load
// src/routes/admin/+page.js (universal — runs on client too!)
export async function load() {
  return {
    apiKey: process.env.SECRET_API_KEY,    // exposed to client bundle!
    dbUrl: import.meta.env.DATABASE_URL,    // leaks to browser!
  };
}

// ✅ Use private environment variables only in a server load
// src/routes/admin/+page.server.js (server-only)
export async function load({ locals }) {
  // secrets stay on server
  const data = await fetch(process.env.SECRET_API_KEY + '/admin');
  return { data };  // only derived data is sent to client
}

// ✅ Public variables use the PUBLIC_ prefix
// .env
// PUBLIC_API_URL=https://api.example.com
// SECRET_API_KEY=xxx  (no PUBLIC_ prefix = server-only)
```

### Server isolation with $lib/server/

```typescript
// ❌ Server code placed where the client can import it
// src/lib/db.js
import { SECRET_DB_URL } from '$env/static/private';
// any client component importing this gets the secret!

// ✅ Put it in $lib/server/ → a client import fails at compile time
// src/lib/server/db.js
import { SECRET_DB_URL } from '$env/static/private';

export async function query(sql: string) {
  // safe: client cannot import from $lib/server/
}

// usage in server files only
// src/routes/api/users/+server.js
import { query } from '$lib/server/db';
```

### Built-in CSRF protection

```typescript
// ✅ SvelteKit has built-in CSRF protection
// Origin header is checked automatically for POST/PUT/DELETE/PATCH
// No additional CSRF tokens needed for form actions

// ❌ Do not disable the CSRF check (unless there is a strong reason)
// src/hooks.server.js
export const handle = sequence(
  // do NOT do this without understanding the implications
  // ({ event, resolve }) => resolve(event, { filterSerializedResponseHeaders: () => true })
);
```

### Secure cookie settings

```typescript
// ❌ Insecure cookie settings
// src/hooks.server.js
export async function handle({ event, resolve }) {
  const token = event.cookies.get('session');
  // cookie without httpOnly, secure, sameSite flags
  event.cookies.set('session', token, {
    path: '/',
    // missing: httpOnly, secure, sameSite
  });
}

// ✅ Secure cookie configuration
import { dev } from '$app/environment';

event.cookies.set('session', token, {
  path: '/',
  httpOnly: true,          // not accessible via JS
  secure: !dev,            // HTTPS only in production
  sameSite: 'lax',         // CSRF protection
  maxAge: 60 * 60 * 24 * 7 // 1 week, explicit expiry
});
```

---

## Review Checklist

### Runes: $state / $derived / $effect

- [ ] $state used only for values that change; constants declared directly
- [ ] Large immutable data uses $state.raw
- [ ] No destructured $state objects (reactivity is lost)
- [ ] External libraries receive plain objects via $state.snapshot
- [ ] No side effects in $derived
- [ ] $effect is not used instead of $derived to sync state
- [ ] $effect does not modify tracked state (avoids infinite loops)
- [ ] $effect has cleanup functions (subscriptions, timers, WebSocket)
- [ ] async $effect reads all tracked state before await
- [ ] untrack used to exclude unrelated dependencies

### Load functions

- [ ] Server logic lives in +page.server.js (not +page.js)
- [ ] No unnecessary await parent() waterfalls
- [ ] Independent data loaded in parallel (Promise.all or returning Promises directly)
- [ ] server load returns only serialisable data

### Form Actions

- [ ] Side effects (create/update/delete) use form actions + POST
- [ ] fail() returns no sensitive information (passwords, internal data)
- [ ] use:enhance used for progressive enhancement

### Store migration

- [ ] writable/readable → $state in .svelte.js files
- [ ] No runes in plain .js files
- [ ] No legacy $-prefixed store syntax

### SSR vs CSR boundaries

- [ ] SSR is not disabled globally in the root layout
- [ ] Browser APIs (window, document) used in onMount or behind a browser guard
- [ ] Prerendered pages contain no server actions

### Svelte 4 → 5 migration

- [ ] $: → $derived / $effect
- [ ] export let → $props()
- [ ] on:click → onclick
- [ ] createEventDispatcher → callback props
- [ ] slot → @render children()
- [ ] beforeUpdate/afterUpdate → $effect.pre / $effect

### Performance optimisation

- [ ] Large immutable data uses $state.raw
- [ ] {#each} uses unique keys
- [ ] load functions return Promises for streaming
- [ ] Independent data loaded in parallel

### Security review

- [ ] Private environment variables used only in server load
- [ ] Server code lives in $lib/server/
- [ ] Built-in CSRF protection not disabled
- [ ] Cookies set httpOnly, secure, sameSite
- [ ] server load leaks no secrets or internal data

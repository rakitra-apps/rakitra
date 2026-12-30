//! Every SQL statement Rakitra runs, as constants with `?N` parameters.
//!
//! Values only ever travel as bound parameters. A test prepares each of
//! these against the migrated schema, which stands in for compile-time
//! checked queries (ADR 0003).

pub(crate) const SET_SETTING: &str = "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
     ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at";

pub(crate) const GET_SETTING: &str = "SELECT value FROM settings WHERE key = ?1";

pub(crate) const DELETE_SETTING: &str = "DELETE FROM settings WHERE key = ?1";

pub(crate) const PANEL_DOMAIN_COUNT: &str = "SELECT COUNT(*) FROM domains WHERE app_id IS NULL";

pub(crate) const APPEND_AUDIT: &str = "INSERT INTO audit_log (id, at, actor, action, target, source) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

pub(crate) const AUDIT_AFTER: &str = "SELECT seq, id, at, actor, action, target, source FROM audit_log \
     WHERE seq > ?1 ORDER BY seq LIMIT ?2";

// Retention (migration 0003). Among the ?2 oldest events, those before the
// first one younger than ?1 milliseconds: count, first and last seq. Age
// uses the same clock expression as migration 0003's trigger. Only that
// window is read, so a batch costs the same however long the log is, and
// stopping at the first young event never leaves a hole even when the clock
// once went back.
pub(crate) const AUDIT_PURGE_RANGE: &str = "WITH head AS ( \
         SELECT seq, at FROM audit_log ORDER BY seq LIMIT ?2) \
     SELECT count(*), min(seq), max(seq) FROM head \
     WHERE seq < coalesce( \
         (SELECT min(seq) FROM head \
          WHERE at > CAST(unixepoch('subsec') * 1000 AS INTEGER) - ?1), \
         9223372036854775807)";

pub(crate) const AUDIT_PURGE: &str = "DELETE FROM audit_log WHERE seq BETWEEN ?1 AND ?2";

pub(crate) const BACKUP: &str = "VACUUM INTO ?1";

pub(crate) const SCHEMA_VERSION: &str = "PRAGMA user_version";

// Workload (migration 0002). Each SELECT lists the columns the matching
// decoder in `workload.rs` reads, in its order.

pub(crate) const INSERT_SERVER: &str =
    "INSERT INTO servers (id, name, role, created_at) VALUES (?1, ?2, ?3, ?4)";

pub(crate) const SERVER: &str = "SELECT id, name, role, created_at FROM servers WHERE id = ?1";

pub(crate) const SERVERS: &str = "SELECT id, name, role, created_at FROM servers ORDER BY name";

pub(crate) const SERVER_NAME_TAKEN: &str = "SELECT EXISTS (SELECT 1 FROM servers WHERE name = ?1)";

pub(crate) const MAIN_SERVER_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM servers WHERE role = 'main')";

pub(crate) const SERVER_HAS_APPS: &str = "SELECT EXISTS (SELECT 1 FROM apps WHERE server_id = ?1)";

pub(crate) const DELETE_SERVER: &str = "DELETE FROM servers WHERE id = ?1";

pub(crate) const INSERT_PROJECT: &str =
    "INSERT INTO projects (id, name, created_at) VALUES (?1, ?2, ?3)";

pub(crate) const PROJECT: &str = "SELECT id, name, created_at FROM projects WHERE id = ?1";

pub(crate) const PROJECTS: &str = "SELECT id, name, created_at FROM projects ORDER BY name";

pub(crate) const PROJECT_NAME_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM projects WHERE name = ?1)";

pub(crate) const PROJECT_HAS_ENVIRONMENTS: &str =
    "SELECT EXISTS (SELECT 1 FROM environments WHERE project_id = ?1)";

pub(crate) const DELETE_PROJECT: &str = "DELETE FROM projects WHERE id = ?1";

pub(crate) const INSERT_ENVIRONMENT: &str =
    "INSERT INTO environments (id, project_id, name, created_at) VALUES (?1, ?2, ?3, ?4)";

pub(crate) const ENVIRONMENT: &str =
    "SELECT id, project_id, name, created_at FROM environments WHERE id = ?1";

pub(crate) const ENVIRONMENTS: &str = "SELECT id, project_id, name, created_at FROM environments \
     WHERE project_id = ?1 ORDER BY name";

pub(crate) const ENVIRONMENT_NAME_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM environments WHERE project_id = ?1 AND name = ?2)";

pub(crate) const ENVIRONMENT_HAS_APPS: &str =
    "SELECT EXISTS (SELECT 1 FROM apps WHERE environment_id = ?1)";

pub(crate) const DELETE_ENVIRONMENT: &str = "DELETE FROM environments WHERE id = ?1";

pub(crate) const INSERT_APP: &str = "INSERT INTO apps \
     (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at, runtime, \
     image, container_port, writable_root, capabilities, compose) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)";

pub(crate) const SET_CONTAINER_OPTIONS: &str =
    "UPDATE apps SET writable_root = ?2, capabilities = ?3 WHERE id = ?1";

pub(crate) const APP: &str = "SELECT id, environment_id, server_id, name, memory_bytes, \
     cpu_percent, created_at, runtime, image, container_port, writable_root, capabilities, compose FROM apps WHERE id = ?1";

pub(crate) const APP_BY_NAME: &str = "SELECT id, environment_id, server_id, name, memory_bytes, \
     cpu_percent, created_at, runtime, image, container_port, writable_root, capabilities, compose FROM apps WHERE name = ?1";

pub(crate) const APPS: &str = "SELECT id, environment_id, server_id, name, memory_bytes, \
     cpu_percent, created_at, runtime, image, container_port, writable_root, capabilities, compose FROM apps WHERE environment_id = ?1 ORDER BY name";

/// Every app, or the one named `?1` when it is not NULL, with the project
/// and environment it lives in.
pub(crate) const APP_LISTINGS: &str = "SELECT a.id, a.environment_id, a.server_id, a.name, \
     a.memory_bytes, a.cpu_percent, a.created_at, a.runtime, a.image, a.container_port, a.writable_root, \
     a.capabilities, a.compose, p.id, \
     p.name, e.name \
     FROM apps a JOIN environments e ON e.id = a.environment_id \
     JOIN projects p ON p.id = e.project_id \
     WHERE ?1 IS NULL OR a.name = ?1 ORDER BY a.name";

pub(crate) const SET_APP_IMAGE: &str = "UPDATE apps SET image = ?2 WHERE id = ?1";

pub(crate) const INSERT_IMAGE_RELEASE: &str =
    "INSERT INTO image_releases (release_id, image) VALUES (?1, ?2)";

pub(crate) const IMAGE_RELEASE: &str = "SELECT image FROM image_releases WHERE release_id = ?1";

pub(crate) const INSERT_COMPOSE_RELEASE: &str =
    "INSERT INTO compose_releases (release_id, services) VALUES (?1, ?2)";

pub(crate) const COMPOSE_RELEASE: &str =
    "SELECT services FROM compose_releases WHERE release_id = ?1";

pub(crate) const APP_NAME_CLEANING: &str =
    "SELECT EXISTS (SELECT 1 FROM app_cleanups WHERE name = ?1)";

pub(crate) const INSERT_APP_CLEANUP: &str =
    "INSERT OR IGNORE INTO app_cleanups (name, deleted_at, server_id) VALUES (?1, ?2, ?3)";

pub(crate) const APP_CLEANUPS: &str =
    "SELECT name, server_id FROM app_cleanups ORDER BY deleted_at, name";

pub(crate) const DELETE_SERVER_CLEANUP_PORTS: &str =
    "DELETE FROM cleanup_ports WHERE name IN (SELECT name FROM app_cleanups WHERE server_id = ?1)";

pub(crate) const DELETE_SERVER_CLEANUPS: &str = "DELETE FROM app_cleanups WHERE server_id = ?1";

pub(crate) const DELETE_APP_CLEANUP: &str = "DELETE FROM app_cleanups WHERE name = ?1";

pub(crate) const INSERT_CLEANUP_PORTS: &str = "INSERT OR IGNORE INTO cleanup_ports (port, name) SELECT port, ?2 FROM instances WHERE app_id = ?1";

pub(crate) const DELETE_CLEANUP_PORTS: &str = "DELETE FROM cleanup_ports WHERE name = ?1";

pub(crate) const DELETE_APP_INSTANCES: &str = "DELETE FROM instances WHERE app_id = ?1";

pub(crate) const LIVE_RELEASE_OF: &str =
    "SELECT release_id FROM instances WHERE app_id = ?1 AND role = 'live'";

pub(crate) const APP_NAME_TAKEN: &str = "SELECT EXISTS (SELECT 1 FROM apps WHERE name = ?1)";

// Connections between apps (ADR 0049).

pub(crate) const APP_STRICT: &str = "SELECT strict FROM apps WHERE id = ?1";

/// The apps of the server `?1` that need network rules.
pub(crate) const SERVER_NETWORK_APPS: &str = "SELECT id, environment_id, server_id, name, memory_bytes, \
     cpu_percent, created_at, runtime, image, container_port, writable_root, capabilities, compose FROM apps \
     WHERE server_id = ?1 AND (strict OR EXISTS (SELECT 1 FROM connections WHERE source_app_id = apps.id)) \
     ORDER BY name";

pub(crate) const SET_APP_STRICT: &str = "UPDATE apps SET strict = ?2 WHERE id = ?1";

pub(crate) const APP_CONNECTIONS: &str = "SELECT c.source_app_id, c.name, c.target_app_id, a.name, \
     c.target_address, c.port, c.created_at \
     FROM connections c LEFT JOIN apps a ON a.id = c.target_app_id \
     WHERE c.source_app_id = ?1 ORDER BY c.name";

pub(crate) const CONNECTION_NAME_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM connections WHERE source_app_id = ?1 AND name = ?2)";

pub(crate) const CONNECTION_COUNT: &str =
    "SELECT COUNT(*) FROM connections WHERE source_app_id = ?1";

// The lowest port from 30000 to 30999 no connection has.
pub(crate) const FREE_CONNECTION_PORT: &str = "WITH RECURSIVE ports (port) AS ( \
         SELECT 30000 UNION ALL SELECT port + 1 FROM ports WHERE port < 30999) \
     SELECT port FROM ports WHERE port NOT IN (SELECT port FROM connections) \
     ORDER BY port LIMIT 1";

pub(crate) const INSERT_CONNECTION: &str = "INSERT INTO connections \
     (source_app_id, name, target_app_id, target_address, port, created_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

pub(crate) const DELETE_CONNECTION: &str =
    "DELETE FROM connections WHERE source_app_id = ?1 AND name = ?2";

pub(crate) const DELETE_APP_CONNECTIONS: &str = "DELETE FROM connections WHERE source_app_id = ?1";

// An app's own connections go with it, so only those of others count.
pub(crate) const APP_HAS_CONNECTIONS_TO_IT: &str = "SELECT EXISTS (SELECT 1 FROM connections \
     WHERE target_app_id = ?1 AND source_app_id <> ?1)";

pub(crate) const APP_HAS_DOMAINS: &str = "SELECT EXISTS (SELECT 1 FROM domains WHERE app_id = ?1)";

pub(crate) const DELETE_APP: &str = "DELETE FROM apps WHERE id = ?1";

pub(crate) const INSERT_DOMAIN: &str = "INSERT INTO domains \
     (id, app_id, host, wildcard, created_at, redirect_to) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

pub(crate) const DOMAIN: &str = "SELECT d.id, d.app_id, d.host, d.wildcard, t.host, d.created_at \
     FROM domains d LEFT JOIN domains t ON t.id = d.redirect_to WHERE d.id = ?1";

// The panel's own domain, the one without an app.
pub(crate) const PANEL_DOMAIN: &str = "SELECT d.id, d.app_id, d.host, d.wildcard, t.host, d.created_at \
     FROM domains d LEFT JOIN domains t ON t.id = d.redirect_to WHERE d.app_id IS NULL";

pub(crate) const DOMAINS: &str = "SELECT d.id, d.app_id, d.host, d.wildcard, t.host, d.created_at \
     FROM domains d LEFT JOIN domains t ON t.id = d.redirect_to \
     WHERE d.app_id = ?1 ORDER BY d.host, d.wildcard";

// The domain of the app ?2 with the hostname ?1 others may redirect to.
pub(crate) const REDIRECT_TARGET: &str = "SELECT id FROM domains \
     WHERE host = ?1 AND wildcard = 0 AND app_id = ?2 AND redirect_to IS NULL";

pub(crate) const DOMAIN_IS_TARGET: &str =
    "SELECT EXISTS (SELECT 1 FROM domains WHERE redirect_to = ?1)";

pub(crate) const DOMAIN_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM domains WHERE host = ?1 AND wildcard = ?2)";

// The domain `*.?1`.
pub(crate) const WILDCARD_DOMAIN: &str = "SELECT d.id, d.app_id, d.host, d.wildcard, t.host, d.created_at \
     FROM domains d LEFT JOIN domains t ON t.id = d.redirect_to \
     WHERE d.host = ?1 AND d.wildcard = 1";

// Every domain with a certificate, also one that expired.
pub(crate) const CERTIFICATES: &str = "SELECT d.host, d.wildcard, c.certificate_id \
     FROM certificates c JOIN domains d ON d.id = c.domain_id ORDER BY d.host, d.wildcard";

// The certificate ?3 of the domain ?1 (?2: whether it is a wildcard).
pub(crate) const CERTIFICATE: &str = "SELECT c.domain_id, c.chain, c.key_id, c.sealed \
     FROM certificates c JOIN domains d ON d.id = c.domain_id \
     WHERE d.host = ?1 AND d.wildcard = ?2 AND c.certificate_id = ?3";

// Creates or replaces the certificate of a domain.
pub(crate) const SET_CERTIFICATE: &str = "INSERT INTO certificates \
     (domain_id, certificate_id, chain, sealed, key_id, not_before, not_after, created_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
     ON CONFLICT (domain_id) DO UPDATE SET certificate_id = excluded.certificate_id, \
     chain = excluded.chain, sealed = excluded.sealed, key_id = excluded.key_id, \
     not_before = excluded.not_before, not_after = excluded.not_after, \
     created_at = excluded.created_at";

pub(crate) const DELETE_CERTIFICATE: &str = "DELETE FROM certificates WHERE domain_id = ?1";

pub(crate) const CERTIFICATE_KEY_COUNTS: &str =
    "SELECT key_id, count(*) FROM certificates GROUP BY key_id ORDER BY key_id";

// Up to three private keys per key that seals any, the lowest rowids.
pub(crate) const CERTIFICATE_KEY_SAMPLES: &str = "SELECT domain_id, key_id, sealed \
     FROM certificates WHERE rowid IN ( \
         SELECT rowid FROM ( \
             SELECT rowid, row_number() OVER (PARTITION BY key_id ORDER BY rowid) AS n \
             FROM certificates) \
         WHERE n <= 3) \
     ORDER BY key_id, rowid";

// Rotation: private keys sealed with a key other than ?1, after the domain
// ?2, at most ?3 of them.
pub(crate) const CERTIFICATE_STALE: &str = "SELECT domain_id, sealed FROM certificates \
     WHERE key_id <> ?1 AND domain_id > ?2 ORDER BY domain_id LIMIT ?3";

// Re-seals a private key only if it still holds the bytes that were opened.
pub(crate) const REKEY_CERTIFICATE: &str = "UPDATE certificates SET key_id = ?3, sealed = ?4 \
     WHERE domain_id = ?1 AND sealed = ?2";

// The credentials of the ACME account at ?1, with the key that sealed them.
pub(crate) const ACME_ACCOUNT: &str =
    "SELECT key_id, sealed FROM acme_accounts WHERE directory = ?1";

// Creates or replaces the account of a CA directory.
pub(crate) const SET_ACME_ACCOUNT: &str = "INSERT INTO acme_accounts \
     (directory, sealed, key_id, created_at) VALUES (?1, ?2, ?3, ?4) \
     ON CONFLICT (directory) DO UPDATE SET sealed = excluded.sealed, \
     key_id = excluded.key_id, created_at = excluded.created_at";

// --- DNS providers (migration 0023, ADR 0042) ----------------------------

pub(crate) const INSERT_DNS_PROVIDER: &str = "INSERT INTO dns_providers \
     (id, name, kind, config, sealed, key_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

pub(crate) const DNS_PROVIDER_NAME_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM dns_providers WHERE name = ?1)";

pub(crate) const DNS_PROVIDER_COUNT: &str = "SELECT count(*) FROM dns_providers";

// What is not secret; never the sealed bytes.
pub(crate) const DNS_PROVIDERS: &str =
    "SELECT id, name, kind, config, created_at FROM dns_providers ORDER BY name";

// What a provider's code needs: the config, and the sealed credentials with
// the key that sealed them.
pub(crate) const DNS_PROVIDER_CREDENTIALS: &str =
    "SELECT id, kind, config, key_id, sealed FROM dns_providers ORDER BY name";

pub(crate) const DNS_PROVIDER_BY_NAME: &str = "SELECT id FROM dns_providers WHERE name = ?1";

pub(crate) const DELETE_DNS_PROVIDER: &str = "DELETE FROM dns_providers WHERE id = ?1";

pub(crate) const DNS_PROVIDER_KEY_COUNTS: &str =
    "SELECT key_id, count(*) FROM dns_providers GROUP BY key_id ORDER BY key_id";

// Up to three providers per key that seals any, the lowest rowids.
pub(crate) const DNS_PROVIDER_KEY_SAMPLES: &str = "SELECT id, key_id, sealed FROM dns_providers \
     WHERE rowid IN ( \
         SELECT rowid FROM ( \
             SELECT rowid, row_number() OVER (PARTITION BY key_id ORDER BY rowid) AS n \
             FROM dns_providers) \
         WHERE n <= 3) \
     ORDER BY key_id, rowid";

// Rotation: providers sealed with a key other than ?1, after the id ?2, at
// most ?3 of them.
pub(crate) const DNS_PROVIDER_STALE: &str = "SELECT id, sealed FROM dns_providers \
     WHERE key_id <> ?1 AND id > ?2 ORDER BY id LIMIT ?3";

// Re-seals only if the row still holds the bytes that were opened.
pub(crate) const REKEY_DNS_PROVIDER: &str = "UPDATE dns_providers SET key_id = ?3, sealed = ?4 \
     WHERE id = ?1 AND sealed = ?2";

// Rakitra's own secrets and configs (ADR 0052).
pub(crate) const PUT_SERVER_ITEM: &str = "INSERT INTO server_items \
     (id, server_id, kind, name, sealed, key_id, updated_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT (id) DO UPDATE SET \
     sealed = excluded.sealed, key_id = excluded.key_id, updated_at = excluded.updated_at";

pub(crate) const SERVER_ITEM_COUNT: &str =
    "SELECT count(*) FROM server_items WHERE server_id = ?1 AND kind = ?2";

// Never the sealed bytes.
pub(crate) const SERVER_ITEMS: &str = "SELECT name, updated_at FROM server_items \
     WHERE server_id = ?1 AND kind = ?2 ORDER BY name";

pub(crate) const SERVER_ITEM_VALUE: &str = "SELECT key_id, sealed FROM server_items WHERE id = ?1";

pub(crate) const DELETE_SERVER_ITEM: &str = "DELETE FROM server_items WHERE id = ?1";

// Which container uses which of them (migration 0031).
pub(crate) const INSERT_CONTAINER_ITEM: &str = "INSERT INTO server_container_items \
     (server_id, engine, container, container_id, pod, kind, name, restarts, stopped) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)";

pub(crate) const CONTAINER_ITEMS: &str = "SELECT server_id, engine, container, container_id, \
     pod, kind, name, restarts, stopped FROM server_container_items \
     ORDER BY server_id, engine, container, kind, name";

pub(crate) const DELETE_CONTAINER_ITEMS: &str = "DELETE FROM server_container_items \
     WHERE server_id = ?1 AND engine = ?2 AND container = ?3";

pub(crate) const STOP_CONTAINER_ITEMS: &str = "UPDATE server_container_items SET stopped = ?4 \
     WHERE server_id = ?1 AND engine = ?2 AND container = ?3";

pub(crate) const SERVER_ITEM_USERS: &str = "SELECT count(*) FROM server_container_items \
     WHERE server_id = ?1 AND kind = ?2 AND name = ?3";

pub(crate) const SERVER_ITEM_KEY_COUNTS: &str =
    "SELECT key_id, count(*) FROM server_items GROUP BY key_id ORDER BY key_id";

// Up to three items per key that seals any, the lowest rowids.
pub(crate) const SERVER_ITEM_KEY_SAMPLES: &str = "SELECT id, key_id, sealed FROM server_items \
     WHERE rowid IN ( \
         SELECT rowid FROM ( \
             SELECT rowid, row_number() OVER (PARTITION BY key_id ORDER BY rowid) AS n \
             FROM server_items) \
         WHERE n <= 3) \
     ORDER BY key_id, rowid";

// Rotation: items sealed with a key other than ?1, after the id ?2, at most ?3.
pub(crate) const SERVER_ITEM_STALE: &str = "SELECT id, sealed FROM server_items \
     WHERE key_id <> ?1 AND id > ?2 ORDER BY id LIMIT ?3";

// Re-seals only if the row still holds the bytes that were opened.
pub(crate) const REKEY_SERVER_ITEM: &str = "UPDATE server_items SET key_id = ?3, sealed = ?4 \
     WHERE id = ?1 AND sealed = ?2";

// Managed databases (migration 0035).
pub(crate) const DATABASE: &str = "SELECT id, environment_id, server_id, name, engine, runtime, port, image, \
     memory_bytes, ready, created_at \
     FROM databases WHERE id = ?1";

pub(crate) const DATABASES: &str = "SELECT id, environment_id, server_id, name, engine, runtime, port, image, \
     memory_bytes, ready, created_at \
     FROM databases ORDER BY name";

pub(crate) const DATABASE_NAME_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM databases WHERE name = ?1)";

pub(crate) const ENVIRONMENT_HAS_DATABASES: &str =
    "SELECT EXISTS (SELECT 1 FROM databases WHERE environment_id = ?1)";

pub(crate) const FREE_DATABASE_PORT: &str = "WITH RECURSIVE range(port) AS ( \
         VALUES (31000) UNION ALL SELECT port + 1 FROM range WHERE port < 31999 \
     ) SELECT port FROM range WHERE port NOT IN ( \
         SELECT port FROM databases WHERE server_id = ?1 AND port IS NOT NULL \
     ) ORDER BY port LIMIT 1";

pub(crate) const INSERT_DATABASE: &str = "INSERT INTO databases \
     (id, environment_id, server_id, name, engine, runtime, port, memory_bytes, \
     sealed, key_id, created_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)";

pub(crate) const SET_DATABASE_READY: &str =
    "UPDATE databases SET ready = 1, image = ?2 WHERE id = ?1";

pub(crate) const DATABASE_SEALED: &str = "SELECT key_id, sealed FROM databases WHERE id = ?1";

pub(crate) const DELETE_DATABASE: &str = "DELETE FROM databases WHERE id = ?1";

pub(crate) const DATABASE_APPS: &str =
    "SELECT app_id, env_name FROM database_apps WHERE database_id = ?1 ORDER BY app_id";

pub(crate) const DATABASE_HAS_APPS: &str =
    "SELECT EXISTS (SELECT 1 FROM database_apps WHERE database_id = ?1)";

pub(crate) const DATABASE_APP_ATTACHED: &str = "SELECT EXISTS \
     (SELECT 1 FROM database_apps WHERE database_id = ?1 AND app_id = ?2)";

pub(crate) const DATABASE_APP_ENV_NAME: &str =
    "SELECT env_name FROM database_apps WHERE database_id = ?1 AND app_id = ?2";

pub(crate) const INSERT_DATABASE_APP: &str =
    "INSERT INTO database_apps (database_id, app_id, env_name) VALUES (?1, ?2, ?3)";

pub(crate) const DELETE_DATABASE_APP: &str =
    "DELETE FROM database_apps WHERE database_id = ?1 AND app_id = ?2";

pub(crate) const DELETE_APP_DATABASES: &str = "DELETE FROM database_apps WHERE app_id = ?1";

pub(crate) const DATABASE_KEY_COUNTS: &str =
    "SELECT key_id, count(*) FROM databases GROUP BY key_id ORDER BY key_id";

// Up to three passwords per key that seals any, the lowest rowids.
pub(crate) const DATABASE_KEY_SAMPLES: &str = "SELECT id, key_id, sealed FROM databases \
     WHERE rowid IN ( \
         SELECT rowid FROM ( \
             SELECT rowid, row_number() OVER (PARTITION BY key_id ORDER BY rowid) AS n \
             FROM databases \
         ) WHERE n <= 3 \
     ) ORDER BY key_id";

pub(crate) const DATABASE_STALE: &str = "SELECT id, sealed FROM databases \
     WHERE key_id <> ?1 AND id > ?2 ORDER BY id LIMIT ?3";

// Re-seals only if the row still holds the bytes that were opened.
pub(crate) const REKEY_DATABASE: &str = "UPDATE databases SET key_id = ?3, sealed = ?4 \
     WHERE id = ?1 AND sealed = ?2";

pub(crate) const CERTIFICATE_ATTEMPT: &str = "SELECT failures, next_attempt, last_error \
     FROM certificate_attempts WHERE domain_id = ?1";

// Records a failed order of the domain ?1, if the domain still exists.
pub(crate) const SET_CERTIFICATE_ATTEMPT: &str = "INSERT INTO certificate_attempts \
     (domain_id, failures, next_attempt, last_error, updated_at) \
     SELECT id, ?2, ?3, ?4, ?5 FROM domains WHERE id = ?1 \
     ON CONFLICT (domain_id) DO UPDATE SET failures = excluded.failures, \
     next_attempt = excluded.next_attempt, last_error = excluded.last_error, \
     updated_at = excluded.updated_at";

// Ends the wait of a domain's failed orders, keeping what was counted.
pub(crate) const END_CERTIFICATE_WAIT: &str = "UPDATE certificate_attempts \
     SET next_attempt = ?2, updated_at = ?2 WHERE domain_id = ?1 AND next_attempt > ?2";

pub(crate) const DELETE_CERTIFICATE_ATTEMPT: &str =
    "DELETE FROM certificate_attempts WHERE domain_id = ?1";

pub(crate) const INSERT_ACME_ORDER: &str = "INSERT INTO acme_orders (started_at) VALUES (?1)";

// Forgets the orders that started before ?1.
pub(crate) const PRUNE_ACME_ORDERS: &str = "DELETE FROM acme_orders WHERE started_at < ?1";

pub(crate) const COUNT_ACME_ORDERS: &str =
    "SELECT COUNT(*) FROM acme_orders WHERE started_at >= ?1";

// Hostnames (not wildcards) that need an order: no certificate, or one that
// ends by ?1 (now plus the renewal window), and whose next attempt (?2, now)
// has come. Those without a certificate first, then the soonest to expire.
pub(crate) const ACME_CANDIDATES: &str = "SELECT d.id, d.host, d.wildcard, c.not_after \
     FROM domains d \
     LEFT JOIN certificates c ON c.domain_id = d.id \
     LEFT JOIN certificate_attempts a ON a.domain_id = d.id \
     WHERE (d.wildcard = 0 OR ?4 = 1) \
       AND (c.not_after IS NULL OR c.not_after <= ?1) \
       AND (a.next_attempt IS NULL OR a.next_attempt <= ?2) \
     ORDER BY c.not_after IS NOT NULL, c.not_after, d.host LIMIT ?3";

// What each domain of the app ?1 shows of its certificate and failed orders.
pub(crate) const APP_CERTIFICATES: &str = "SELECT d.id, c.not_after, a.failures, a.next_attempt, a.last_error \
     FROM domains d \
     LEFT JOIN certificates c ON c.domain_id = d.id \
     LEFT JOIN certificate_attempts a ON a.domain_id = d.id \
     WHERE d.app_id = ?1 ORDER BY d.host, d.wildcard";

// The same for the domain ?1.
pub(crate) const DOMAIN_CERTIFICATE: &str = "SELECT d.id, c.not_after, a.failures, a.next_attempt, a.last_error \
     FROM domains d \
     LEFT JOIN certificates c ON c.domain_id = d.id \
     LEFT JOIN certificate_attempts a ON a.domain_id = d.id \
     WHERE d.id = ?1";

pub(crate) const DELETE_DOMAIN: &str = "DELETE FROM domains WHERE id = ?1";

pub(crate) const DOMAIN_COUNT: &str = "SELECT COUNT(*) FROM domains";

pub(crate) const APP_HAS_ENV_VARS: &str =
    "SELECT EXISTS (SELECT 1 FROM env_vars WHERE app_id = ?1)";

// Env vars (migration 0004). The SELECTs of rows list the columns the
// decoder in `env.rs` reads, in its order.

pub(crate) const ENV_VAR: &str = "SELECT app_id, name, key_id, created_at, updated_at \
     FROM env_vars WHERE app_id = ?1 AND name = ?2";

pub(crate) const ENV_VARS: &str = "SELECT app_id, name, key_id, created_at, updated_at \
     FROM env_vars WHERE app_id = ?1 ORDER BY name";

pub(crate) const ENV_VALUE: &str =
    "SELECT key_id, value FROM env_vars WHERE app_id = ?1 AND name = ?2";

pub(crate) const ENV_VALUES: &str =
    "SELECT name, key_id, value FROM env_vars WHERE app_id = ?1 ORDER BY name";

// The bytes all of an app's env vars take, counted as ENV_TOTAL_OTHERS.
// A row changed outside Rakitra never counts below zero, in either.
pub(crate) const ENV_TOTAL: &str = "SELECT coalesce(sum(\
     max(length(CAST(name AS BLOB)) + length(value) - 43, 0)), 0) \
     FROM env_vars WHERE app_id = ?1";

// The same limit as migration 0004's trigger.
pub(crate) const APP_ENV_VARS_FULL: &str = "SELECT count(*) >= 256 FROM env_vars WHERE app_id = ?1";

// The bytes an app's env vars take, as migration 0013 counts them (name,
// `=`, value and NUL; a sealed value is 45 bytes longer than the plain
// one), leaving out the one named, and that one's own value length.
pub(crate) const ENV_TOTAL_OTHERS: &str = "SELECT coalesce(sum(\
     max(length(CAST(name AS BLOB)) + length(value) - 43, 0)), 0) \
     FROM env_vars WHERE app_id = ?1 AND name <> ?2";

pub(crate) const ENV_VALUE_LEN: &str =
    "SELECT length(value) - 45 FROM env_vars WHERE app_id = ?1 AND name = ?2";

pub(crate) const INSERT_ENV_VAR: &str = "INSERT INTO env_vars \
     (app_id, name, key_id, value, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)";

pub(crate) const UPDATE_ENV_VAR: &str = "UPDATE env_vars \
     SET key_id = ?3, value = ?4, updated_at = ?5 WHERE app_id = ?1 AND name = ?2";

pub(crate) const DELETE_ENV_VAR: &str = "DELETE FROM env_vars WHERE app_id = ?1 AND name = ?2";

// Git sources (migration 0010).
// An app's Git source, the username of its token (NULL without one) and
// whether it has a webhook.
pub(crate) const GIT_SOURCE: &str = "SELECT s.app_id, s.url, s.branch, s.created_at, \
     s.updated_at, t.username, \
     EXISTS (SELECT 1 FROM git_webhooks AS w WHERE w.app_id = s.app_id) \
     FROM git_sources AS s LEFT JOIN git_tokens AS t ON t.app_id = s.app_id \
     WHERE s.app_id = ?1";

pub(crate) const GIT_SOURCE_URL: &str = "SELECT url FROM git_sources WHERE app_id = ?1";

// Creates or replaces an app's Git source; answers when it was first set.
pub(crate) const SET_GIT_SOURCE: &str = "INSERT INTO git_sources \
     (app_id, url, branch, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4) \
     ON CONFLICT (app_id) DO UPDATE SET url = excluded.url, branch = excluded.branch, \
     updated_at = excluded.updated_at RETURNING created_at";

pub(crate) const DELETE_GIT_SOURCE: &str = "DELETE FROM git_sources WHERE app_id = ?1";

// --- Git tokens (migration 0011) -------------------------------------------

pub(crate) const GIT_TOKEN: &str =
    "SELECT username, key_id, sealed FROM git_tokens WHERE app_id = ?1";

// Creates or replaces the token of an app's Git source.
pub(crate) const SET_GIT_TOKEN: &str = "INSERT INTO git_tokens \
     (app_id, username, sealed, key_id, created_at, updated_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
     ON CONFLICT (app_id) DO UPDATE SET username = excluded.username, \
     sealed = excluded.sealed, key_id = excluded.key_id, updated_at = excluded.updated_at";

pub(crate) const DELETE_GIT_TOKEN: &str = "DELETE FROM git_tokens WHERE app_id = ?1";

pub(crate) const GIT_TOKEN_KEY_COUNTS: &str =
    "SELECT key_id, count(*) FROM git_tokens GROUP BY key_id ORDER BY key_id";

// Up to three tokens per key that seals any, the lowest rowids.
pub(crate) const GIT_TOKEN_KEY_SAMPLES: &str = "SELECT app_id, key_id, sealed FROM git_tokens \
     WHERE rowid IN ( \
         SELECT rowid FROM ( \
             SELECT rowid, row_number() OVER (PARTITION BY key_id ORDER BY rowid) AS n \
             FROM git_tokens) \
         WHERE n <= 3) \
     ORDER BY key_id, rowid";

// Rotation: tokens sealed with a key other than ?1, after the app ?2, at
// most ?3 of them. A token is at most 1069 bytes, so a batch stays small.
pub(crate) const GIT_TOKEN_STALE: &str = "SELECT app_id, sealed FROM git_tokens \
     WHERE key_id <> ?1 AND app_id > ?2 ORDER BY app_id LIMIT ?3";

// Re-seals a token only if it still holds the bytes that were opened:
// every seal draws a fresh nonce, so a token set in between is never
// overwritten with the older one.
pub(crate) const REKEY_GIT_TOKEN: &str = "UPDATE git_tokens SET key_id = ?3, sealed = ?4 \
     WHERE app_id = ?1 AND sealed = ?2";

// --- Git webhooks (migration 0012, ADR 0014) ---------------------------------

// The branch of an app's Git source and its webhook's sealed secret.
pub(crate) const GIT_WEBHOOK: &str = "SELECT s.branch, w.key_id, w.sealed \
     FROM git_sources AS s JOIN git_webhooks AS w ON w.app_id = s.app_id \
     WHERE s.app_id = ?1";

pub(crate) const GIT_WEBHOOK_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM git_webhooks WHERE app_id = ?1)";

// Creates or replaces the webhook secret of an app's Git source.
pub(crate) const SET_GIT_WEBHOOK: &str = "INSERT INTO git_webhooks \
     (app_id, sealed, key_id, created_at) VALUES (?1, ?2, ?3, ?4) \
     ON CONFLICT (app_id) DO UPDATE SET sealed = excluded.sealed, \
     key_id = excluded.key_id, created_at = excluded.created_at";

pub(crate) const DELETE_GIT_WEBHOOK: &str = "DELETE FROM git_webhooks WHERE app_id = ?1";

pub(crate) const GIT_WEBHOOK_KEY_COUNTS: &str =
    "SELECT key_id, count(*) FROM git_webhooks GROUP BY key_id ORDER BY key_id";

// Up to three secrets per key that seals any, the lowest rowids.
pub(crate) const GIT_WEBHOOK_KEY_SAMPLES: &str = "SELECT app_id, key_id, sealed FROM git_webhooks \
     WHERE rowid IN ( \
         SELECT rowid FROM ( \
             SELECT rowid, row_number() OVER (PARTITION BY key_id ORDER BY rowid) AS n \
             FROM git_webhooks) \
         WHERE n <= 3) \
     ORDER BY key_id, rowid";

// Rotation: secrets sealed with a key other than ?1, after the app ?2, at
// most ?3 of them.
pub(crate) const GIT_WEBHOOK_STALE: &str = "SELECT app_id, sealed FROM git_webhooks \
     WHERE key_id <> ?1 AND app_id > ?2 ORDER BY app_id LIMIT ?3";

// Re-seals a secret only if it still holds the bytes that were opened.
pub(crate) const REKEY_GIT_WEBHOOK: &str = "UPDATE git_webhooks SET key_id = ?3, sealed = ?4 \
     WHERE app_id = ?1 AND sealed = ?2";

// Records a delivery once: a delivery seen before changes nothing.
pub(crate) const INSERT_WEBHOOK_DELIVERY: &str = "INSERT INTO webhook_deliveries \
     (app_id, provider, delivery, received_at) VALUES (?1, ?2, ?3, ?4) \
     ON CONFLICT DO NOTHING";

// The oldest Git deployment of an app that still waits, if one does.
// The app's last queued deployment, by id, if it is a Git one: nothing
// queued after it can undo the push it takes. (An upload still being
// received is skipped by the worker until it is whole; it runs after any
// Git deployment, joined or new, so joining changes nothing for it.)
pub(crate) const LAST_QUEUED_GIT_DEPLOYMENT: &str = "SELECT id FROM ( \
     SELECT id, kind FROM deployments WHERE app_id = ?1 AND state = 'queued' \
     ORDER BY id DESC LIMIT 1) WHERE kind = 'git'";

// Deliveries received before ?1, at most ?2 of them.
pub(crate) const PURGE_WEBHOOK_DELIVERIES: &str = "DELETE FROM webhook_deliveries \
     WHERE (app_id, provider, delivery) IN ( \
         SELECT app_id, provider, delivery FROM webhook_deliveries \
         WHERE received_at < ?1 ORDER BY received_at LIMIT ?2)";

pub(crate) const DELETE_APP_WEBHOOK_DELIVERIES: &str =
    "DELETE FROM webhook_deliveries WHERE app_id = ?1";

pub(crate) const ENV_KEY_COUNTS: &str =
    "SELECT key_id, count(*) FROM env_vars GROUP BY key_id ORDER BY key_id";

// Rotation: rows sealed with a key other than ?1 that come after the row
// (?4, ?5) in (app_id, name) order, at most ?2 of them, and only those that
// start before ?3 bytes of values (always at least one), with the value's
// nonce (bytes 6 to 29). The cursor keeps each batch to its own rows, so a
// row left behind (one that does not open) is not read again, and the
// running total covers at most ?2 lengths, which SQLite takes from the
// record header; a value itself is read only for the rows chosen.
pub(crate) const ENV_STALE: &str = "SELECT e.app_id, e.name, e.value, substr(e.value, 6, 24) \
     FROM ( \
         SELECT app_id, name, sum(len) OVER (ORDER BY app_id, name) - len AS before \
         FROM ( \
             SELECT app_id, name, length(value) AS len FROM env_vars \
             WHERE key_id <> ?1 AND (app_id, name) > (?4, ?5) \
             ORDER BY app_id, name LIMIT ?2)) AS s \
     JOIN env_vars AS e ON e.app_id = s.app_id AND e.name = s.name \
     WHERE s.before < ?3 ORDER BY s.app_id, s.name";

// Up to three env vars per key that seals any, the lowest rowids, found
// from the key index.
pub(crate) const ENV_KEY_SAMPLES: &str = "SELECT app_id, name, key_id, value \
     FROM env_vars WHERE rowid IN ( \
         SELECT rowid FROM ( \
             SELECT rowid, row_number() OVER (PARTITION BY key_id ORDER BY rowid) AS n \
             FROM env_vars) \
         WHERE n <= 3) \
     ORDER BY key_id, rowid";

// Re-seals a row only if it still holds the value that was opened: every
// seal draws a fresh random nonce, so a value set in between has another
// one and is never overwritten with the older value.
pub(crate) const REKEY_ENV_VAR: &str = "UPDATE env_vars SET key_id = ?4, value = ?5 \
     WHERE app_id = ?1 AND name = ?2 AND substr(value, 6, 24) = ?3";

// --- Accounts (migration 0005) ---------------------------------------------

pub(crate) const INSERT_USER: &str =
    "INSERT INTO users (id, username, role, created_at) VALUES (?1, ?2, ?3, ?4)";

pub(crate) const USERNAME_TAKEN: &str = "SELECT EXISTS (SELECT 1 FROM users WHERE username = ?1)";

pub(crate) const ANY_USER: &str = "SELECT EXISTS (SELECT 1 FROM users)";

pub(crate) const USER: &str = "SELECT id, username, role, created_at FROM users WHERE id = ?1";

pub(crate) const USER_BY_NAME: &str =
    "SELECT id, username, role, created_at FROM users WHERE username = ?1";

// A user and their password hash, in one read, for signing in.
pub(crate) const SIGN_IN: &str = "SELECT u.id, u.username, u.role, u.created_at, c.value \
     FROM users AS u LEFT JOIN credentials AS c \
     ON c.user_id = u.id AND c.kind = 'password' AND c.slot = 0 \
     WHERE u.username = ?1";

pub(crate) const USERS: &str = "SELECT id, username, role, created_at FROM users ORDER BY username";

pub(crate) const DELETE_CREDENTIALS: &str = "DELETE FROM credentials WHERE user_id = ?1";

pub(crate) const DELETE_USER: &str = "DELETE FROM users WHERE id = ?1";

// Whether user ?1 is the only owner left.
pub(crate) const LAST_OWNER: &str = "SELECT (SELECT role FROM users WHERE id = ?1) = 'owner' \
     AND (SELECT count(*) FROM users WHERE role = 'owner') = 1";

// Sets a password (?2 = 'password') in slot 0, replacing what was there.
pub(crate) const SET_CREDENTIAL: &str = "INSERT INTO credentials \
     (user_id, kind, slot, value, key_id, last_step, serial, created_at) \
     VALUES (?1, ?2, 0, ?3, ?4, NULL, NULL, ?5) \
     ON CONFLICT (user_id, kind, slot) DO UPDATE SET \
     value = excluded.value, key_id = excluded.key_id, last_step = NULL, \
     created_at = excluded.created_at";

// Sets a TOTP secret in slot 0, replacing what was there, with ?4 as the
// step already taken (the one that confirmed it), if any, and a new serial,
// never the old one.
pub(crate) const SET_TOTP: &str = "INSERT INTO credentials \
     (user_id, kind, slot, value, key_id, last_step, serial, created_at) \
     VALUES (?1, 'totp', 0, ?2, ?3, ?4, random(), ?5) \
     ON CONFLICT (user_id, kind, slot) DO UPDATE SET \
     value = excluded.value, key_id = excluded.key_id, last_step = excluded.last_step, \
     serial = CASE WHEN excluded.serial = credentials.serial \
         THEN ~excluded.serial ELSE excluded.serial END, \
     created_at = excluded.created_at";

pub(crate) const INSERT_RECOVERY: &str = "INSERT INTO credentials \
     (user_id, kind, slot, value, key_id, last_step, serial, created_at) \
     VALUES (?1, 'recovery', ?2, ?3, NULL, NULL, NULL, ?4)";

pub(crate) const CREDENTIAL: &str = "SELECT value, serial, last_step FROM credentials \
     WHERE user_id = ?1 AND kind = ?2 AND slot = 0";

// Whether ?2 is still user ?1's password hash.
pub(crate) const PASSWORD_IS: &str = "SELECT EXISTS (SELECT 1 FROM credentials \
     WHERE user_id = ?1 AND kind = 'password' AND slot = 0 AND value = ?2)";

pub(crate) const DELETE_KIND: &str = "DELETE FROM credentials WHERE user_id = ?1 AND kind = ?2";

pub(crate) const RECOVERY_CODES: &str = "SELECT slot, value FROM credentials \
     WHERE user_id = ?1 AND kind = 'recovery' ORDER BY slot";

// Takes TOTP step ?2 only if it is later than the last one taken and the
// secret is still serial ?3, the one the code was checked against: of two
// sign-ins with one code, only one changes the row, and a code of a secret
// replaced meanwhile changes none. Rotation keeps the serial.
pub(crate) const USE_TOTP_STEP: &str = "UPDATE credentials SET last_step = ?2 \
     WHERE user_id = ?1 AND kind = 'totp' AND serial = ?3 \
     AND (last_step IS NULL OR last_step < ?2)";

// Spends a recovery code: of two sign-ins with one code, only one deletes
// the row.
pub(crate) const USE_RECOVERY: &str = "DELETE FROM credentials \
     WHERE user_id = ?1 AND kind = 'recovery' AND slot = ?2 AND value = ?3";

pub(crate) const TOTP_KEY_COUNTS: &str = "SELECT key_id, count(*) FROM credentials \
     WHERE kind = 'totp' GROUP BY key_id ORDER BY key_id";

// Up to three TOTP secrets per key, the lowest rowids.
pub(crate) const TOTP_KEY_SAMPLES: &str = "SELECT user_id, key_id, value FROM credentials \
     WHERE rowid IN ( \
         SELECT rowid FROM ( \
             SELECT rowid, row_number() OVER (PARTITION BY key_id ORDER BY rowid) AS n \
             FROM credentials WHERE kind = 'totp') \
         WHERE n <= 3) \
     ORDER BY key_id, rowid";

// Users whose TOTP secret is sealed with key ?1 and who have no recovery
// code left.
pub(crate) const TOTP_WITHOUT_RECOVERY: &str = "SELECT count(*) FROM credentials AS t \
     WHERE t.kind = 'totp' AND t.key_id = ?1 AND NOT EXISTS ( \
         SELECT 1 FROM credentials AS r WHERE r.user_id = t.user_id AND r.kind = 'recovery')";

// Rotation: TOTP secrets sealed with a key other than ?1, after user ?2.
pub(crate) const TOTP_STALE: &str = "SELECT user_id, value FROM credentials \
     WHERE kind = 'totp' AND key_id <> ?1 AND user_id > ?2 ORDER BY user_id LIMIT ?3";

// Re-seals a secret only if it still holds the value that was opened.
pub(crate) const REKEY_TOTP: &str = "UPDATE credentials SET key_id = ?3, value = ?4 \
     WHERE user_id = ?1 AND kind = 'totp' AND value = ?2";

// --- Sessions (migration 0006) ---------------------------------------------

// Sessions and their users, in the columns `Session` decodes, that are
// still good at ?2 with an idle timeout of ?3 milliseconds and meet `$rest`.
macro_rules! good_sessions {
    ($rest:literal) => {
        concat!(
            "SELECT s.id, u.id, u.username, u.role, u.created_at, s.created_at, \
             s.last_seen_at, s.expires_at, s.sudo_until, s.source, s.user_agent \
             FROM sessions AS s JOIN users AS u ON u.id = s.user_id \
             WHERE s.expires_at > ?2 AND s.last_seen_at > ?2 - ?3 AND ",
            $rest
        )
    };
}

pub(crate) const INSERT_SESSION: &str = "INSERT INTO sessions \
     (id, user_id, token_hash, created_at, last_seen_at, expires_at, sudo_until, source, \
     user_agent) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8)";

// User ?1's sessions no longer good at ?2 with an idle timeout of ?3.
pub(crate) const DELETE_DEAD_SESSIONS_OF: &str = "DELETE FROM sessions \
     WHERE user_id = ?1 AND (expires_at <= ?2 OR last_seen_at <= ?2 - ?3)";

// Drops user ?1's sessions that last saw use longest ago, keeping ?2.
pub(crate) const EVICT_SESSIONS: &str = "DELETE FROM sessions WHERE id IN ( \
     SELECT id FROM sessions WHERE user_id = ?1 ORDER BY last_seen_at, id \
     LIMIT max(0, (SELECT count(*) FROM sessions WHERE user_id = ?1) - ?2))";

// The good session with token hash ?1.
pub(crate) const SESSION_BY_TOKEN: &str = good_sessions!("s.token_hash = ?1");

// Session ?1, if it is good.
pub(crate) const SESSION: &str = good_sessions!("s.id = ?1");

// User ?1's good sessions, the one used last first.
pub(crate) const SESSIONS_OF: &str =
    good_sessions!("s.user_id = ?1 ORDER BY s.last_seen_at DESC, s.id DESC");

// Records a use at ?2, only for a session still good then (idle timeout
// ?3) and never moving its last use back.
pub(crate) const TOUCH_SESSION: &str = "UPDATE sessions SET last_seen_at = ?2 \
     WHERE id = ?1 AND expires_at > ?2 AND last_seen_at > ?2 - ?3 AND last_seen_at < ?2";

// A session re-authenticated: the same session under a new id and token.
pub(crate) const INSERT_ROTATED_SESSION: &str = "INSERT INTO sessions \
     (id, user_id, token_hash, created_at, last_seen_at, expires_at, sudo_until, source, \
     user_agent) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";

pub(crate) const DELETE_SESSION: &str = "DELETE FROM sessions WHERE id = ?1 AND user_id = ?2";

// User ?2's session ?1, if it is still good at ?3 with an idle timeout of ?4.
pub(crate) const DELETE_GOOD_SESSION: &str = "DELETE FROM sessions \
     WHERE id = ?1 AND user_id = ?2 AND expires_at > ?3 AND last_seen_at > ?3 - ?4";

// Whether user ?2's session ?1 is in sudo mode at ?3. Sudo mode ends before
// the idle timeout can, so a session in it is also not idle.
pub(crate) const SUDO_SESSION: &str = "SELECT EXISTS (SELECT 1 FROM sessions \
     WHERE id = ?1 AND user_id = ?2 AND sudo_until > ?3 AND expires_at > ?3)";

// Whether session ?1 is in sudo mode at ?2, whoever's it is.
pub(crate) const IN_SUDO: &str = "SELECT EXISTS (SELECT 1 FROM sessions \
     WHERE id = ?1 AND sudo_until > ?2 AND expires_at > ?2)";

// Whether user ?1 has a TOTP secret.
pub(crate) const HAS_SECOND_FACTOR: &str = "SELECT EXISTS ( \
         SELECT 1 FROM credentials WHERE user_id = ?1 AND kind = 'totp') \
     OR EXISTS (SELECT 1 FROM passkeys WHERE user_id = ?1)";

macro_rules! passkeys {
    ($filter:literal) => {
        concat!(
            "SELECT id, user_id, name, relying_party, data, created_at, last_used_at \
             FROM passkeys WHERE ",
            $filter
        )
    };
}

/// Whether user ?1 has a factor the panel domain accepts: TOTP, or a passkey
/// made for that domain.
pub(crate) const HAS_PANEL_FACTOR: &str = "SELECT EXISTS ( \
         SELECT 1 FROM credentials WHERE user_id = ?1 AND kind = 'totp') \
     OR EXISTS (SELECT 1 FROM passkeys p JOIN domains d ON d.host = p.relying_party \
         WHERE p.user_id = ?1 AND d.app_id IS NULL)";

/// Whether user ?1 is an owner, or an admin of any project or environment.
pub(crate) const IS_OWNER_OR_ADMIN: &str = "SELECT EXISTS ( \
         SELECT 1 FROM users WHERE id = ?1 AND role = 'owner') \
     OR EXISTS (SELECT 1 FROM grants WHERE user_id = ?1 AND role = 'admin')";

pub(crate) const PASSKEYS_OF: &str = passkeys!("user_id = ?1 ORDER BY name");

pub(crate) const PASSKEY: &str = passkeys!("id = ?1 AND user_id = ?2");

pub(crate) const PASSKEY_BY_CREDENTIAL: &str = passkeys!("credential_id = ?1");

pub(crate) const PASSKEY_NAMED: &str =
    "SELECT EXISTS (SELECT 1 FROM passkeys WHERE user_id = ?1 AND name = ?2)";

pub(crate) const PASSKEY_STORED: &str =
    "SELECT EXISTS (SELECT 1 FROM passkeys WHERE credential_id = ?1)";

pub(crate) const PASSKEY_OWNED: &str =
    "SELECT EXISTS (SELECT 1 FROM passkeys WHERE id = ?1 AND user_id = ?2)";

pub(crate) const INSERT_PASSKEY: &str = "INSERT INTO passkeys \
     (id, user_id, name, relying_party, credential_id, data, created_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

pub(crate) const DELETE_PASSKEY: &str = "DELETE FROM passkeys WHERE id = ?1";

pub(crate) const DELETE_PASSKEYS_OF: &str = "DELETE FROM passkeys WHERE user_id = ?1";

pub(crate) const USE_PASSKEY: &str =
    "UPDATE passkeys SET data = ?2, last_used_at = ?3 WHERE id = ?1";

macro_rules! api_tokens {
    ($filter:literal) => {
        concat!(
            "SELECT id, user_id, project_id, name, access, created_at, expires_at, last_used_at \
             FROM api_tokens WHERE ",
            $filter
        )
    };
}

pub(crate) const API_TOKENS_OF: &str = api_tokens!("user_id = ?1 ORDER BY name");

pub(crate) const API_TOKEN: &str = api_tokens!("id = ?1 AND user_id = ?2");

// The token with hash ?1 that has not expired at ?2.
pub(crate) const API_TOKEN_BY_HASH: &str = api_tokens!("token_hash = ?1 AND expires_at > ?2");

pub(crate) const INSERT_API_TOKEN: &str = "INSERT INTO api_tokens \
     (id, user_id, project_id, name, access, token_hash, created_at, expires_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";

pub(crate) const DELETE_API_TOKEN: &str = "DELETE FROM api_tokens WHERE id = ?1";

pub(crate) const DELETE_API_TOKENS_OF: &str = "DELETE FROM api_tokens WHERE user_id = ?1";

pub(crate) const DELETE_EXPIRED_API_TOKENS_OF: &str =
    "DELETE FROM api_tokens WHERE user_id = ?1 AND expires_at <= ?2";

pub(crate) const API_TOKEN_NAMED: &str =
    "SELECT EXISTS (SELECT 1 FROM api_tokens WHERE user_id = ?1 AND name = ?2)";

pub(crate) const API_TOKEN_COUNT: &str = "SELECT count(*) FROM api_tokens WHERE user_id = ?1";

// Recorded at most once a minute, so a busy pipeline does not write on
// every request.
pub(crate) const TOUCH_API_TOKEN: &str = "UPDATE api_tokens SET last_used_at = ?2 \
     WHERE id = ?1 AND (last_used_at IS NULL OR last_used_at <= ?2 - 60000)";

// Every session of user ?1 but ?2 (NULL keeps none).
pub(crate) const DELETE_SESSIONS_OF: &str =
    "DELETE FROM sessions WHERE user_id = ?1 AND id IS NOT ?2";

// Sessions past their absolute timeout or idle for ?2 at ?1.
pub(crate) const PURGE_SESSIONS: &str =
    "DELETE FROM sessions WHERE expires_at <= ?1 OR last_seen_at <= ?1 - ?2";

// Releases, deployments and instances (migration 0007, ADR 0011).

pub(crate) const INSERT_RELEASE: &str = "INSERT INTO releases \
     (id, app_id, program_kind, program, created_at, live_at) VALUES (?1, ?2, ?3, ?4, ?5, NULL)";

pub(crate) const INSERT_RELEASE_ARG: &str =
    "INSERT INTO release_args (release_id, position, arg) VALUES (?1, ?2, ?3)";

pub(crate) const RELEASE: &str = "SELECT id, app_id, program_kind, program, created_at, live_at \
     FROM releases WHERE id = ?1";

pub(crate) const RELEASES: &str = "SELECT id, app_id, program_kind, program, created_at, live_at \
     FROM releases WHERE app_id = ?1 ORDER BY created_at DESC, id DESC";

pub(crate) const RELEASE_ARGS: &str =
    "SELECT position, arg FROM release_args WHERE release_id = ?1 ORDER BY position";

pub(crate) const INSERT_SITE_RELEASE: &str =
    "INSERT INTO site_releases (release_id, dir) VALUES (?1, ?2)";

// The folder of a static release: no row when the release is a program.
pub(crate) const SITE_RELEASE_DIR: &str = "SELECT dir FROM site_releases WHERE release_id = ?1";

pub(crate) const INSERT_RELEASE_HEALTH: &str =
    "INSERT INTO release_health (release_id, path) VALUES (?1, ?2)";

// The HTTP health check of a release: no row when a connection is enough.
pub(crate) const RELEASE_HEALTH: &str = "SELECT path FROM release_health WHERE release_id = ?1";

// Every static release the database knows.
pub(crate) const SITE_RELEASE_IDS: &str =
    "SELECT release_id FROM site_releases ORDER BY release_id";

pub(crate) const SET_SITE: &str = "INSERT INTO sites (app_id, release_id, switched_at) \
     VALUES (?1, ?2, ?3) \
     ON CONFLICT (app_id) DO UPDATE SET release_id = ?2, switched_at = ?3";

pub(crate) const DELETE_SITE: &str = "DELETE FROM sites WHERE app_id = ?1";

pub(crate) const APP_SITE: &str = "SELECT release_id FROM sites WHERE app_id = ?1";

pub(crate) const RELEASE_WENT_LIVE: &str = "UPDATE releases SET live_at = ?2 WHERE id = ?1";

// The releases of an app that retention removes: they went live once, are
// not run by an instance, are not named by a deployment that has not
// ended, and are not among the ?2 that went live last besides those.
pub(crate) const RELEASES_TO_PRUNE: &str = "WITH kept AS ( \
         SELECT id FROM releases r WHERE app_id = ?1 AND live_at IS NOT NULL \
         AND NOT EXISTS (SELECT 1 FROM instances i WHERE i.release_id = r.id) \
         AND NOT EXISTS (SELECT 1 FROM sites s WHERE s.release_id = r.id) \
         ORDER BY live_at DESC, id DESC LIMIT ?2) \
     SELECT id FROM releases r WHERE app_id = ?1 AND live_at IS NOT NULL \
     AND id NOT IN (SELECT id FROM kept) \
     AND NOT EXISTS (SELECT 1 FROM instances i WHERE i.release_id = r.id) \
     AND NOT EXISTS (SELECT 1 FROM sites s WHERE s.release_id = r.id) \
     AND NOT EXISTS (SELECT 1 FROM deployments d WHERE d.release_id = r.id \
                     AND d.state NOT IN ('live', 'failed')) \
     ORDER BY id";

pub(crate) const APP_HAS_UNFINISHED_DEPLOYMENTS: &str = "SELECT EXISTS (SELECT 1 FROM deployments \
     WHERE app_id = ?1 AND state NOT IN ('live', 'failed'))";

pub(crate) const DELETE_RELEASE_ARGS: &str = "DELETE FROM release_args WHERE release_id = ?1";

pub(crate) const DELETE_RELEASE: &str = "DELETE FROM releases WHERE id = ?1";

pub(crate) const INSERT_DEPLOYMENT: &str = "INSERT INTO deployments \
     (id, app_id, release_id, kind, state, failure, actor, created_at, finished_at, image) \
     VALUES (?1, ?2, ?3, ?4, 'queued', NULL, ?5, ?6, NULL, ?7)";

pub(crate) const DEPLOYMENT: &str = "SELECT id, app_id, release_id, kind, state, failure, actor, \
     created_at, finished_at, image FROM deployments WHERE id = ?1";

pub(crate) const DEPLOYMENTS: &str = "SELECT id, app_id, release_id, kind, state, failure, actor, \
     created_at, finished_at, image FROM deployments WHERE app_id = ?1 AND id < ?2 \
     ORDER BY id DESC LIMIT ?3";

pub(crate) const QUEUED_COUNT: &str =
    "SELECT count(*) FROM deployments WHERE app_id = ?1 AND state = 'queued'";

pub(crate) const DEPLOYMENT_AT_WORK: &str = "SELECT EXISTS (SELECT 1 FROM deployments \
     WHERE app_id = ?1 AND state IN ('building', 'starting', 'switching'))";

pub(crate) const NEXT_QUEUED: &str = "SELECT id, app_id, release_id, kind, state, failure, actor, \
     created_at, finished_at, image FROM deployments WHERE app_id = ?1 AND state = 'queued' \
     AND id NOT IN (SELECT deployment_id FROM receiving_uploads) ORDER BY id LIMIT 1";

pub(crate) const INSERT_RECEIVING_UPLOAD: &str =
    "INSERT INTO receiving_uploads (deployment_id) VALUES (?1)";

pub(crate) const IS_RECEIVING_UPLOAD: &str =
    "SELECT EXISTS (SELECT 1 FROM receiving_uploads WHERE deployment_id = ?1)";

pub(crate) const DELETE_RECEIVING_UPLOAD: &str =
    "DELETE FROM receiving_uploads WHERE deployment_id = ?1";

pub(crate) const RECEIVING_UPLOADS: &str = "SELECT id, app_id, release_id, kind, state, failure, \
     actor, created_at, finished_at, image FROM deployments \
     WHERE id IN (SELECT deployment_id FROM receiving_uploads) ORDER BY id";

pub(crate) const DEPLOYMENTS_IN: &str = "SELECT id, app_id, release_id, kind, state, failure, \
     actor, created_at, finished_at, image FROM deployments WHERE state = ?1 ORDER BY id";

pub(crate) const SET_DEPLOYMENT_STATE: &str = "UPDATE deployments SET state = ?2 WHERE id = ?1";

pub(crate) const FINISH_DEPLOYMENT: &str = "UPDATE deployments \
     SET state = ?2, failure = ?3, finished_at = ?4 WHERE id = ?1";

pub(crate) const RELEASE_BUILT: &str =
    "UPDATE deployments SET release_id = ?2, state = 'starting' WHERE id = ?1";

pub(crate) const FORGET_DEPLOYMENT_RELEASE: &str =
    "UPDATE deployments SET release_id = NULL WHERE id = ?1";

pub(crate) const INSERT_INSTANCE: &str = "INSERT INTO instances \
     (port, app_id, release_id, role, created_at) VALUES (?1, ?2, ?3, ?4, ?5)";

// The lowest port from 20000 to 29999 no instance has.
pub(crate) const FREE_PORT: &str = "WITH RECURSIVE ports (port) AS ( \
         SELECT 20000 UNION ALL SELECT port + 1 FROM ports WHERE port < 29999) \
     SELECT port FROM ports WHERE port NOT IN (SELECT port FROM instances) \
     AND port NOT IN (SELECT port FROM cleanup_ports) \
     ORDER BY port LIMIT 1";

pub(crate) const INSTANCES: &str =
    "SELECT port, app_id, release_id, role, created_at FROM instances ORDER BY port";

pub(crate) const SERVED_DOMAINS: &str = "SELECT d.id, d.app_id, d.host, d.wildcard, t.host, d.created_at, i.port, s.release_id, \
     (CASE WHEN v.role = 'worker' THEN a.server_id END) \
     FROM domains d LEFT JOIN domains t ON t.id = d.redirect_to \
     LEFT JOIN apps a ON a.id = d.app_id LEFT JOIN servers v ON v.id = a.server_id \
     LEFT JOIN instances i ON i.app_id = d.app_id AND i.role = 'live' \
     LEFT JOIN sites s ON s.app_id = d.app_id \
     ORDER BY d.host, d.wildcard";

pub(crate) const APP_INSTANCE: &str = "SELECT port, app_id, release_id, role, created_at \
     FROM instances WHERE app_id = ?1 AND role = ?2";

pub(crate) const SET_INSTANCE_ROLE: &str = "UPDATE instances SET role = ?2 WHERE port = ?1";

pub(crate) const DELETE_INSTANCE: &str = "DELETE FROM instances WHERE port = ?1";

pub(crate) const DELETE_APP_SITE: &str = "DELETE FROM sites WHERE app_id = ?1";

pub(crate) const DELETE_APP_DEPLOYMENTS: &str = "DELETE FROM deployments WHERE app_id = ?1";

pub(crate) const DELETE_APP_RELEASE_ARGS: &str = "DELETE FROM release_args \
     WHERE release_id IN (SELECT id FROM releases WHERE app_id = ?1)";

pub(crate) const DELETE_APP_RELEASES: &str = "DELETE FROM releases WHERE app_id = ?1";

// Grants (migration 0032, ADR 0058).

pub(crate) const INSERT_GRANT: &str = "INSERT INTO grants \
     (user_id, project_id, environment_id, role, created_at) VALUES (?1, ?2, ?3, ?4, ?5)";

pub(crate) const DELETE_GRANT: &str =
    "DELETE FROM grants WHERE user_id = ?1 AND project_id = ?2 AND environment_id IS ?3";

pub(crate) const GRANTS_OF_USER: &str = "SELECT g.user_id, u.username, g.project_id, \
     g.environment_id, g.role FROM grants AS g JOIN users AS u ON u.id = g.user_id \
     WHERE g.user_id = ?1 ORDER BY g.project_id, g.environment_id";

pub(crate) const GRANTS_OF_PROJECT: &str = "SELECT g.user_id, u.username, g.project_id, \
     g.environment_id, g.role FROM grants AS g JOIN users AS u ON u.id = g.user_id \
     WHERE g.project_id = ?1 ORDER BY u.username, g.environment_id";

pub(crate) const GRANTS_OF_ENVIRONMENT: &str = "SELECT g.user_id, u.username, g.project_id, \
     g.environment_id, g.role FROM grants AS g JOIN users AS u ON u.id = g.user_id \
     WHERE g.environment_id = ?1 ORDER BY u.username";

// The roles user ?1 holds on project ?2 as a whole.
pub(crate) const PROJECT_ROLES: &str = "SELECT role FROM grants \
     WHERE user_id = ?1 AND project_id = ?2 AND environment_id IS NULL";

// The roles user ?1 holds in environment ?2: its own and its project's.
pub(crate) const ENVIRONMENT_ROLES: &str = "SELECT g.role FROM environments AS e \
     JOIN grants AS g ON g.project_id = e.project_id \
     WHERE g.user_id = ?1 AND e.id = ?2 \
     AND (g.environment_id IS NULL OR g.environment_id = e.id)";

pub(crate) const BACKUP_TARGET: &str =
    "SELECT endpoint, region, bucket, prefix, access_key FROM backup_target";

pub(crate) const BACKUP_TARGET_SEALED: &str = "SELECT key_id, sealed FROM backup_target";

pub(crate) const SET_BACKUP_TARGET: &str = "INSERT OR REPLACE INTO backup_target \
     (id, endpoint, region, bucket, prefix, access_key, sealed, key_id, updated_at) \
     VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";

pub(crate) const DELETE_BACKUP_TARGET: &str = "DELETE FROM backup_target";

pub(crate) const REKEY_BACKUP_TARGET: &str =
    "UPDATE backup_target SET sealed = ?1, key_id = ?2 WHERE sealed = ?3";

pub(crate) const SET_BACKUP_SCHEDULE: &str = "INSERT INTO backup_schedules (subject, interval_hours, keep) VALUES (?1, ?2, ?3) \
     ON CONFLICT (subject) DO UPDATE SET interval_hours = ?2, keep = ?3";

pub(crate) const DELETE_BACKUP_SCHEDULE: &str = "DELETE FROM backup_schedules WHERE subject = ?1";

pub(crate) const BACKUP_SCHEDULE: &str =
    "SELECT interval_hours, keep FROM backup_schedules WHERE subject = ?1";

pub(crate) const MARK_BACKUP_SCHEDULE: &str =
    "UPDATE backup_schedules SET started_at = ?2 WHERE subject = ?1";

pub(crate) const DUE_BACKUPS: &str = "SELECT subject FROM backup_schedules \
     WHERE started_at IS NULL OR started_at + interval_hours * 3600000 <= ?1 ORDER BY subject";

pub(crate) const DATABASE_NAME_AND_ENGINE: &str =
    "SELECT name, engine FROM databases WHERE id = ?1";

pub(crate) const BACKUP_RUNNING: &str = "SELECT EXISTS \
     (SELECT 1 FROM backups WHERE database_id IS ?1 AND state = 'running')";

pub(crate) const INSERT_BACKUP: &str = "INSERT INTO backups (id, database_id, name, engine, state, object_key, created_at) \
     VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6)";

pub(crate) const FINISH_BACKUP: &str = "UPDATE backups SET state = ?2, size_bytes = ?3, error = ?4, finished_at = ?5 \
     WHERE id = ?1 AND state = 'running'";

pub(crate) const FAIL_RUNNING_BACKUPS: &str = "UPDATE backups SET state = 'failed', error = 'rakitrad restarted', \
     finished_at = ?1 WHERE state = 'running'";

pub(crate) const BACKUP_RECORD: &str = "SELECT id, database_id, name, engine, state, object_key, size_bytes, error, \
     created_at, finished_at FROM backups WHERE id = ?1";

pub(crate) const BACKUP_RECORDS: &str = "SELECT id, database_id, name, engine, state, object_key, size_bytes, error, \
     created_at, finished_at FROM backups \
     ORDER BY created_at DESC, id DESC LIMIT ?1";

pub(crate) const EXPIRED_BACKUPS: &str = "SELECT id, database_id, name, engine, state, object_key, size_bytes, error, \
     created_at, finished_at FROM backups \
     WHERE database_id IS ?1 AND state = 'stored' \
     ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?2";

pub(crate) const DATABASE_BACKUP_RECORDS: &str = "SELECT id, database_id, name, engine, state, object_key, size_bytes, error, \
     created_at, finished_at FROM backups WHERE database_id IS ?1 \
     ORDER BY created_at DESC, id DESC LIMIT ?2";

pub(crate) const PRUNE_FAILED_BACKUPS: &str = "DELETE FROM backups WHERE id IN \
     (SELECT id FROM backups WHERE database_id IS ?1 AND state = 'failed' \
     ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?2)";

pub(crate) const DELETE_BACKUP_RECORD: &str = "DELETE FROM backups WHERE id = ?1";

pub(crate) const RESTORE_RUNNING: &str =
    "SELECT EXISTS (SELECT 1 FROM restores WHERE database_id = ?1 AND state = 'running')";

pub(crate) const START_RESTORE: &str = "INSERT OR REPLACE INTO restores \
     (database_id, backup_id, state, error, started_at, finished_at) \
     VALUES (?1, ?2, 'running', NULL, ?3, NULL)";

pub(crate) const FINISH_RESTORE: &str = "UPDATE restores SET state = ?2, error = ?3, finished_at = ?4 \
     WHERE database_id = ?1 AND state = 'running'";

pub(crate) const FAIL_RUNNING_RESTORES: &str = "UPDATE restores SET state = 'failed', error = 'rakitrad restarted', \
     finished_at = ?1 WHERE state = 'running'";

pub(crate) const RESTORE: &str = "SELECT backup_id, state, error, started_at, finished_at FROM restores \
     WHERE database_id = ?1";

pub(crate) const DELETE_RESTORE: &str = "DELETE FROM restores WHERE database_id = ?1";

/// The statements the writer runs.
#[cfg(test)]
pub(crate) const WRITES: &[&str] = &[
    SET_BACKUP_TARGET,
    DELETE_BACKUP_TARGET,
    REKEY_BACKUP_TARGET,
    SET_BACKUP_SCHEDULE,
    DELETE_BACKUP_SCHEDULE,
    MARK_BACKUP_SCHEDULE,
    DATABASE_NAME_AND_ENGINE,
    BACKUP_RUNNING,
    INSERT_BACKUP,
    FINISH_BACKUP,
    FAIL_RUNNING_BACKUPS,
    PRUNE_FAILED_BACKUPS,
    DATABASE_BACKUP_RECORDS,
    DELETE_BACKUP_RECORD,
    RESTORE_RUNNING,
    START_RESTORE,
    FINISH_RESTORE,
    FAIL_RUNNING_RESTORES,
    DELETE_RESTORE,
    BACKUP_TARGET,
    BACKUP_TARGET_SEALED,
    BACKUP_RECORD,
    INSERT_GRANT,
    DELETE_GRANT,
    SET_SETTING,
    DELETE_SETTING,
    PANEL_DOMAIN_COUNT,
    APPEND_AUDIT,
    AUDIT_PURGE_RANGE,
    AUDIT_PURGE,
    BACKUP,
    INSERT_SERVER,
    SERVER,
    SERVER_NAME_TAKEN,
    MAIN_SERVER_EXISTS,
    SERVER_HAS_APPS,
    DELETE_SERVER,
    INSERT_CA,
    REPLACE_JOIN_TOKEN,
    JOIN_TOKEN_SERVER,
    DELETE_JOIN_TOKEN,
    DELETE_SERVER_JOIN_TOKENS,
    INSERT_WORKER_CERTIFICATE,
    CERTIFICATE_NOT_AFTER,
    DELETE_SERVER_CERTIFICATES,
    INSERT_WORKER_KEY,
    DELETE_SERVER_KEY,
    DELETE_SERVER_CLEANUP_PORTS,
    DELETE_SERVER_CLEANUPS,
    SERVER_HAS_CERTIFICATE,
    INSERT_PROJECT,
    PROJECT,
    PROJECT_NAME_TAKEN,
    PROJECT_HAS_ENVIRONMENTS,
    DELETE_PROJECT,
    INSERT_ENVIRONMENT,
    ENVIRONMENT,
    ENVIRONMENT_NAME_TAKEN,
    ENVIRONMENT_HAS_APPS,
    DELETE_ENVIRONMENT,
    INSERT_APP,
    SET_APP_IMAGE,
    INSERT_IMAGE_RELEASE,
    IMAGE_RELEASE,
    INSERT_COMPOSE_RELEASE,
    COMPOSE_RELEASE,
    APP,
    APP_NAME_TAKEN,
    DATABASE,
    DATABASES,
    DATABASE_NAME_TAKEN,
    ENVIRONMENT_HAS_DATABASES,
    FREE_DATABASE_PORT,
    DATABASE_SEALED,
    DATABASE_APPS,
    DATABASE_HAS_APPS,
    DATABASE_APP_ATTACHED,
    DATABASE_APP_ENV_NAME,
    DATABASE_KEY_COUNTS,
    DATABASE_KEY_SAMPLES,
    DATABASE_STALE,
    APP_STRICT,
    SERVER_NETWORK_APPS,
    SET_APP_STRICT,
    APP_CONNECTIONS,
    CONNECTION_NAME_TAKEN,
    CONNECTION_COUNT,
    FREE_CONNECTION_PORT,
    INSERT_CONNECTION,
    DELETE_CONNECTION,
    DELETE_APP_CONNECTIONS,
    APP_HAS_CONNECTIONS_TO_IT,
    APP_HAS_DOMAINS,
    DELETE_APP,
    INSERT_RELEASE,
    INSERT_RELEASE_ARG,
    RELEASE,
    RELEASE_ARGS,
    INSERT_SITE_RELEASE,
    SITE_RELEASE_DIR,
    INSERT_RELEASE_HEALTH,
    RELEASE_HEALTH,
    SET_SITE,
    DELETE_SITE,
    APP_SITE,
    DELETE_APP_SITE,
    RELEASE_WENT_LIVE,
    APP_HAS_UNFINISHED_DEPLOYMENTS,
    RELEASES_TO_PRUNE,
    DELETE_RELEASE_ARGS,
    DELETE_RELEASE,
    INSERT_DEPLOYMENT,
    DEPLOYMENT,
    QUEUED_COUNT,
    DEPLOYMENT_AT_WORK,
    NEXT_QUEUED,
    INSERT_RECEIVING_UPLOAD,
    IS_RECEIVING_UPLOAD,
    DELETE_RECEIVING_UPLOAD,
    RECEIVING_UPLOADS,
    DEPLOYMENTS_IN,
    SET_DEPLOYMENT_STATE,
    FINISH_DEPLOYMENT,
    FORGET_DEPLOYMENT_RELEASE,
    RELEASE_BUILT,
    INSERT_INSTANCE,
    FREE_PORT,
    APP_INSTANCE,
    SET_INSTANCE_ROLE,
    DELETE_INSTANCE,
    APP_NAME_CLEANING,
    INSERT_APP_CLEANUP,
    DELETE_APP_CLEANUP,
    INSERT_CLEANUP_PORTS,
    DELETE_CLEANUP_PORTS,
    DELETE_APP_INSTANCES,
    DELETE_APP_DEPLOYMENTS,
    DELETE_APP_RELEASE_ARGS,
    DELETE_APP_RELEASES,
    INSERT_DOMAIN,
    DOMAIN,
    DOMAIN_TAKEN,
    REDIRECT_TARGET,
    DOMAIN_IS_TARGET,
    SET_CERTIFICATE,
    DELETE_CERTIFICATE,
    REKEY_CERTIFICATE,
    SET_ACME_ACCOUNT,
    INSERT_DNS_PROVIDER,
    DELETE_DNS_PROVIDER,
    REKEY_DNS_PROVIDER,
    PUT_SERVER_ITEM,
    INSERT_CONTAINER_ITEM,
    DELETE_CONTAINER_ITEMS,
    STOP_CONTAINER_ITEMS,
    DELETE_SERVER_ITEM,
    REKEY_SERVER_ITEM,
    INSERT_DATABASE,
    SET_DATABASE_READY,
    DELETE_DATABASE,
    INSERT_DATABASE_APP,
    DELETE_DATABASE_APP,
    DELETE_APP_DATABASES,
    REKEY_DATABASE,
    SET_CERTIFICATE_ATTEMPT,
    END_CERTIFICATE_WAIT,
    DELETE_CERTIFICATE_ATTEMPT,
    INSERT_ACME_ORDER,
    PRUNE_ACME_ORDERS,
    DELETE_DOMAIN,
    DOMAIN_COUNT,
    APP_HAS_ENV_VARS,
    ENV_VAR,
    APP_ENV_VARS_FULL,
    ENV_TOTAL_OTHERS,
    ENV_VALUE_LEN,
    INSERT_ENV_VAR,
    UPDATE_ENV_VAR,
    DELETE_ENV_VAR,
    GIT_SOURCE,
    SET_GIT_SOURCE,
    DELETE_GIT_SOURCE,
    GIT_SOURCE_URL,
    GIT_TOKEN,
    SET_GIT_TOKEN,
    DELETE_GIT_TOKEN,
    REKEY_GIT_TOKEN,
    GIT_WEBHOOK_EXISTS,
    SET_GIT_WEBHOOK,
    DELETE_GIT_WEBHOOK,
    REKEY_GIT_WEBHOOK,
    INSERT_WEBHOOK_DELIVERY,
    LAST_QUEUED_GIT_DEPLOYMENT,
    PURGE_WEBHOOK_DELIVERIES,
    DELETE_APP_WEBHOOK_DELIVERIES,
    REKEY_ENV_VAR,
    INSERT_USER,
    USERNAME_TAKEN,
    ANY_USER,
    USER,
    DELETE_CREDENTIALS,
    DELETE_USER,
    LAST_OWNER,
    SET_CREDENTIAL,
    SET_TOTP,
    INSERT_RECOVERY,
    DELETE_KIND,
    USE_TOTP_STEP,
    USE_RECOVERY,
    REKEY_TOTP,
    INSERT_SESSION,
    DELETE_DEAD_SESSIONS_OF,
    EVICT_SESSIONS,
    TOUCH_SESSION,
    INSERT_ROTATED_SESSION,
    DELETE_SESSION,
    DELETE_SESSIONS_OF,
    API_TOKENS_OF,
    API_TOKEN,
    API_TOKEN_BY_HASH,
    INSERT_API_TOKEN,
    DELETE_API_TOKEN,
    DELETE_API_TOKENS_OF,
    DELETE_EXPIRED_API_TOKENS_OF,
    API_TOKEN_NAMED,
    API_TOKEN_COUNT,
    TOUCH_API_TOKEN,
    PURGE_SESSIONS,
    SUDO_SESSION,
    DELETE_GOOD_SESSION,
    HAS_SECOND_FACTOR,
    PASSKEYS_OF,
    PASSKEY,
    PASSKEY_BY_CREDENTIAL,
    PASSKEY_NAMED,
    PASSKEY_STORED,
    PASSKEY_OWNED,
    INSERT_PASSKEY,
    DELETE_PASSKEY,
    DELETE_PASSKEYS_OF,
    USE_PASSKEY,
    IN_SUDO,
    APP,
    ENV_VALUE,
];

/// The statements the readers run.
#[cfg(test)]
pub(crate) const READS: &[&str] = &[
    BACKUP_TARGET,
    BACKUP_TARGET_SEALED,
    BACKUP_SCHEDULE,
    DUE_BACKUPS,
    BACKUP_RECORD,
    BACKUP_RECORDS,
    EXPIRED_BACKUPS,
    GRANTS_OF_USER,
    GRANTS_OF_PROJECT,
    GRANTS_OF_ENVIRONMENT,
    PROJECT_ROLES,
    ENVIRONMENT_ROLES,
    GET_SETTING,
    AUDIT_AFTER,
    SCHEMA_VERSION,
    SERVER,
    SERVERS,
    CA,
    JOIN_TOKEN_SERVER,
    WORKER_KEY,
    SERVER_ENV_VALUES,
    CERTIFICATE_SERVER,
    WORKERS,
    PROJECT,
    PROJECTS,
    ENVIRONMENT,
    ENVIRONMENTS,
    APP,
    APP_BY_NAME,
    APP_STRICT,
    APP_CONNECTIONS,
    APPS,
    DOMAIN,
    DOMAINS,
    WILDCARD_DOMAIN,
    CERTIFICATES,
    CERTIFICATE,
    CERTIFICATE_KEY_COUNTS,
    CERTIFICATE_KEY_SAMPLES,
    CERTIFICATE_STALE,
    ACME_ACCOUNT,
    DNS_PROVIDER_NAME_TAKEN,
    DNS_PROVIDER_COUNT,
    DNS_PROVIDERS,
    DNS_PROVIDER_CREDENTIALS,
    DNS_PROVIDER_BY_NAME,
    DNS_PROVIDER_KEY_COUNTS,
    DNS_PROVIDER_KEY_SAMPLES,
    DNS_PROVIDER_STALE,
    SERVER_ITEM_COUNT,
    CONTAINER_ITEMS,
    SERVER_ITEM_USERS,
    SERVER_ITEMS,
    SERVER_ITEM_VALUE,
    SERVER_ITEM_KEY_COUNTS,
    SERVER_ITEM_KEY_SAMPLES,
    SERVER_ITEM_STALE,
    CERTIFICATE_ATTEMPT,
    ACME_CANDIDATES,
    APP_CERTIFICATES,
    DOMAIN_CERTIFICATE,
    COUNT_ACME_ORDERS,
    ENV_VARS,
    ENV_VALUE,
    ENV_VALUES,
    ENV_TOTAL,
    GIT_SOURCE,
    GIT_TOKEN,
    GIT_TOKEN_KEY_COUNTS,
    GIT_TOKEN_KEY_SAMPLES,
    GIT_TOKEN_STALE,
    GIT_WEBHOOK,
    GIT_WEBHOOK_KEY_COUNTS,
    GIT_WEBHOOK_KEY_SAMPLES,
    GIT_WEBHOOK_STALE,
    ENV_KEY_COUNTS,
    ENV_STALE,
    ENV_KEY_SAMPLES,
    USER,
    USER_BY_NAME,
    SIGN_IN,
    USERS,
    CREDENTIAL,
    RECOVERY_CODES,
    TOTP_KEY_COUNTS,
    TOTP_KEY_SAMPLES,
    TOTP_STALE,
    TOTP_WITHOUT_RECOVERY,
    SESSION_BY_TOKEN,
    SESSION,
    SESSIONS_OF,
    RELEASE,
    RELEASES,
    RELEASE_ARGS,
    APP_CLEANUPS,
    LIVE_RELEASE_OF,
    DEPLOYMENT,
    DEPLOYMENTS,
    DEPLOYMENTS_IN,
    SERVER_NETWORK_APPS,
    INSTANCES,
];

// The internal CA and the workers that join it (migration 0021, ADR 0026).

pub(crate) const CA: &str = "SELECT certificate_pem, key_id, sealed_key FROM ca WHERE id = 1";

pub(crate) const INSERT_CA: &str = "INSERT OR IGNORE INTO ca \
     (id, certificate_pem, sealed_key, key_id, created_at) VALUES (1, ?1, ?2, ?3, ?4)";

pub(crate) const REPLACE_JOIN_TOKEN: &str = "INSERT OR REPLACE INTO join_tokens \
     (server_id, token_hash, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)";

pub(crate) const JOIN_TOKEN_SERVER: &str = "SELECT s.id, s.name, s.role, s.created_at \
     FROM join_tokens t JOIN servers s ON s.id = t.server_id \
     WHERE t.token_hash = ?1 AND t.expires_at > ?2";

pub(crate) const DELETE_JOIN_TOKEN: &str =
    "DELETE FROM join_tokens WHERE token_hash = ?1 AND expires_at > ?2";

pub(crate) const DELETE_SERVER_JOIN_TOKENS: &str = "DELETE FROM join_tokens WHERE server_id = ?1";

pub(crate) const INSERT_WORKER_CERTIFICATE: &str = "INSERT INTO worker_certificates \
     (serial, server_id, issued_at, not_after) VALUES (?1, ?2, ?3, ?4)";

pub(crate) const CERTIFICATE_NOT_AFTER: &str =
    "SELECT not_after FROM worker_certificates WHERE serial = ?1 AND revoked_at IS NULL";

pub(crate) const DELETE_SERVER_CERTIFICATES: &str =
    "DELETE FROM worker_certificates WHERE server_id = ?1";

pub(crate) const INSERT_WORKER_KEY: &str = "INSERT INTO worker_keys \
     (server_id, public_key, created_at) VALUES (?1, ?2, ?3)";

pub(crate) const DELETE_SERVER_KEY: &str = "DELETE FROM worker_keys WHERE server_id = ?1";

pub(crate) const WORKER_KEY: &str = "SELECT public_key FROM worker_keys WHERE server_id = ?1";

pub(crate) const SERVER_ENV_VALUES: &str = "SELECT e.app_id, e.name, e.key_id, e.value \
     FROM env_vars e JOIN apps a ON a.id = e.app_id \
     WHERE a.server_id = ?1 ORDER BY e.app_id, e.name";

pub(crate) const SERVER_HAS_CERTIFICATE: &str = "SELECT EXISTS (SELECT 1 \
     FROM worker_certificates WHERE server_id = ?1 AND revoked_at IS NULL AND not_after > ?2)";

pub(crate) const CERTIFICATE_SERVER: &str = "SELECT s.id, s.name, s.role, s.created_at \
     FROM worker_certificates c JOIN servers s ON s.id = c.server_id \
     WHERE c.serial = ?1 AND c.revoked_at IS NULL AND c.not_after > ?2";

pub(crate) const WORKERS: &str = "SELECT s.id, s.name, s.role, s.created_at, \
     (SELECT max(c.not_after) FROM worker_certificates c WHERE c.server_id = s.id \
        AND c.revoked_at IS NULL AND c.not_after > ?1), \
     (SELECT t.expires_at FROM join_tokens t WHERE t.server_id = s.id AND t.expires_at > ?1) \
     FROM servers s WHERE s.role = 'worker' ORDER BY s.name";

//! The audit log (step 2.5f): read a page at a time, oldest first. Any
//! signed-in user may read it (`Read`); the caller and its permit are
//! checked before the query is read.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use rakitra_api::{AuditEventInfo, AuditEvents, DEFAULT_AUDIT_LIMIT, ErrorCode, MAX_AUDIT_LIMIT};
use rakitra_db::{AuditEvent, DbError};
use tracing::error;

use super::{App, answer, failure};
use crate::access::{Authorized, Peer, ops};

/// The page a `GET /v1/audit` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Page {
    after: i64,
    limit: u32,
}

/// The page `query` asks for, or `None` when it holds anything but
/// `after` (a whole number, 0 or more) and `limit` (1 to
/// [`MAX_AUDIT_LIMIT`]), each at most once, between single `&`s. An empty
/// query, a bare `?`, asks for the defaults.
fn page(query: Option<&str>) -> Option<Page> {
    let (mut after, mut limit) = (None, None);
    let pairs = query
        .filter(|query| !query.is_empty())
        .map(|query| query.split('&'));
    for pair in pairs.into_iter().flatten() {
        let (key, value) = pair.split_once('=')?;
        let slot = match key {
            "after" => &mut after,
            "limit" => &mut limit,
            _ => return None,
        };
        // Only plain digits: no sign, no space, no escape.
        if slot.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = Some(value);
    }
    let after = after.map_or(Some(0), |text| text.parse::<i64>().ok())?;
    let limit = limit.map_or(Some(DEFAULT_AUDIT_LIMIT), |text| text.parse::<u32>().ok())?;
    (1..=MAX_AUDIT_LIMIT)
        .contains(&limit)
        .then_some(Page { after, limit })
}

/// `GET /v1/audit`.
pub(super) async fn events(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::Read);
    let Some(page) = page(uri.query()) else {
        return failure(ErrorCode::BadRequest);
    };
    listed(read(&app, permit, page).await)
}

/// The answer for the events read, or for a log that did not read.
fn listed(found: Result<Vec<AuditEvent>, DbError>) -> Response {
    match found {
        Ok(events) => answer(
            StatusCode::OK,
            &AuditEvents {
                events: events.into_iter().map(event_info).collect(),
            },
        ),
        Err(cause) => {
            error!(error = %cause, "reading the audit log failed");
            failure(ErrorCode::Internal)
        }
    }
}

/// The events of `page`.
async fn read(
    app: &App,
    _permit: Authorized<'_, ops::Read>,
    page: Page,
) -> Result<Vec<AuditEvent>, DbError> {
    app.database.audit_events(page.after, page.limit).await
}

/// An audit event, as the API shows it.
fn event_info(event: AuditEvent) -> AuditEventInfo {
    AuditEventInfo {
        seq: event.seq,
        id: event.id.to_string(),
        at_unix_ms: event.at_unix_ms,
        actor: event.actor,
        action: event.action,
        target: event.target,
        source: event.source,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_api::AUDIT_PATH;
    use rakitra_db::{Actor, MAX_AUDIT_PAGE};

    use super::super::session::tests::{bearer, error_json, fixture, parts};
    use super::super::tests::assert_error;
    use super::*;

    #[test]
    fn a_page_is_after_and_limit_and_nothing_else() {
        rakitra_testkit::log::init();
        let page_of = |query: Option<&str>| page(query);

        assert_eq!(
            page_of(None),
            Some(Page {
                after: 0,
                limit: 100
            })
        );
        assert_eq!(
            page_of(Some("")),
            Some(Page {
                after: 0,
                limit: 100
            })
        );
        assert_eq!(
            page_of(Some("after=7&limit=1000")),
            Some(Page {
                after: 7,
                limit: 1000
            })
        );
        assert_eq!(page_of(Some("limit=1")), Some(Page { after: 0, limit: 1 }));
        assert_eq!(
            page_of(Some("after=9223372036854775807")),
            Some(Page {
                after: i64::MAX,
                limit: 100
            })
        );
        for refused in [
            "limit=0",
            "limit=1001",
            "limit=4294967296",
            "after=-1",
            "after=+1",
            "after=9223372036854775808",
            "after=",
            "after",
            "after=1&after=2",
            "after=%31",
            "after=1 ",
            "since=1",
            "after=1&x=",
            "&",
            "after=1&&limit=2",
            "after=1&",
            "&after=1",
        ] {
            assert_eq!(page_of(Some(refused)), None, "{refused}");
        }
    }

    #[test]
    fn the_api_pages_as_far_as_the_database_reads() {
        rakitra_testkit::log::init();
        assert_eq!(MAX_AUDIT_LIMIT, MAX_AUDIT_PAGE);
    }

    #[tokio::test]
    async fn a_user_reads_the_log_a_page_at_a_time() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let actor = Actor::new("owner", "socket").unwrap();
        for name in ["one", "two", "three"] {
            f.app
                .database
                .create_project(&actor, &name.parse().unwrap())
                .await
                .unwrap();
        }
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let all = f.send("GET", AUDIT_PATH, &auth, None).await;
        let body = all.json();
        let events = body["events"].as_array().unwrap();
        let first = events[0]["seq"].as_i64().unwrap();
        let page = f
            .send(
                "GET",
                &format!("{AUDIT_PATH}?after={first}&limit=1"),
                &auth,
                None,
            )
            .await;
        let past = f
            .send("GET", &format!("{AUDIT_PATH}?after=1000000"), &auth, None)
            .await;
        let bad = f
            .send("GET", &format!("{AUDIT_PATH}?limit=0"), &auth, None)
            .await;
        let anonymous = f.send("GET", AUDIT_PATH, &[], None).await;

        assert_eq!(all.status, 200, "{all:?}");
        let actions: Vec<&str> = events
            .iter()
            .map(|event| event["action"].as_str().unwrap())
            .collect();
        // ops's creation, the three projects, then the sign-in.
        assert_eq!(
            actions,
            [
                "user.create",
                "project.create",
                "project.create",
                "project.create",
                "user.sign_in"
            ]
        );
        assert_eq!(
            events[1]["target"].as_str().unwrap().split(' ').next(),
            Some("one")
        );
        assert_eq!(events[1]["actor"], "owner");
        let paged = page.json();
        let paged = paged["events"].as_array().unwrap();
        assert_eq!(paged.len(), 1);
        assert_eq!(paged[0], events[1]);
        assert_eq!(past.json(), serde_json::json!({"events": []}));
        assert_error(&bad, ErrorCode::BadRequest);
        assert_error(&anonymous, ErrorCode::Unauthorized);
    }

    #[tokio::test]
    async fn a_log_that_does_not_read_is_an_internal_error() {
        rakitra_testkit::log::init();
        let corrupt = DbError::Corrupt {
            what: "audit event id",
        };

        let (status, _, body) = parts(listed(Err(corrupt))).await;

        assert_eq!(status, 500);
        assert_eq!(body, error_json(ErrorCode::Internal));
    }
}

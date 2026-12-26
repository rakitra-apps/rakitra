//! An HTTP client for tests: answers from a script and records what it was asked.

use std::collections::VecDeque;
use std::sync::Mutex;

use crate::{BoxFuture, Http, HttpError, HttpRequest, HttpResponse};

/// Answers each call with the next scripted outcome and keeps the requests.
#[derive(Default)]
pub struct FakeHttp {
    script: Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
    seen: Mutex<Vec<HttpRequest>>,
}

impl FakeHttp {
    /// A client with nothing scripted: every call fails to connect.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues an answer with `status` and a JSON `body`.
    #[must_use]
    pub fn reply(self, status: u16, body: &str) -> Self {
        self.push(Ok(HttpResponse {
            status,
            body: body.as_bytes().to_vec(),
        }))
    }

    /// Queues a call that fails with `error`.
    #[must_use]
    pub fn fail(self, error: HttpError) -> Self {
        self.push(Err(error))
    }

    fn push(self, outcome: Result<HttpResponse, HttpError>) -> Self {
        self.script
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(outcome);
        self
    }

    /// The requests made so far, oldest first.
    #[must_use]
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.seen.lock().map_or_default(|seen| seen.clone())
    }
}

impl Http for FakeHttp {
    fn call(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, HttpError>> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request);
        let next = self
            .script
            .lock()
            .ok()
            .and_then(|mut script| script.pop_front())
            .unwrap_or(Err(HttpError::Connect));
        Box::pin(async move { next })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn request() -> HttpRequest {
        HttpRequest {
            method: crate::Method::Get,
            host: "example.com".to_owned(),
            target: "/".to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_queued_failure_comes_back_as_it_was_queued() {
        let http = FakeHttp::new()
            .fail(HttpError::Timeout)
            .reply(204, "")
            .fail(HttpError::TooLarge);
        assert_eq!(http.call(request()).await, Err(HttpError::Timeout));
        assert_eq!(http.call(request()).await.unwrap().status, 204);
        assert_eq!(http.call(request()).await, Err(HttpError::TooLarge));
        // Nothing queued: the connection fails.
        assert_eq!(http.call(request()).await, Err(HttpError::Connect));
    }
}

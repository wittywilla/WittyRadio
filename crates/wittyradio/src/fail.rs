// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What a route or a command answers when it refuses: a status and the words a person reads. No
//! message names an address, a path or a key, because a station's or a feed's address can be a
//! password.

use serde_json::{Value, json};
use witty::{
    Problem,
    web::{IntoResponse, Response},
};

/// A refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    /// The HTTP status.
    pub status: u16,
    /// What is shown to the person.
    pub message: String,
    /// A `Retry-After`, in seconds, for a refusal that passes.
    pub retry_after: Option<u32>,
}

impl Fail {
    /// A refusal with a status and its message.
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), retry_after: None }
    }

    /// The problem it stands for.
    pub fn problem(&self) -> Problem {
        let title = match self.status {
            400 => "That can't be done as asked",
            401 => "Sign in first",
            403 => "Not allowed",
            404 => "Not found",
            409 => "That can't be done now",
            502 => "The other end didn't do it",
            503 => "Not available",
            _ => "That didn't work",
        };
        Problem::new(self.status, &format!("WRD{}", self.status), title, self.message.clone())
    }

    /// The body as it is written: the host's problem document with the same words in `error`.
    pub fn body(&self) -> Value {
        let mut v = serde_json::to_value(self.problem()).unwrap_or_else(|_| json!({}));
        if let Some(o) = v.as_object_mut() {
            o.insert("error".into(), json!(self.message));
        }
        v
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.status)
    }
}

impl std::error::Error for Fail {}

/// The server said no or couldn't, which a person is told in one sentence (the details are the
/// server's to log).
impl From<Problem> for Fail {
    fn from(p: Problem) -> Self {
        match p.status {
            404 => Fail::new(404, "not found"),
            403 => Fail::new(403, "The server doesn't let WittyRadio do that."),
            _ => Fail::new(502, "The server couldn't be asked just now. Try again in a moment."),
        }
    }
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        use witty::web::header::{CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER};
        let status = witty::web::StatusCode::from_u16(self.status).unwrap_or(witty::web::StatusCode::INTERNAL_SERVER_ERROR);
        let mut r = (status, serde_json::to_vec(&self.body()).unwrap_or_default()).into_response();
        let h = r.headers_mut();
        h.insert(CONTENT_TYPE, "application/problem+json".parse().expect("a header value"));
        h.insert(CACHE_CONTROL, "no-store".parse().expect("a header value"));
        if let Some(s) = self.retry_after {
            h.insert(RETRY_AFTER, s.to_string().parse().expect("a header value"));
        }
        r
    }
}

/// Most things that can fail here do so with a [`Fail`].
pub type Res<T> = Result<T, Fail>;

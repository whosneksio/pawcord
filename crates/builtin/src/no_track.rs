use http::{Method, StatusCode};
use pawcord_plugin_api::{
    ApiRequest, HttpAction, Interests, Plugin, Route, async_trait, empty_response,
};
use serde::Deserialize;

/// Answers analytics, metrics and forwarded crash reports here. Reports that go straight to a
/// `sentry.io` host don't pass the proxy; the payload stops them (`reports.rs`).
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NoTrack {}

#[async_trait]
impl Plugin for NoTrack {
    fn name(&self) -> &'static str {
        "NoTrack"
    }

    fn interests(&self) -> Interests {
        Interests {
            requests: vec![
                Route::new(Method::POST, "/science"),
                Route::new(Method::POST, "/track"),
                Route::new(Method::POST, "/metrics/**"),
                Route::any("/error-reporting-proxy/**"),
            ],
            ..Interests::default()
        }
    }

    async fn on_request(&self, _: &mut ApiRequest) -> HttpAction {
        HttpAction::RespondLocally(empty_response(StatusCode::NO_CONTENT))
    }
}

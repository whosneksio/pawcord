use http::{Method, StatusCode};
use pawcord_plugin_api::{
    ApiRequest, HttpAction, Interests, Plugin, Route, async_trait, empty_response,
};
use serde::Deserialize;

/// Keeps "is typing" on this PC.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SilentTyping {
    /// Channel ids where others still see it.
    show_in: Vec<String>,
}

#[async_trait]
impl Plugin for SilentTyping {
    fn name(&self) -> &'static str {
        "SilentTyping"
    }

    fn interests(&self) -> Interests {
        Interests {
            requests: vec![Route::new(Method::POST, "/channels/*/typing")],
            ..Interests::default()
        }
    }

    async fn on_request(&self, request: &mut ApiRequest) -> HttpAction {
        let channel = request.segments().nth(1).unwrap_or_default();
        if self.show_in.iter().any(|shown| shown == channel) {
            return HttpAction::Allow;
        }
        HttpAction::RespondLocally(empty_response(StatusCode::NO_CONTENT))
    }
}

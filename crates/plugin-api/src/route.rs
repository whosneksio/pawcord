use http::Method;

/// A method and a path pattern. `*` matches one segment, and a final `**` any number, also none.
#[derive(Debug, Clone)]
pub struct Route {
    method: Option<Method>,
    pattern: &'static str,
    body: bool,
}

impl Route {
    /// The pattern leaves out `/api/v9`: `/channels/*/typing`.
    pub const fn new(method: Method, pattern: &'static str) -> Self {
        Self {
            method: Some(method),
            pattern,
            body: false,
        }
    }

    pub const fn any(pattern: &'static str) -> Self {
        Self {
            method: None,
            pattern,
            body: false,
        }
    }

    /// Has the proxy read the request's body first, instead of streaming it.
    pub const fn with_body(mut self) -> Self {
        self.body = true;
        self
    }

    pub fn wants_body(&self) -> bool {
        self.body
    }

    pub fn matches(&self, method: &Method, path: &str) -> bool {
        if self.method.as_ref().is_some_and(|wanted| wanted != method) {
            return false;
        }
        let mut parts = path.trim_end_matches('/').split('/');
        for wanted in self.pattern.split('/') {
            if wanted == "**" {
                return true;
            }
            match parts.next() {
                Some(part) if wanted == part || (wanted == "*" && !part.is_empty()) => {}
                _ => return false,
            }
        }
        parts.next().is_none()
    }
}

/// The part after `/api` and the version, or `None` if the path is not the API's.
pub fn api_path(path: &str) -> Option<&str> {
    let rest = path
        .strip_prefix("/api")
        .filter(|rest| rest.starts_with('/'))?;
    let Some(versioned) = rest.strip_prefix("/v") else {
        return Some(rest);
    };
    let digits = versioned.bytes().take_while(u8::is_ascii_digit).count();
    let after = &versioned[digits..];
    if digits > 0 && after.starts_with('/') {
        Some(after)
    } else {
        Some(rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_cut_off() {
        assert_eq!(api_path("/api/v9/science"), Some("/science"));
        assert_eq!(
            api_path("/api/v10/channels/1/typing"),
            Some("/channels/1/typing")
        );
        assert_eq!(api_path("/api/science"), Some("/science"));
        assert_eq!(api_path("/api/voice/regions"), Some("/voice/regions"));
        assert_eq!(api_path("/apiary/v9/x"), None);
        assert_eq!(api_path("/login"), None);
    }

    #[test]
    fn patterns() {
        let typing = Route::new(Method::POST, "/channels/*/typing");
        assert!(typing.matches(&Method::POST, "/channels/1/typing"));
        assert!(typing.matches(&Method::POST, "/channels/1/typing/"));
        assert!(!typing.matches(&Method::GET, "/channels/1/typing"));
        assert!(!typing.matches(&Method::POST, "/channels/1/2/typing"));
        assert!(!typing.matches(&Method::POST, "/channels//typing"));
        assert!(!typing.matches(&Method::POST, "/channels/1/typing/more"));
        let metrics = Route::any("/metrics/**");
        assert!(metrics.matches(&Method::POST, "/metrics"));
        assert!(metrics.matches(&Method::POST, "/metrics/v2/x"));
        assert!(!metrics.matches(&Method::POST, "/metricsx"));
    }
}

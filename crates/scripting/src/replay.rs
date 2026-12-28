//! What a plugin is called for, one JSON object per line: recorded while Phoenix runs, and played to the plugin
//! again without it.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use http::header;
use http::{HeaderMap, HeaderValue, Method};
use pawcord_plugin_api::{
    ApiRequest, ClientOp, DispatchEvent, GatewayAction, HttpAction, Interests, Plugin, Value,
    async_trait,
};
use serde::{Deserialize, Serialize};

use crate::secrets;

/// In the plugin's folder.
pub const REPLAY_FILE: &str = "replay.jsonl";
/// Of a recording, in bytes.
const LARGEST: u64 = 10 << 20;
/// Played if a plugin has no recording.
const SAMPLES: &str = include_str!("samples.jsonl");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Step {
    Request {
        method: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default)]
        json: Value,
    },
    Response {
        method: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        body: Value,
    },
    Event {
        name: String,
        data: Value,
    },
    Op {
        op: u64,
        data: Value,
    },
}

/// What a plugin made of a step.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Allow,
    Drop,
    /// The step as it goes on.
    Modify(Step),
    Respond(u16, String),
}

/// Empty lines, and those that start with `//`, are left out.
pub fn read(text: &str) -> Result<Vec<Step>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty() && !line.trim_start().starts_with("//"))
        .map(|(number, line)| {
            serde_json::from_str(line).map_err(|error| format!("line {}: {error}", number + 1))
        })
        .collect()
}

/// Made-up ones of the common kinds.
pub fn samples() -> Vec<Step> {
    read(SAMPLES).unwrap_or_default()
}

fn request(method: &str, path: &str, query: Option<&str>, json: &Value) -> Option<ApiRequest> {
    let mut headers = HeaderMap::new();
    let body = if json.is_null() {
        String::new()
    } else {
        let kind = HeaderValue::from_static("application/json");
        headers.insert(header::CONTENT_TYPE, kind);
        json.to_string()
    };
    Some(ApiRequest {
        method: Method::from_bytes(method.as_bytes()).ok()?,
        host: "discord.com".to_owned(),
        path: path.to_owned(),
        query: query.map(str::to_owned),
        headers,
        body: body.into(),
    })
}

fn answered(response: &http::Response<bytes::Bytes>) -> Outcome {
    let body = String::from_utf8_lossy(response.body()).into_owned();
    Outcome::Respond(response.status().as_u16(), body)
}

impl Step {
    /// Short, for a line of its own.
    pub fn title(&self) -> String {
        match self {
            Self::Request { method, path, .. } => format!("request {method} {path}"),
            Self::Response { method, path, .. } => format!("response {method} {path}"),
            Self::Event { name, .. } => format!("event {name}"),
            Self::Op { op, .. } => format!("op {op}"),
        }
    }

    /// What it is about, without its name and place.
    pub fn content(&self) -> &Value {
        match self {
            Self::Request { json, .. } => json,
            Self::Response { body, .. } => body,
            Self::Event { data, .. } | Self::Op { data, .. } => data,
        }
    }

    pub fn is_for(&self, interests: &Interests) -> bool {
        let among = |routes: &[pawcord_plugin_api::Route], method: &str, path: &str| {
            Method::from_bytes(method.as_bytes())
                .is_ok_and(|method| routes.iter().any(|route| route.matches(&method, path)))
        };
        match self {
            Self::Request { method, path, .. } => among(&interests.requests, method, path),
            Self::Response { method, path, .. } => among(&interests.responses, method, path),
            Self::Event { name, .. } => interests.events.contains(&name.as_str()),
            Self::Op { op, .. } => interests.client_ops.contains(op),
        }
    }

    /// Calls the plugin as the proxy would.
    pub async fn play(&self, plugin: &dyn Plugin) -> Outcome {
        let gateway = |action, changed: Step| match action {
            GatewayAction::Drop => Outcome::Drop,
            GatewayAction::Modify => Outcome::Modify(changed),
            // Scripts can't defer.
            GatewayAction::Allow | GatewayAction::Defer(_) => Outcome::Allow,
        };
        match self {
            Self::Request {
                method,
                path,
                query,
                json,
            } => {
                let Some(mut asked) = request(method, path, query.as_deref(), json) else {
                    return Outcome::Allow;
                };
                match plugin.on_request(&mut asked).await {
                    HttpAction::Allow => Outcome::Allow,
                    HttpAction::Drop => Outcome::Drop,
                    HttpAction::RespondLocally(response) => answered(&response),
                    HttpAction::Modify => Outcome::Modify(Self::Request {
                        method: method.clone(),
                        path: path.clone(),
                        query: asked.query,
                        json: serde_json::from_slice(&asked.body).unwrap_or_default(),
                    }),
                }
            }
            Self::Response {
                method,
                path,
                query,
                body,
            } => {
                let Some(asked) = request(method, path, query.as_deref(), &Value::Null) else {
                    return Outcome::Allow;
                };
                let mut body = body.clone();
                match plugin.on_response(&asked, &mut body).await {
                    HttpAction::Allow => Outcome::Allow,
                    HttpAction::Drop => Outcome::Drop,
                    HttpAction::RespondLocally(response) => answered(&response),
                    HttpAction::Modify => Outcome::Modify(Self::Response {
                        method: method.clone(),
                        path: path.clone(),
                        query: query.clone(),
                        body,
                    }),
                }
            }
            Self::Event { name, data } => {
                let (name, data) = (name.clone(), data.clone());
                let mut event = DispatchEvent { name, data };
                let action = plugin.on_dispatch(&mut event);
                let DispatchEvent { name, data } = event;
                gateway(action, Self::Event { name, data })
            }
            Self::Op { op, data } => {
                let (op, data) = (*op, data.clone());
                let mut message = ClientOp { op, data };
                let action = plugin.on_client_op(&mut message);
                gateway(
                    action,
                    Self::Op {
                        op,
                        data: message.data,
                    },
                )
            }
        }
    }
}

/// Writes down what a plugin would be called for. Changes nothing, and never has what could log in as the
/// user, not even for a plugin with unsafe access.
pub struct Recorder {
    interests: Interests,
    file: Mutex<(File, u64)>,
}

impl Recorder {
    /// For the plugin in this folder, which gets the file too. A recording that is there already goes on.
    pub fn new(folder: &Path) -> Result<Self, String> {
        let mut interests = crate::plugin::read_manifest(folder)?.interests();
        interests
            .events
            .retain(|name| !secrets::is_session_event(name));
        interests
            .client_ops
            .retain(|op| !secrets::is_session_op(*op));
        let file = folder.join(REPLAY_FILE);
        let open = || -> io::Result<_> {
            let file = OpenOptions::new().create(true).append(true).open(&file)?;
            let size = file.metadata()?.len();
            Ok((file, size))
        };
        let file =
            open().map_err(|error| format!("could not write {}: {error}", file.display()))?;
        Ok(Self {
            interests,
            file: Mutex::new(file),
        })
    }

    fn file(&self) -> MutexGuard<'_, (File, u64)> {
        self.file
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
    }

    fn write(&self, step: &Step) {
        let Ok(mut line) = serde_json::to_vec(step) else {
            return;
        };
        line.push(b'\n');
        let (file, size) = &mut *self.file();
        if *size >= LARGEST {
            return;
        }
        *size += line.len() as u64;
        if let Err(error) = file.write_all(&line) {
            tracing::warn!(%error, "the recording ends here");
            *size = LARGEST;
        } else if *size >= LARGEST {
            tracing::warn!("the recording has 10 MB, and ends here");
        }
    }
}

fn open(value: &Value) -> Value {
    let mut value = value.clone();
    secrets::redact(&mut value);
    value
}

fn open_query(request: &ApiRequest) -> Option<String> {
    let query = request.query.clone()?;
    (!secrets::has_secret_query(&query)).then_some(query)
}

#[async_trait]
impl Plugin for Recorder {
    /// No plugin of the user's can have a space in its id.
    fn name(&self) -> &'static str {
        "recorder for plugins"
    }

    fn interests(&self) -> Interests {
        self.interests.clone()
    }

    async fn on_request(&self, request: &mut ApiRequest) -> HttpAction {
        if !secrets::is_private_path(&request.path) {
            self.write(&Step::Request {
                method: request.method.to_string(),
                path: secrets::open_path(&request.path),
                query: open_query(request),
                json: open(&serde_json::from_slice(&request.body).unwrap_or_default()),
            });
        }
        HttpAction::Allow
    }

    async fn on_response(&self, request: &ApiRequest, body: &mut Value) -> HttpAction {
        if !secrets::is_private_path(&request.path) {
            self.write(&Step::Response {
                method: request.method.to_string(),
                path: secrets::open_path(&request.path),
                query: open_query(request),
                body: open(body),
            });
        }
        HttpAction::Allow
    }

    fn on_dispatch(&self, event: &mut DispatchEvent) -> GatewayAction {
        self.write(&Step::Event {
            name: event.name.clone(),
            data: open(&event.data),
        });
        GatewayAction::Allow
    }

    fn on_client_op(&self, op: &mut ClientOp) -> GatewayAction {
        self.write(&Step::Op {
            op: op.op,
            data: open(&op.data),
        });
        GatewayAction::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_samples_are_valid() {
        assert!(read(SAMPLES).unwrap().len() >= 10);
        assert!(read("\n// a note\n").unwrap().is_empty());
        assert!(read("\n{}").unwrap_err().starts_with("line 2"));
    }
}

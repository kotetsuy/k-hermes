use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const LIMIT: usize = 3;
#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub profile: String,
    pub conditions: Value,
    pub metric: String,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub mock_values: [f64; LIMIT],
    #[serde(default)]
    pub delay_ms: u64,
}

pub fn valid_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
}

impl Profile {
    pub fn valid(&self) -> bool {
        valid_id(&self.profile)
            && valid_id(&self.metric)
            && (self.minimum.is_some() != self.maximum.is_some())
            && self.conditions.is_object()
            && [
                "model",
                "input",
                "batch_size",
                "warmup",
                "measurement",
                "aggregation",
                "correctness",
            ]
            .iter()
            .all(|key| {
                self.conditions[*key]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
            })
            && self.conditions.to_string().len() <= 2048
    }
}
pub const FILE: &str = "benchmark.json";

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u8,
    pub run_id: String,
    pub request_id: String,
    pub commit: String,
    pub profile: String,
    pub timeout_sec: u64,
}

impl Request {
    pub fn valid(&self) -> bool {
        self.version == 1
            && valid_id(&self.profile)
            && (1..=600).contains(&self.timeout_sec)
            && valid_id(&self.run_id)
            && valid_id(&self.request_id)
            && matches!(self.commit.len(), 40 | 64)
            && self
                .commit
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }
}

pub fn benchmark_fields() -> Value {
    let id = json!({"type":"string","pattern":"^[a-z0-9_-]{1,64}$"});
    json!({
            "version":{"const":1,"type":"integer"},"request_id":id,"run_id":id,
            "profile":id,
            "timeout_sec":{"type":"integer","minimum":1,"maximum":600},
            "commit":{"type":"string","pattern":"^[a-f0-9]{40}([a-f0-9]{24})?$"}})
}

pub fn tools() -> Value {
    let id = json!({"type":"string","pattern":"^[a-z0-9_-]{1,64}$"});
    let task = json!({"task_id":id});
    let mut tools = vec![];
    for (name, desc, props) in [
        (
            "host_capabilities",
            "Mock Host settings and run statistics",
            json!({}),
        ),
        (
            "host_benchmark",
            "Submit a mock benchmark. Retry only retryable runs with a new commit and request_id.",
            benchmark_fields(),
        ),
        (
            "host_status",
            "Check run_state and attempt history. Only accepted passes.",
            task.clone(),
        ),
        ("host_result", "Read validation and evidence", task.clone()),
        (
            "host_cancel",
            "Cancel a pending or running attempt",
            task.clone(),
        ),
        (
            "host_exhaust",
            "Stop a retryable run when no fixes remain, using its latest task_id",
            task,
        ),
    ] {
        let keys: Vec<_> = props.as_object().unwrap().keys().collect();
        tools.push(json!({"name":name,"description":desc,"inputSchema":{"type":"object","properties":props,"required":keys,"additionalProperties":false}}));
    }
    json!({"tools":tools})
}
